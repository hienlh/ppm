//! The dispatcher every producer goes through: switch, delay, replace, "still unseen?", then the feed
//! and each channel. Producers in other phases call [`broadcast`]; nothing here knows who they are.
use super::{feed, ntfy, push::service as push, settings, telegram};
use crate::{api, storage, Server};
use serde_json::json;
use std::{
    collections::HashMap,
    path::Path,
    sync::{LazyLock, Mutex},
    time::Duration,
};
use tokio::sync::oneshot;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DetailStyle {
    Quote,
    Code,
}

#[derive(Clone, Default, Debug)]
pub struct Payload {
    pub title: String,
    pub body: String,
    /// The project NAME, never its path. Empty when there is none.
    pub project: String,
    /// Empty when the event belongs to no session.
    pub session_id: String,
    pub schedule_id: Option<String>,
    pub provider_id: Option<String>,
    pub session_title: Option<String>,
    pub detail: Option<String>,
    pub detail_style: Option<DetailStyle>,
    /// Where the notification opens PPM, for an event that is not a chat.
    pub path: Option<String>,
}

#[derive(Default)]
pub struct Options {
    /// Asked once the delay is over. False means someone opened the session or answered the prompt meanwhile.
    /// Without it the notification always goes out.
    pub still_unseen: Option<Box<dyn Fn() -> bool + Send + Sync>>,
    /// For an event with no session: one waiting notification per key, the newer replacing the older.
    pub coalesce_key: Option<String>,
    /// Its own waiting slot even though it names a session.
    pub own_key: Option<String>,
    /// Called the moment the notification goes out, and never for one that is switched off, replaced or seen.
    pub on_send: Option<Box<dyn Fn() + Send + Sync>>,
    /// FIFO unread-order ticket held only across an immediate (`delay == 0`) feed write and dropped
    /// before any delay sleep or external channel fan-out.
    pub unread_ticket: Option<super::chat_notify::UnreadTicket>,
    /// Test-only barrier paused right after a delayed `still_unseen` check succeeds and before
    /// `deliver` loads config/provider and writes `notification_feed`.
    #[cfg(test)]
    pub after_still_unseen_barrier: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    Sent,
    Off,
    Replaced,
    Seen,
}
impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Sent => "sent",
            Outcome::Off => "off",
            Outcome::Replaced => "replaced",
            Outcome::Seen => "seen",
        }
    }
}

const URGENT: [&str; 4] = ["approval_request", "question", "collab_approval", "spec_review"];

/// At most one waiting notification per session (or key): a newer event replaces the older one.
static PENDING: LazyLock<Mutex<HashMap<String, (u64, oneshot::Sender<()>)>>> = LazyLock::new(Default::default);
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Notify on every enabled channel, after the configured delay and only if still unseen by then.
/// Resolves once delivered or dropped; callers that fire and forget can spawn it.
pub async fn broadcast(s: &Server, kind: &str, payload: Payload, mut opts: Options) -> Outcome {
    let config = match api::db(s.clone(), |db| Ok(settings::resolve(super::read(db, "notifications").as_ref()))).await {
        Ok(c) => c,
        Err(f) => {
            log_warn!("notify", "settings unreadable, {kind} not sent: {}", f.1);
            return Outcome::Off;
        }
    };
    if config["events"][kind] != true {
        return Outcome::Off;
    }
    let delay = config["delay_seconds"].as_u64().unwrap_or(60);
    // The tag a device files the notification under: a newer one with the same tag replaces the older on screen.
    let tag_key = opts.own_key.clone().or_else(|| opts.coalesce_key.clone());
    let own_tag = opts.own_key.is_some();
    if delay == 0 {
        sent(&opts);
        deliver(s, kind, payload, tag_key.as_deref(), own_tag, opts.unread_ticket.take()).await;
        return Outcome::Sent;
    }
    // Release the FIFO unread-order slot before sleeping so `/read` runs immediately during the delay.
    drop(opts.unread_ticket.take());
    let key = opts
        .own_key
        .clone()
        .or_else(|| Some(payload.session_id.clone()).filter(|v| !v.is_empty()))
        .or_else(|| opts.coalesce_key.clone());
    let (cancel, cancelled) = oneshot::channel();
    let generation = GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if let Some(k) = &key {
        // A newer notification for the same key cancels the one waiting.
        if let Some((_, older)) = PENDING.lock().unwrap().insert(k.clone(), (generation, cancel)) {
            let _ = older.send(());
        }
    }
    let waited = tokio::select! {
        _ = tokio::time::sleep(Duration::from_secs(delay)) => true,
        _ = cancelled => false,
    };
    if let Some(k) = &key {
        let mut pending = PENDING.lock().unwrap();
        if pending.get(k).is_some_and(|(g, _)| *g == generation) {
            pending.remove(k);
        }
    }
    if !waited {
        return Outcome::Replaced;
    }
    // Re-enter the FIFO unread-order queue before checking `still_unseen` and hold the ticket
    // through `feed::record` (released before external channel fan-out). A `/read` arriving after
    // `still_unseen` queues behind this ticket and marks the new feed row read; a `/read` that
    // ran before this entry is seen by `still_unseen` and suppresses the alert cleanly.
    let delayed_ticket = if !payload.session_id.is_empty() {
        Some(s.unread_order.enter().await)
    } else {
        None
    };
    // Cannot tell: better one notification too many than a missed approval.
    let unseen = opts
        .still_unseen
        .as_ref()
        .map_or(true, |f| std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or(true));
    if !unseen {
        return Outcome::Seen;
    }
    #[cfg(test)]
    if let Some((entered, release)) = opts.after_still_unseen_barrier.take() {
        let _ = entered.send(());
        let _ = release.await;
    }
    sent(&opts);
    deliver(s, kind, payload, tag_key.as_deref(), own_tag, delayed_ticket).await;
    Outcome::Sent
}

fn sent(opts: &Options) {
    if let Some(f) = &opts.on_send {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err() {
            log_warn!("notify", "onSend failed");
        }
    }
}

async fn deliver(
    s: &Server,
    kind: &str,
    mut event: Payload,
    tag_key: Option<&str>,
    own_tag: bool,
    unread_ticket: Option<super::chat_notify::UnreadTicket>,
) {
    if s.vault.scrubber.any() {
        event.title = s.vault.scrubber.scrub(&event.title, None);
        event.body = s.vault.scrubber.scrub(&event.body, None);
        event.session_title = event
            .session_title
            .map(|t| s.vault.scrubber.scrub(&t, None));
        event.detail = event.detail.map(|d| s.vault.scrubber.scrub(&d, None));
    }
    let kind = kind.to_owned();
    let loaded = {
        let event = event.clone();
        api::db(s.clone(), move |db| {
            let config = settings::resolve(super::read(db, "notifications").as_ref());
            let provider = event.provider_id.clone().or_else(|| provider_of(db, &event.session_id));
            Ok((config, provider, super::device_name(db), ntfy::saved(db), telegram::token(db), telegram::chats(db)))
        })
        .await
    };
    let (config, provider, device, ntfy_config, bot, chats) = match loaded {
        Ok(v) => v,
        Err(f) => {
            log_warn!("notify", "delivery of {kind} failed: {}", f.1);
            return;
        }
    };
    event.provider_id = provider;
    let feed_row = {
        let (e, k) = (event.clone(), kind.clone());
        api::db(s.clone(), move |db| {
            Ok(feed::record(
                db,
                &feed::Input {
                    kind: feed::kind_for_event(&k),
                    project: &e.project,
                    session_id: Some(&e.session_id),
                    schedule_id: e.schedule_id.as_deref(),
                    title: &e.title,
                    body: &e.body,
                },
            )?)
        })
        .await
    };
    match feed_row {
        Ok(_) => {
            let _ = s.events.send(json!({"type":feed::CHANGED_EVENT}).to_string());
        }
        Err(f) => log_warn!("notify", "feed record failed: {}", f.1),
    }
    // Feed row is committed; release the FIFO unread-order slot before external channel fan-out.
    drop(unread_ticket);
    let urgent = URGENT.contains(&kind.as_str());
    let base_url = super::public_base_url(s).await;
    let push_part = async {
        let (title, body) = super::format::push(&event, &device);
        // Same tag = the newer notification replaces the older one on the device. Right for a session or a
        // coalesce key; wrong for two events that land in the same millisecond.
        let tag = match (tag_key, own_tag) {
            (Some(k), true) => format!("ppm-{k}"),
            _ if !event.session_id.is_empty() => format!("ppm-{}", event.session_id),
            (Some(k), false) => format!("ppm-{k}"),
            _ => format!("ppm-{kind}-{}", uuid::Uuid::new_v4()),
        };
        let message = push::Message {
            title,
            body,
            path: super::format::payload_path(&event),
            tag,
            project: event.project.clone(),
            session_id: event.session_id.clone(),
            provider_id: event.provider_id.clone().unwrap_or_default(),
            kind: Some(feed::kind_for_event(&kind).to_owned()),
            urgent,
        };
        let r = push::send(s, &message, None).await;
        format!("sent={} failed={} removed={}", r.sent, r.failed, r.removed)
    };
    let telegram_part = async {
        if config["telegram"] != true {
            return "off".to_owned();
        }
        telegram::deliver(&bot, &chats, &event, &device, base_url.as_deref()).await
    };
    let ntfy_part = async {
        if config["ntfy"] != true {
            return "off".to_owned();
        }
        let Some(c) = ntfy_config else { return "not set up".to_owned() };
        match ntfy::send(&c, &event, &device, urgent, base_url.as_deref()).await {
            Ok(()) => "sent".to_owned(),
            Err(e) => {
                log_warn!("notify", "ntfy failed: {}", ntfy::loggable(&e.message, &c));
                "failed".to_owned()
            }
        }
    };
    let (push_result, telegram_result, ntfy_result) = tokio::join!(push_part, telegram_part, ntfy_part);
    // Never the title or the body.
    log_info!("notify", "Notification {kind} session={} → push {push_result}, telegram {telegram_result}, ntfy {ntfy_result}",
        if event.session_id.is_empty() { "-" } else { &event.session_id }
    );
}

/// Standalone notification broadcast for CLI paths (such as the watchdog `GiveUp` alert) when
/// no `Server` is running. Opens `<home>/ppm-rs.db` only when the database already exists, checks
/// `events[kind]`, records the in-app feed row, and fans out best-effort to Web Push/FCM, Telegram,
/// and ntfy coalesced under `coalesce_key`.
pub async fn broadcast_standalone(
    home: &Path,
    kind: &str,
    event: Payload,
    coalesce_key: Option<&str>,
) -> Outcome {
    if !home.join("ppm-rs.db").is_file() {
        return Outcome::Off;
    }
    let home_buf = home.to_path_buf();
    let kind_owned = kind.to_owned();
    let event_for_db = event.clone();
    let loaded = tokio::task::spawn_blocking(move || {
        let db = storage::open(&home_buf).map_err(|e| e.to_string())?;
        let config = settings::resolve(super::read(&db, "notifications").as_ref());
        if config["events"][&kind_owned] != true {
            return Ok(None);
        }
        let _ = feed::record(
            &db,
            &feed::Input {
                kind: feed::kind_for_event(&kind_owned),
                project: &event_for_db.project,
                session_id: Some(&event_for_db.session_id),
                schedule_id: event_for_db.schedule_id.as_deref(),
                title: &event_for_db.title,
                body: &event_for_db.body,
            },
        );
        Ok::<_, String>(Some((
            config,
            super::device_name(&db),
            ntfy::saved(&db),
            telegram::token(&db),
            telegram::chats(&db),
        )))
    })
    .await;
    let (config, device, ntfy_config, bot, chats) = match loaded {
        Ok(Ok(Some(v))) => v,
        Ok(Ok(None)) => return Outcome::Off,
        Ok(Err(err)) => {
            log_warn!("notify", "standalone delivery of {kind} failed: {err}");
            return Outcome::Off;
        }
        Err(err) => {
            log_warn!("notify", "standalone delivery of {kind} failed: {err}");
            return Outcome::Off;
        }
    };

    let base_url = crate::supervisor::state::read_status(home)
        .get("shareUrl")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let urgent = URGENT.contains(&kind);
    let tag = match coalesce_key {
        Some(k) => format!("ppm-{k}"),
        None if !event.session_id.is_empty() => format!("ppm-{}", event.session_id),
        None => format!("ppm-{kind}-{}", uuid::Uuid::new_v4()),
    };

    let push_part = async {
        let (title, body) = super::format::push(&event, &device);
        let message = push::Message {
            title,
            body,
            path: super::format::payload_path(&event),
            tag,
            project: event.project.clone(),
            session_id: event.session_id.clone(),
            provider_id: event.provider_id.clone().unwrap_or_default(),
            kind: Some(feed::kind_for_event(kind).to_owned()),
            urgent,
        };
        let r = push::send_standalone(home, &message, base_url.as_deref()).await;
        format!("sent={} failed={} removed={}", r.sent, r.failed, r.removed)
    };
    let telegram_part = async {
        if config["telegram"] != true {
            return "off".to_owned();
        }
        telegram::deliver(&bot, &chats, &event, &device, base_url.as_deref()).await
    };
    let ntfy_part = async {
        if config["ntfy"] != true {
            return "off".to_owned();
        }
        let Some(c) = ntfy_config else {
            return "not set up".to_owned();
        };
        match ntfy::send(&c, &event, &device, urgent, base_url.as_deref()).await {
            Ok(()) => "sent".to_owned(),
            Err(e) => {
                log_warn!("notify", "ntfy failed: {}", ntfy::loggable(&e.message, &c));
                "failed".to_owned()
            }
        }
    };
    let (push_result, telegram_result, ntfy_result) = tokio::join!(push_part, telegram_part, ntfy_part);
    log_info!("notify", "Standalone notification {kind} → push {push_result}, telegram {telegram_result}, ntfy {ntfy_result}"
    );
    Outcome::Sent
}

/// Sessions PPM created have their provider recorded; others have no row.
pub(crate) fn provider_of(db: &rusqlite::Connection, session: &str) -> Option<String> {
    if session.is_empty() {
        return None;
    }
    let exists = |sql: &str| db.query_row(sql, [session], |r| r.get::<_, bool>(0)).unwrap_or(false);
    if exists("SELECT EXISTS(SELECT 1 FROM codex_sessions WHERE id=?1 OR thread_id=?1)") {
        return Some("codex".into());
    }
    if let Ok(Some(other)) = db.query_row(
        "SELECT o.provider FROM other_chat_providers o
         LEFT JOIN antigravity_sessions a ON a.id = o.id
         LEFT JOIN cursor_sessions c ON c.id = o.id
         WHERE o.id = ?1 OR a.acp_id = ?1 OR c.cli_id = ?1",
        [session],
        |r| r.get::<_, String>(0),
    )
    .map(Some)
    .or_else(|e| match e {
        rusqlite::Error::QueryReturnedNoRows => Ok(None),
        other => Err(other),
    }) {
        return Some(other);
    }
    if exists("SELECT EXISTS(SELECT 1 FROM chat_sessions WHERE id=?1)") {
        Some("claude".into())
    } else {
        None
    }
}
