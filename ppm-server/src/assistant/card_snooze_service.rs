//! Snoozing a card from every surface (PPM's routes, Telegram's "⏰ Later", the Assistant's `card_snooze`), and the
//! loop that brings snoozed cards back when due.
//!
//! Every change is told like any other card change (`card_store::announce`): `snoozed`, `unsnoozed` (the user's own
//! Show now) and `resurfaced` (back on time). The screens move the card between Waiting on you and Snoozed; the Telegram
//! gate rewrites the copies on `snoozed` and rings a new message on `resurfaced` (`card_outbound.rs`).
//!
//! The loop sleeps until the soonest snooze is due, at most a minute at a time (a machine that hibernated or had its clock
//! changed catches up within a minute), and wakes early when a snooze is set. Its first pass runs as PPM starts, so a
//! snooze that fell due while PPM was off comes back at once; Telegram still owes it through `outbound='pending'`.
use super::card_snooze::{self, Refused, SnoozeReq};
use super::card_snooze_choices::{self, SnoozeChoice};
use super::card_store;
use crate::Server;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::Notify;

/// The longest the wake loop sleeps between two looks.
const MAX_SLEEP_MS: i64 = 60_000;

fn wake() -> &'static Notify {
    static WAKE: OnceLock<Notify> = OnceLock::new();
    WAKE.get_or_init(Notify::new)
}

/// A snooze refused, as a route or a tool answers it: the card as it is now rides along.
#[derive(Debug)]
pub struct Refusal {
    pub status: u16,
    pub error: String,
    pub card: Option<Value>,
    /// The card's deadline, when it was refused for coming after it.
    pub expires_at: Option<i64>,
}

impl Refusal {
    fn from(refused: Refused, card: Option<Value>) -> Self {
        let expires_at = match &refused {
            Refused::PastDeadline { expires_at } => Some(*expires_at),
            _ => None,
        };
        Refusal { status: refused.status(), error: refused.text(), card, expires_at }
    }
    fn bad(error: impl Into<String>) -> Self {
        Refusal { status: 400, error: error.into(), card: None, expires_at: None }
    }
    fn failed(error: impl Into<String>) -> Self {
        Refusal { status: 500, error: error.into(), card: None, expires_at: None }
    }
}

/// What a surface asks for: a choice id from [`card_snooze_choices::choices`], or a time it picked itself.
pub struct Ask {
    pub choice: Option<String>,
    pub until: Option<i64>,
    pub rev: Option<i64>,
    pub confirm_past_deadline: bool,
    pub by: &'static str,
    pub channel: &'static str,
}

impl Ask {
    /// Reads `{choice | until, rev?, confirmPastDeadline?}` from a request body.
    pub fn from_body(body: &Value, by: &'static str, channel: &'static str) -> Result<Ask, String> {
        let choice = body["choice"].as_str().filter(|c| !c.is_empty()).map(str::to_owned);
        let until = body["until"].as_i64();
        if choice.is_some() == until.is_some() {
            return Err("Give a choice or an until time (ms), not both".into());
        }
        Ok(Ask { choice, until, rev: body["rev"].as_i64(), confirm_past_deadline: body["confirmPastDeadline"] == true, by, channel })
    }
}

/// The user's zone (`assistant.timezone`), else the machine's.
pub fn user_zone(db: &Connection) -> String {
    super::telegram::tasks_deck::user_timezone(db).unwrap_or_else(|| jiff::tz::TimeZone::system().iana_name().unwrap_or("UTC").to_owned())
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// The choices one card is offered now, its deadline and the zone they are read in.
pub async fn choices_for(s: &Server, id: &str) -> Result<(Vec<SnoozeChoice>, Option<i64>, String), Refusal> {
    let id = id.to_owned();
    let found = crate::api::db(s.clone(), move |db| Ok((card_store::read(db, &id)?, user_zone(db)))).await.map_err(|e| Refusal::failed(e.1))?;
    let (Some(card), zone) = found else { return Err(Refusal::from(Refused::NoSuchCard, None)) };
    let deadline = card_snooze::deadline_of(&card);
    Ok((card_snooze_choices::choices(now_ms(), &zone, deadline), deadline, zone))
}

/// Snoozes a card and tells every screen and the Telegram gate.
pub async fn snooze_card(s: &Server, id: &str, ask: Ask) -> Result<Value, Refusal> {
    let id_owned = id.to_owned();
    let now = now_ms();
    let out = crate::api::db(s.clone(), move |db| {
        let Some(card) = card_store::read(db, &id_owned)? else { return Ok(Err(Refusal::from(Refused::NoSuchCard, None))) };
        let until = match (&ask.choice, ask.until) {
            (Some(choice), _) => match card_snooze_choices::resolve(choice, now, &user_zone(db), card_snooze::deadline_of(&card)) {
                Some(at) => at,
                None => return Ok(Err(Refusal { card: Some(card), ..Refusal::bad("That time is no longer offered; pick again.") })),
            },
            (None, Some(until)) => until,
            (None, None) => return Ok(Err(Refusal::bad("Give a choice or an until time"))),
        };
        let req = SnoozeReq { until, by: ask.by, channel: ask.channel, rev: ask.rev, confirm_past_deadline: ask.confirm_past_deadline };
        Ok(match card_snooze::snooze(db, &id_owned, &req, now)? {
            Ok(card) => Ok(card),
            Err(refused) => Err(Refusal::from(refused, card_store::read(db, &id_owned)?)),
        })
    })
    .await
    .map_err(|e| Refusal::failed(e.1))??;
    // Told as the card is now: an answer that landed meanwhile has been told already and must not be undone by this.
    if let Some(now) = fresh(s, &out, |c| c["snoozedUntil"].is_number()).await {
        card_store::announce(s, &now, true, "snoozed").await;
    }
    wake().notify_one();
    Ok(out)
}

/// The card as stored now, when it is still open and `still` holds of it; `None` once something else changed it (an
/// answer, a withdrawal, another snooze), whose own announcement then stands.
async fn fresh(s: &Server, card: &Value, still: fn(&Value) -> bool) -> Option<Value> {
    let id = card["id"].as_str().unwrap_or_default().to_owned();
    let now = crate::api::db(s.clone(), move |db| Ok(card_store::read(db, &id)?)).await.ok().flatten()?;
    (now["status"] == "open" && still(&now)).then_some(now)
}

/// Show now / Undo: the card waits again at once, on top; nothing new rings.
pub async fn unsnooze_card(s: &Server, id: &str) -> Result<Value, Refusal> {
    let id = id.to_owned();
    let out = crate::api::db(s.clone(), move |db| {
        let back = card_snooze::unsnooze(db, &id, now_ms())?;
        Ok(match back {
            Some(card) => Ok(card),
            None => Err(Refusal { status: 409, error: "This card is not snoozed.".into(), card: card_store::read(db, &id)?, expires_at: None }),
        })
    })
    .await
    .map_err(|e| Refusal::failed(e.1))??;
    if let Some(now) = fresh(s, &out, |c| !c["snoozedUntil"].is_number()).await {
        card_store::announce(s, &now, true, "unsnoozed").await;
    }
    wake().notify_one();
    Ok(out)
}

/// Brings back what is due now; the next time to look.
async fn sweep(s: &Server) -> Option<i64> {
    let now = now_ms();
    // A read first: the write (and its lock) only when something is due.
    let out = crate::api::db(s.clone(), move |db| {
        let back = match card_snooze::next_due(db)? {
            Some(at) if at <= now => card_snooze::resurface_due(db, now)?,
            _ => Vec::new(),
        };
        Ok((back, card_snooze::next_due(db)?))
    })
    .await;
    match out {
        Ok((back, next)) => {
            for card in &back {
                log_info!("assistant-cards", "card {} back from its snooze", card["id"].as_str().unwrap_or(""));
                // Skipped when it was answered or snoozed again since: that change was told on its own.
                if let Some(now) = fresh(s, card, |c| !c["snoozedUntil"].is_number()).await {
                    card_store::announce(s, &now, true, "resurfaced").await;
                }
            }
            next
        }
        Err(e) => {
            log_warn!("assistant-cards", "snoozed cards unreadable: {}", e.1);
            None
        }
    }
}

/// Starts the loop that brings snoozed cards back; its first pass catches up what fell due while PPM was off.
pub fn spawn_wake_loop(s: Server) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let next = sweep(&s).await;
            let wait = next.map_or(MAX_SLEEP_MS, |at| (at - now_ms()).clamp(0, MAX_SLEEP_MS));
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(wait as u64)) => {}
                _ = wake().notified() => {}
            }
        }
    })
}

/// What a manager is told when what it filed is a card the user snoozed: until when, in the user's zone.
pub fn snoozed_note(db: &Connection, card: &Value, now: i64) -> Option<String> {
    let until = card["snoozedUntil"].as_i64()?;
    let zone = user_zone(db);
    let when = super::telegram::card_snooze_buttons::until_text(until, now, Some(&zone));
    Some(format!("The user snoozed that card until {when} ({zone}): it comes back to them on its own then, so expect no answer before."))
}

/// A snoozed card as the Assistant's tools and the Telegram desk name it.
pub fn snoozed_row(card: &Value) -> Value {
    json!({"id": card["id"], "kind": card["kind"], "title": card["title"], "project": card["projectName"],
        "until": card["snoozedUntil"], "snoozedAt": card["snoozedAt"], "by": card["snoozeBy"]})
}
