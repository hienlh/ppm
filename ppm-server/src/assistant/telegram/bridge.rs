//! The Assistant's Telegram bridge (`assistant-telegram.service.ts`): a Telegram chat is a second window onto one
//! Assistant session. Messages from the phone go into the session through the chat engine's `ChatControl` port; its
//! answers, cards and what is typed in PPM come back out through the lifecycle port.
//!
//! One reader per bot (Telegram answers a second `getUpdates` with 409), so the bridge tells the connect-link poller
//! it is reading this bot, and passes `/start <token>` to the connect code before any access check.
//! Nothing runs on its own: `sync` starts the bridge when the Telegram side is switched on and a bot is set.
use super::{
    approval_cards::ApprovalCards,
    backend::{Backend, ServerBackend},
    binding, bots,
    buttons::Codes,
    card_followups::{live_chat_link, CardFollowups, Deps as FollowupDeps},
    card_relay::{live_detail, LiveActions, LiveDeps, LiveStore, Relay, SystemClock},
    card_reminders::{card_reminder_settings, CardReminderSettings, CardReminders, CardRemindersDeps},
    card_replies::CardReplies,
    cards_desk::{card_desk_enabled, CardsDesk, CardsDeskDeps, ConfigDeskStore, DeskStore, MemoryDeskStore, DESK_TIMING},
    client::Client,
    commands::bot_commands,
    connect,
    db_notices::{DbNotices, DbNoticesDeps, DescribedChat},
    inbound::{Deps, Inbound, TasksBridge},
    mirror::Mirror,
    poller::Poller,
    ports,
    send_queue::{Options as QueueOptions, Outcome, SendQueue, Task},
    settings, state,
    task_actions::TelegramTasks,
    task_card_extras,
    task_created::TelegramTaskCreated,
    task_followups::{TaskFollowupDeps, TelegramTaskFollowups},
    task_message::TelegramTaskMessages,
    team::TelegramTeam,
    watch_relay::{WatchRelay, WatchRelayDeps},
};
use crate::{
    api,
    assistant::{
        card_followup::{self, CardFollowupSink},
        card_outbound::{CardOutbound, Sink},
        quiet_hours::{window_end, Quiet},
        task_words_followup::{self, TaskFollowupSink},
    },
    notifications::{self, telegram as telegram_api},
    Server,
};
use rusqlite::OptionalExtension;
use serde_json::Value;
use std::{
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

pub const POLL_TIMEOUT_S: u64 = 25;
pub const RESTARTED_TEXT: &str = "⚠️ PPM restarted — this answer was cut off.";
/// A session that just got a Telegram message does not need a duplicate push notification within this window.
pub const SUPPRESS_WINDOW_MS: u64 = 60_000;

/// Everything one running bridge holds; gone when it stops.
struct Running {
    token: String,
    poller: Arc<Poller>,
    queue: SendQueue,
    inbound: Arc<Inbound>,
    backend: Arc<dyn Backend>,
    approvals: ApprovalCards,
    desk: Arc<CardsDesk>,
    reminders: Arc<CardReminders>,
    watch_relay: Option<(Arc<WatchRelay>, tokio::task::JoinHandle<()>)>,
    db_notices: Option<(Arc<DbNotices>, tokio::task::JoinHandle<()>)>,
    state: state::Store,
    codes: Arc<Codes<super::inbound::Action>>,
    client: Arc<Client>,
    loop_handle: tokio::task::JoinHandle<()>,
    /// The lifecycle mirror; absent while the chat engine has installed no ports.
    mirror: Option<(Mirror, tokio::task::JoinHandle<()>)>,
    server: Option<Server>,
    /// The cards' outbound gate and the sink it shows them on; absent without a server.
    outbound: Option<(Arc<CardOutbound>, Arc<dyn Sink>)>,
    /// Where the manager's answers to card replies go while the bridge runs; absent without a server.
    followups: Option<Arc<dyn CardFollowupSink>>,
    /// Where a task chat's answers to Telegram task words go while the bridge runs; absent without a server.
    task_followups: Option<Arc<dyn TaskFollowupSink>>,
    /// Called on final stop (when not immediately restarting) so open connect links resume polling.
    release_connect: Option<Arc<dyn Fn() + Send + Sync>>,
    /// The relay that shows the Assistant's cards; absent without a server.
    relay: Option<Arc<Relay>>,
}

struct Bridge {
    /// Serializes every `sync` / `stop` transition (settings read, retiring old readers, starting new ones).
    lifecycle: tokio::sync::Mutex<()>,
    run: Mutex<Option<Running>>,
}

impl Bridge {
    fn new() -> Self {
        Self { lifecycle: tokio::sync::Mutex::new(()), run: Mutex::default() }
    }

    fn running(&self) -> bool {
        self.run.lock().unwrap().is_some()
    }
}

static BRIDGE: LazyLock<Bridge> = LazyLock::new(Bridge::new);

pub fn running() -> bool {
    BRIDGE.running()
}

fn publish_health(running: bool, error: Option<String>) {
    super::set_health(running, error);
}

/// Answers PPM was writing and cards it was showing when it stopped: nothing will finish them.
fn recover_interrupted(queue: &SendQueue, store: &state::Store) {
    for (chat, msgs) in store.take_all() {
        for id in msgs.render {
            let chat_id = chat.clone();
            queue.enqueue(
                &chat,
                Task {
                    key: None,
                    final_: true,
                    label: "restart note".into(),
                    run: Arc::new(move |c: Arc<Client>| {
                        let chat = chat_id.clone();
                        Box::pin(async move {
                            match c.edit_message_text(&chat, id, RESTARTED_TEXT, None, true).await {
                                Ok(Some(())) => Outcome::Done,
                                Ok(None) => Outcome::Retry { after: Duration::from_secs(1), why: "edit spacing".into() },
                                Err(f) => super::send_queue::outcome_of(&Err(f), 1),
                            }
                        })
                    }),
                    on_dropped: None,
                },
            );
        }
        for id in msgs.cards {
            let chat_id = chat.clone();
            queue.enqueue(
                &chat,
                Task {
                    key: None,
                    final_: true,
                    label: "expired card".into(),
                    run: Arc::new(move |c: Arc<Client>| {
                        let chat = chat_id.clone();
                        Box::pin(async move {
                            match c.edit_message_reply_markup(&chat, id, None).await {
                                Ok(_) => Outcome::Done,
                                Err(f) => super::send_queue::outcome_of(&Err(f), 1),
                            }
                        })
                    }),
                    on_dropped: None,
                },
            );
        }
    }
}

/// Describes a session for DB/Vault notices (`realDescribe` in `assistant-telegram-db-notices.ts`).
fn describe_chat(s: &Server, session_id: &str) -> DescribedChat {
    let place = s.chats.card_place(session_id);
    let mut project = place.as_ref().map(|p| p.project_name.clone()).unwrap_or_default();
    let mut provider_id = place.as_ref().map(|p| p.provider_id.clone());
    let mut title = String::new();
    if let Ok(db) = crate::storage::open_known(&s.home, Some(s.db_id)) {
        if let Ok(Some(t)) = binding::session_title(&db, session_id) {
            if !t.is_empty() {
                title = t;
            }
        }
        if let Ok(Some((p, t))) = db
            .query_row(
                "SELECT coalesce(project,''), title FROM chat_sessions WHERE id=?1",
                [session_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
        {
            if project.is_empty() {
                project = p;
            }
            if title.is_empty() {
                title = t;
            }
        }
        if title.is_empty() {
            if let Ok(Some(t)) = db
                .query_row("SELECT title FROM assistant_sessions WHERE id=?1", [session_id], |r| r.get::<_, String>(0))
                .optional()
            {
                title = t;
            }
        }
        if provider_id.is_none() {
            let from_other: Option<String> = db
                .query_row("SELECT provider FROM other_chat_providers WHERE id=?1", [session_id], |r| r.get(0))
                .optional()
                .ok()
                .flatten();
            let from_asst: Option<String> = if from_other.is_none() {
                db.query_row("SELECT provider FROM assistant_sessions WHERE id=?1", [session_id], |r| r.get(0))
                    .optional()
                    .ok()
                    .flatten()
            } else {
                None
            };
            let is_codex = from_other.is_none()
                && from_asst.is_none()
                && db
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM codex_sessions WHERE id=?1 OR thread_id=?1)",
                        [session_id],
                        |r| r.get::<_, bool>(0),
                    )
                    .unwrap_or(false);
            provider_id = from_other.or(from_asst).or_else(|| is_codex.then(|| "codex".into()));
        }
    }
    DescribedChat { project, provider_id, title }
}

/// The next-message suggestion's button under the Assistant's answers, reading the server's suggestion service.
fn suggestion_buttons(s: &Server, queue: SendQueue, codes: Arc<Codes<super::inbound::Action>>) -> super::suggestion_button::SuggestionButtons {
    let (current, subscribe, unsubscribe) = (s.suggestions.clone(), s.suggestions.clone(), s.suggestions.clone());
    let settings_server = s.clone();
    super::suggestion_button::SuggestionButtons::new(super::suggestion_button::ButtonDeps {
        queue,
        codes,
        current: Arc::new(move |sid| current.get().and_then(|svc| svc.current(sid))),
        settings: Arc::new(move || {
            let settings = crate::suggestions::runtime::settings_of(&settings_server);
            (settings.enabled, settings.telegram)
        }),
        turn_id_of: Arc::new(|sid| ports::get().and_then(|p| p.control.live_state(sid)).and_then(|l| l.turn_id)),
        subscribe: Arc::new(move |listener| subscribe.get().map(|svc| svc.on_news(listener))),
        unsubscribe: Arc::new(move |id| {
            if let Some(svc) = unsubscribe.get() {
                svc.off_news(id);
            }
        }),
    })
}

/// What a pressed suggestion asks of the running server's suggestion service.
struct LivePress(Server);

impl super::suggestion_parts::PressService for LivePress {
    fn current_id(&self, session_id: &str) -> Option<String> {
        self.0.suggestions.get().and_then(|svc| svc.current(session_id)).map(|s| s.id)
    }
    fn used(&self, suggestion_id: &str) {
        self.0.suggestions.feedback(suggestion_id, "used");
    }
    fn same_session(&self, a: &str, b: &str) -> bool {
        crate::storage::open_known(&self.0.home, Some(self.0.db_id)).is_ok_and(|db| {
            crate::assistant::hub_tools::resolve_migrated_in_db(&db, a) == crate::assistant::hub_tools::resolve_migrated_in_db(&db, b)
        })
    }
}

/// Start with these parts; tests pass their own backend and client.
pub struct Parts {
    pub token: String,
    pub client: Arc<Client>,
    pub backend: Arc<dyn Backend>,
    pub store: state::Store,
    pub poll_timeout_s: u64,
    pub scale: fn(Duration) -> Duration,
}

impl Bridge {
    fn start_locked(&self, parts: Parts, s: Option<&Server>, release_connect: Option<Arc<dyn Fn() + Send + Sync>>) {
        let Parts { token, client, backend, store, poll_timeout_s, scale } = parts;
    let can_send = {
        let backend = backend.clone();
        Arc::new(move |chat: &str| backend.can_send(chat))
    };
    let queue = SendQueue::new(client.clone(), QueueOptions { can_send, scale });
    let codes = Arc::new(Codes::system_clock());
    // The poller needs the inbound router to dispatch to, and the router needs the poller to confirm to.
    let poller_slot: Arc<Mutex<Option<Arc<Poller>>>> = Arc::default();
    let delivered = {
        let slot = poller_slot.clone();
        Arc::new(move |id: i64| {
            if let Some(p) = slot.lock().unwrap().as_ref() {
                p.delivered(id)
            }
        })
    };
    // Whether the "quiet while at PPM" switch is on, and whether the user is actively at PPM.
    let quiet_enabled_flag = s.map(|s| {
        let s = s.clone();
        Arc::new(move || {
            crate::storage::open_known(&s.home, Some(s.db_id))
                .map(|db| super::quiet_while_in_ppm(&db))
                .unwrap_or(false)
        }) as Arc<dyn Fn() -> bool + Send + Sync>
    });
    let in_ppm_flag = s.map(|s| {
        let s = s.clone();
        Arc::new(move || {
            if !s.presence.telegram_in_ppm() {
                return false;
            }
            crate::storage::open_known(&s.home, Some(s.db_id))
                .map(|db| super::quiet_while_in_ppm(&db))
                .unwrap_or(false)
        }) as Arc<dyn Fn() -> bool + Send + Sync>
    });
    let chat_link_fn: Option<Arc<dyn Fn(&str, Option<&str>, &str) -> Option<String> + Send + Sync>> = s.map(|_| {
        Arc::new(|project: &str, provider: Option<&str>, session_id: &str| {
            let path = crate::notifications::format::notification_path(
                project,
                session_id,
                Some(provider.unwrap_or("claude")),
                None,
            );
            Some(format!("http://localhost:{}{path}", crate::notifications::port()))
        }) as Arc<dyn Fn(&str, Option<&str>, &str) -> Option<String> + Send + Sync>
    });
    // Late-bound restore hook so CardsDesk can restore open manager cards after restart.
    let restore_slot: Arc<Mutex<Option<Arc<Relay>>>> = Arc::default();
    let desk_store: Arc<dyn DeskStore> = match s {
        Some(s) => Arc::new(ConfigDeskStore::new(s.clone(), client.bot_id().to_owned())),
        None => Arc::new(MemoryDeskStore::default()),
    };
    let desk_enabled: Arc<dyn Fn() -> bool + Send + Sync> = match s {
        Some(s) => {
            let s = s.clone();
            Arc::new(move || card_desk_enabled(&s))
        }
        None => Arc::new(|| false),
    };
    let desk_restore: Option<Arc<dyn Fn(String) -> super::ports::BoxFut<()> + Send + Sync>> = s.map(|_| {
        let slot = restore_slot.clone();
        Arc::new(move |chat: String| {
            let relay = slot.lock().unwrap().clone();
            Box::pin(async move {
                if let Some(relay) = relay {
                    relay.restore_desk(&chat);
                }
            }) as super::ports::BoxFut<()>
        }) as Arc<dyn Fn(String) -> super::ports::BoxFut<()> + Send + Sync>
    });
    let desk = CardsDesk::new(CardsDeskDeps {
        queue: queue.clone(),
        codes: codes.clone(),
        store: desk_store,
        enabled: desk_enabled,
        clock: Arc::new(SystemClock),
        restore: desk_restore,
        timing: DESK_TIMING,
        scrubber: s.map(|s| s.vault.scrubber.clone()),
    });
    let quiet_end_fn: Arc<dyn Fn() -> Option<i64> + Send + Sync> = match s {
        Some(s) => {
            let quiet_s = s.clone();
            Arc::new(move || {
                let db = crate::storage::open_known(&quiet_s.home, Some(quiet_s.db_id)).ok()?;
                let settings = notifications::read(&db, "assistant").unwrap_or(Value::Null);
                window_end(
                    jiff::Timestamp::now().as_millisecond(),
                    &Quiet::from_settings(&settings),
                    settings["timezone"].as_str(),
                )
            })
        }
        None => Arc::new(|| None),
    };
    let reminder_settings_fn: Arc<dyn Fn() -> CardReminderSettings + Send + Sync> = match s {
        Some(s) => {
            let rs = s.clone();
            Arc::new(move || {
                crate::storage::open_known(&rs.home, Some(rs.db_id))
                    .map(|db| card_reminder_settings(&db))
                    .unwrap_or_default()
            })
        }
        None => Arc::new(CardReminderSettings::default),
    };
    let desk_for_rem = desk.clone();
    let reminders = CardReminders::new(CardRemindersDeps {
        queue: queue.clone(),
        clock: Arc::new(SystemClock),
        quiet_end: quiet_end_fn.clone(),
        delay_ms: None,
        settings: reminder_settings_fn,
        desk_message: Some(Arc::new(move |chat| desk_for_rem.message_of(chat))),
    });
    let approvals = ApprovalCards::for_backend_with(
        queue.clone(),
        codes.clone(),
        store.clone(),
        backend.clone(),
        Arc::new(|| jiff::Timestamp::now().as_millisecond()),
        in_ppm_flag.clone(),
        Some(desk.clone()),
        Some(reminders.clone()),
        chat_link_fn.clone(),
        s.map(|s| -> super::approval_cards::WithdrawnNote {
            let s = s.clone();
            Arc::new(move |id| s.card_withdrawals.note(&s, id).map(|n| n.message))
        }),
    );
    let tasks_bridge = s.map(|s| {
        let tasks = TelegramTasks::new(s.clone(), queue.clone(), codes.clone());
        let created = TelegramTaskCreated::new(s.clone(), queue.clone(), codes.clone(), backend.clone());
        let (t_ref, c_ref) = (tasks.clone(), created.clone());
        let messages = TelegramTaskMessages::new(
            s.clone(),
            queue.clone(),
            codes.clone(),
            Arc::new(move |chat, msg_id| t_ref.task_at(chat, msg_id).or_else(|| c_ref.task_at(chat, msg_id))),
        );
        created.attach();
        Arc::new(TasksBridge { server: s.clone(), tasks, created, messages })
    });
    let team = s.map(|s| TelegramTeam::live(s.clone(), queue.clone(), codes.clone()));
    let inbound = Inbound::new(Deps {
        approvals: approvals.clone(),
        desk: Some(desk.clone()),
        tasks: tasks_bridge.clone(),
        team,
        client: client.clone(),
        token: token.clone(),
        queue: queue.clone(),
        backend: backend.clone(),
        codes: codes.clone(),
        delivered,
        now_ms: Arc::new(|| jiff::Timestamp::now().as_millisecond()),
        scale,
        // Whisper on this host through the server's own settings; without a server (tests) a voice message is answered as
        // on a PPM that has none installed.
        voice: match s {
            Some(s) => Arc::new(super::voice_live::LiveVoice::new(s)),
            None => Arc::new(super::voice::NoVoice),
        },
        cards: Arc::new(match s {
            Some(s) => {
                let pick_server = s.clone();
                let pick: super::card_replies::Pick = Arc::new(move |card, text| {
                    let s = pick_server.clone();
                    Box::pin(async move { crate::assistant::card_reply_pick::pick(&s, card, text).await })
                });
                let slot = restore_slot.clone();
                let offer: super::card_replies::Offer = Arc::new(move |chat, card, head, reply_to, row| {
                    let relay = slot.lock().unwrap().clone();
                    relay.is_some_and(|r| r.offer(chat, card, head, Some(reply_to), Some(row)))
                });
                CardReplies::new(Box::new(LiveActions(s.clone())))
                    .with_uploads(super::documents::uploads_dir(&s.home))
                    .with_reoffer(pick, offer)
            }
            None => CardReplies::none(),
        }),
        scrubber: s.map(|s| s.vault.scrubber.clone()),
        // Without a server (tests) there is no uploads folder, and a file is answered as one the bot cannot read.
        uploads: s.map(|s| super::documents::uploads_dir(&s.home)),
    });
    let dispatch = {
        let inbound = inbound.clone();
        Arc::new(move |update: Value| inbound.dispatch(update))
    };
    // One reader per bot on this machine, whichever PPM or database it belongs to (`telegramReadLease`).
    let lease = s.map(|s| Arc::new(super::read_lease::ReadLease::new(&s.home, client.bot_id())));
    let poller = Poller::with_lease(client.clone(), store.clone(), dispatch, scale, lease);
    *poller_slot.lock().unwrap() = Some(poller.clone());

    recover_interrupted(&queue, &store);
    {
        let (client, backend) = (client.clone(), backend.clone());
        tokio::spawn(async move {
            let _ = client.set_my_commands(&bot_commands(backend.org_enabled())).await;
        });
    }
    log_info!("telegram", "Reading Telegram bot {}", client.bot_id());
    let handle = poller.start(poll_timeout_s);
    // Settings shows why the bot cannot be read; follow the poller's own account of it.
    let health = {
        let poller = poller.clone();
        tokio::spawn(async move {
            loop {
                publish_health(true, poller.last_error());
                if poller.token_refused() {
                    publish_health(false, poller.last_error());
                    return;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        })
    };
    publish_health(true, None);
    let loop_handle = tokio::spawn(async move {
        let _ = handle.await;
        health.abort();
    });
    // Primes absolute paths in Telegram messages against the live server's disk rules before formatting.
    let prime_paths: Option<Arc<dyn Fn(String) -> ports::BoxFut<()> + Send + Sync>> = s.map(|s| {
        let s = s.clone();
        Arc::new(move |md: String| {
            let s = s.clone();
            Box::pin(async move {
                super::path_links::prime_telegram_path_links(&s, md).await;
            }) as ports::BoxFut<()>
        }) as Arc<dyn Fn(String) -> ports::BoxFut<()> + Send + Sync>
    });
    // The chat engine installs its ports at startup, before the bridge is synced; without them there is nothing to mirror.
    let mirror = ports::get().map(|p| {
        let m = Mirror::new(backend.clone(), p.control.clone(), queue.clone(), store.clone(), Arc::new(|| jiff::Timestamp::now().as_millisecond()));
        m.set_approvals(approvals.clone());
        m.set_desk(desk.clone());
        if let Some(prime) = prime_paths.clone() {
            m.set_prime_paths(prime);
        }
        if let (Some(enabled), Some(in_ppm)) = (quiet_enabled_flag.clone(), in_ppm_flag.clone()) {
            m.set_silence(super::mirror::Silence { enabled, in_ppm });
        }
        if let Some(s) = s {
            let s_prov = s.clone();
            m.set_turn_untrusted(Arc::new(move |session_id| {
                let canon = s_prov.chats.assistant_canonical(session_id);
                s_prov.assistant_provenance.is_untrusted(&canon)
            }));
            let s_desc = s.clone();
            m.set_describe_chat(Arc::new(move |session_id| {
                super::wait_notes::describe_chat_from_server(&s_desc, session_id)
            }));
            m.set_suggestions(suggestion_buttons(s, queue.clone(), codes.clone()));
            inbound.set_suggestions(Arc::new(LivePress(s.clone())));
        }
        let handle = m.spawn(p.lifecycle.subscribe());
        (m, handle)
    });
    // The cards the Assistant files go to every connected chat once the gate lets them through (quiet hours hold them).
    let (outbound, relay_ref) = match s {
        Some(s) => {
            let reachable = backend.clone();
            let zone_backend = backend.clone();
            let (detail_server, store_server, link_server) = (s.clone(), s.clone(), s.clone());
            let (live_server, title_server, prov_server, open_server, open_list_server) =
                (s.clone(), s.clone(), s.clone(), s.clone(), s.clone());
            let approvals_relay = approvals.clone();
            let approvals_showing = approvals.clone();
            let relay_concrete = Arc::new(Relay {
                queue: queue.clone(),
                codes: codes.clone(),
                recipients: Arc::new(move || reachable.reachable_chat_ids()),
                detail_of: Arc::new(move |card| live_detail(&detail_server, card)),
                silent: in_ppm_flag.clone().unwrap(),
                store: Arc::new(LiveStore(store_server)),
                home: Some((*s.home).clone()),
                chat_link: Some(Arc::new(move |card| {
                    if crate::assistant::card_store::is_waiting(card) || (card["status"] == "open" && crate::assistant::cards::is_report_kind(card["kind"].as_str().unwrap_or_default())) {
                        return super::unread_reports::link(&crate::notifications::cached_link_base(&link_server), card["projectName"].as_str(), card["id"].as_str());
                    }
                    if let Some(sid) = card["sessionId"].as_str().filter(|s| !s.is_empty()) {
                        if let Some(url) = live_chat_link(&link_server, card, sid) {
                            return Some(url);
                        }
                    }
                    let db = crate::storage::open_known(&link_server.home, Some(link_server.db_id)).ok()?;
                    let main = crate::assistant::sessions::main_id(&db).ok().flatten()?;
                    let base = crate::notifications::cached_link_base(&link_server);
                    Some(format!(
                        "{base}{}",
                        crate::notifications::format::notification_path("__assistant__", &main, Some("claude"), None)
                    ))
                })),
                file_link_base: {
                    let file_link_server = s.clone();
                    Some(Arc::new(move || Some(crate::notifications::cached_link_base(&file_link_server))))
                },
                answering: Some(Arc::new(|sid| {
                    let mut out = card_followup::tracker().map(|t| t.answering(sid)).unwrap_or_default();
                    out.extend(task_words_followup::answering(sid));
                    out
                })),
                threaded: Arc::default(),
                relay_card: Some(Arc::new(move |chat, card| approvals_relay.relayed(chat, card))),
                is_showing: Some(Arc::new(move |chat, req| approvals_showing.is_showing(chat, req))),
                live_card: Some(Arc::new(move |sid, req| {
                    let live = live_server.chats.live_card(sid)?;
                    (live["requestId"].as_str() == Some(req)).then_some(live)
                })),
                session_title: Some(Arc::new(move |sid| {
                    crate::storage::open_known(&title_server.home, Some(title_server.db_id))
                        .ok()
                        .and_then(|db| binding::session_title(&db, sid).ok().flatten())
                })),
                session_provider: Some(Arc::new(move |sid| {
                    let db = crate::storage::open_known(&prov_server.home, Some(prov_server.db_id)).ok()?;
                    let from_mgr: Option<String> = db
                        .query_row("SELECT provider_id FROM manager_chats WHERE session_id=?", [sid], |r| r.get(0))
                        .optional()
                        .ok()
                        .flatten();
                    if from_mgr.is_some() {
                        return from_mgr;
                    }
                    let is_codex: bool = db
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM codex_sessions WHERE id=?1 OR thread_id=?1)",
                            [sid],
                            |r| r.get(0),
                        )
                        .unwrap_or(false);
                    Some(if is_codex { "codex".into() } else { "claude".into() })
                })),
                desk: Some(desk.clone()),
                reminders: Some(reminders.clone()),
                is_open: Some(Arc::new(move |id| {
                    crate::storage::open_known(&open_server.home, Some(open_server.db_id))
                        .ok()
                        .and_then(|db| crate::assistant::card_store::read(&db, id).ok().flatten())
                        // A snoozed card does not wait on the user now: no reminder, no place on the desk.
                        .is_some_and(|c| c["status"] == "open" && !c["snoozedUntil"].is_number())
                })),
                open_cards: Some(Arc::new(move || {
                    let Ok(db) = crate::storage::open_known(&open_list_server.home, Some(open_list_server.db_id)) else {
                        return vec![];
                    };
                    // "Waiting on you" as PPM lists it: reports past `report_expiry_days` are not put back on the desk.
                    crate::assistant::report_cleanup::list_waiting(&db, jiff::Timestamp::now().as_millisecond(), false).unwrap_or_default()
                })),
                scrubber: Some(s.vault.scrubber.clone()),
                zone: Some(Arc::new(move || zone_backend.assistant_zone())),
                clock: Arc::new(SystemClock),
                rewrite_card: {
                    let rs = s.clone();
                    Some(Arc::new(move |card: &Value| {
                        if !card["payload"]["taskChanges"].as_array().is_some_and(|a| !a.is_empty()) {
                            return card.clone();
                        }
                        crate::storage::open_known(&rs.home, Some(rs.db_id))
                            .map(|db| task_card_extras::card_for_telegram(&db, card))
                            .unwrap_or_else(|_| card.clone())
                    }))
                },
                task_extras: {
                    let ts = s.clone();
                    Some(Arc::new(move |card: &Value| {
                        let has_tasks = card["payload"]["tasks"].as_array().is_some_and(|a| !a.is_empty());
                        let has_changes = card["payload"]["taskChanges"].as_array().is_some_and(|a| !a.is_empty());
                        // A report naming the chat doing its work gets an Open chat for it (`card_open_chat.rs`).
                        let names_chat = card["payload"]["aboutChat"].is_object() || card["payload"]["aboutTask"].is_object();
                        if !has_tasks && !has_changes && !names_chat {
                            return None;
                        }
                        let db = crate::storage::open_known(&ts.home, Some(ts.db_id)).ok()?;
                        task_card_extras::task_card_extras(&db, card, &task_card_extras::default_chat_link)
                    }))
                },
                prime_paths: prime_paths.clone(),
            });
            *restore_slot.lock().unwrap() = Some(relay_concrete.clone());
            let relay: Arc<dyn Sink> = relay_concrete.clone();
            let gate = CardOutbound::new(Arc::new(LiveDeps { s: s.clone(), clock: Arc::new(SystemClock) }));
            gate.attach(relay.clone());
            gate.catch_up();
            (Some((gate, relay)), Some(relay_concrete))
        }
        None => (None, None),
    };
    let watch_relay = s.map(|s| {
        let approvals_watch = approvals.clone();
        let (b_bound, b_conn, b_can) = (backend.clone(), backend.clone(), backend.clone());
        let (prov_s, wait_s) = (s.clone(), s.clone());
        let wr = WatchRelay::new(WatchRelayDeps {
            queue: queue.clone(),
            relay_card: Arc::new(move |chat, card| approvals_watch.relayed(chat, card)),
            chat_link: chat_link_fn.clone().unwrap(),
            bound_chats: Arc::new(move |sid| b_bound.chats_for(sid)),
            connected_chats: Arc::new(move || b_conn.reachable_chat_ids()),
            can_send: Arc::new(move |chat| b_can.can_send(chat)),
            provider_of: Arc::new(move |sid| {
                let db = crate::storage::open_known(&prov_s.home, Some(prov_s.db_id)).ok()?;
                let is_codex: bool = db
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM codex_sessions WHERE id=?1 OR thread_id=?1)",
                        [sid],
                        |r| r.get(0),
                    )
                    .unwrap_or(false);
                Some(if is_codex { "codex".into() } else { "claude".into() })
            }),
            silent: in_ppm_flag.clone().unwrap(),
            clock: Arc::new(SystemClock),
            quiet_end: quiet_end_fn.clone(),
            still_waiting: Arc::new(move |sid, req| {
                wait_s
                    .chats
                    .live_card(sid)
                    .is_some_and(|c| c["requestId"].as_str() == Some(req))
            }),
        });
        let wr_task = wr.clone();
        let mut rx = crate::assistant::watch::watch_events().subscribe();
        let handle = tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok((kind, payload)) => wr_task.handle(&kind, &payload),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => return,
                }
            }
        });
        (wr, handle)
    });
    let db_notices = s.map(|s| {
        let (b_conn, b_can) = (backend.clone(), backend.clone());
        let (link_s, path_s, desc_s, canon_s, wait_s) = (s.clone(), s.clone(), s.clone(), s.clone(), s.clone());
        let dn = DbNotices::new(DbNoticesDeps {
            queue: queue.clone(),
            chat_link: Arc::new(move |project, provider, sid| {
                let s = link_s.clone();
                let path = crate::notifications::format::notification_path(project, sid, provider, None);
                Box::pin(async move {
                    let base = notifications::public_base_url(&s)
                        .await
                        .unwrap_or_else(|| format!("http://localhost:{}", notifications::port()));
                    Some(format!("{}{path}", base.trim_end_matches('/')))
                })
            }),
            path_link: Arc::new(move |path| {
                let s = path_s.clone();
                let path = path.to_owned();
                Box::pin(async move {
                    let base = notifications::public_base_url(&s)
                        .await
                        .unwrap_or_else(|| format!("http://localhost:{}", notifications::port()));
                    Some(format!("{}{path}", base.trim_end_matches('/')))
                })
            }),
            connected_chats: Arc::new(move || b_conn.reachable_chat_ids()),
            can_send: Arc::new(move |chat| b_can.can_send(chat)),
            describe: Arc::new(move |sid| describe_chat(&desc_s, sid)),
            canonical: Arc::new(move |sid| canon_s.chats.canonical_of(sid)),
            clock: Arc::new(SystemClock),
            quiet_end: quiet_end_fn.clone(),
            still_waiting: Arc::new(move |_sid, req| wait_s.db_approvals.has(req)),
            silent: in_ppm_flag.clone().unwrap(),
            reminders: Some(reminders.clone()),
            desk: Some(desk.clone()),
        });
        let dn_task = dn.clone();
        let mut db_rx = s.db_approvals.subscribe_attention();
        let mut vault_rx = s.vault.broker.subscribe_card_shown();
        let handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    ev = db_rx.recv() => match ev {
                        Ok(ev) => dn_task.handle_db(ev),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(_) => break,
                    },
                    ev = vault_rx.recv() => match ev {
                        Ok(ev) => dn_task.handle_vault(ev),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(_) => break,
                    },
                }
            }
        });
        (dn, handle)
    });
    {
        let desk_start = desk.clone();
        let desk_chats = backend.reachable_chat_ids();
        tokio::spawn(async move {
            desk_start.start(desk_chats).await;
        });
    }
    // The manager's answer to a reply on a card goes back under that card's message. Replies are followed from here on,
    // whether or not the main process started the tracker itself.
    let followups = s.map(|s| {
        let (link_server, detail_server) = (s.clone(), s.clone());
        let (quiet, sendable) = (backend.clone(), backend.clone());
        let threaded_relay = relay_ref.clone();
        let reply_targets=backend.clone();
        let sink: Arc<dyn CardFollowupSink> = Arc::new(CardFollowups::new(FollowupDeps {
            fallback_chats: Some(Arc::new(move ||reply_targets.reachable_chat_ids())),
            queue: queue.clone(),
            refs: Arc::new(LiveStore(s.clone())),
            chat_link: Arc::new(move |card, session| live_chat_link(&link_server, card, session)),
            in_ppm: in_ppm_flag.clone().unwrap(),
            detail_of: Arc::new(move |card| live_detail(&detail_server, card)),
            quiet: Arc::new(move || quiet.in_quiet_hours()),
            can_send: Arc::new(move |chat| sendable.reachable_chat_ids().iter().any(|c| c == chat)),
            now: Arc::new(|| jiff::Timestamp::now().as_millisecond()),
            threaded_in: Arc::new(move |card, chat| {
                threaded_relay.as_ref().is_some_and(|r| r.threaded_in(card, chat))
            }),
            prime_paths: prime_paths.clone(),
        }));
        card_followup::attach_sink(sink.clone());
        card_followup::ensure_started(s.clone());
        sink
    });
    let task_followups = match (s, &tasks_bridge) {
        (Some(s), Some(tb)) => {
            let detail_server = s.clone();
            let (quiet, sendable) = (backend.clone(), backend.clone());
            let threaded_relay = relay_ref.clone();
            let messages = tb.messages.clone();
            let sink: Arc<dyn TaskFollowupSink> = Arc::new(TelegramTaskFollowups::new(TaskFollowupDeps {
                queue: queue.clone(),
                chat_link: Arc::new(task_card_extras::default_chat_link),
                in_ppm: in_ppm_flag.clone().unwrap(),
                quiet: Arc::new(move || quiet.in_quiet_hours()),
                can_send: Arc::new(move |chat| sendable.reachable_chat_ids().iter().any(|c| c == chat)),
                now: Arc::new(|| jiff::Timestamp::now().as_millisecond()),
                detail_of: Arc::new(move |project_key| {
                    crate::storage::open_known(&detail_server.home, Some(detail_server.db_id))
                        .map(|db| crate::tasks::store::task_detail(&db, project_key))
                        .unwrap_or(super::card_format::Detail::Title)
                }),
                threaded_in: Arc::new(move |card, chat| {
                    threaded_relay.as_ref().is_some_and(|r| r.threaded_in(card, chat))
                }),
                remember: Arc::new(move |chat, msg_id, task_id, to| {
                    messages.remember(chat, msg_id, task_id, to);
                }),
            }));
            task_words_followup::attach_sink(sink.clone());
            task_words_followup::ensure_started(s.clone());
            Some(sink)
        }
        _ => None,
    };
        *self.run.lock().unwrap() = Some(Running {
            token,
            poller,
            queue,
            inbound,
            backend,
            approvals,
            desk,
            reminders,
            watch_relay,
            db_notices,
            state: store,
            codes,
            client,
            loop_handle,
            mirror,
            server: s.cloned(),
            outbound,
            followups,
            task_followups,
            release_connect,
            relay: relay_ref.clone(),
        });
    }

    async fn stop(&self) {
        let _guard = self.lifecycle.lock().await;
        self.stop_locked(true).await;
    }

    async fn stop_locked(&self, release_connect: bool) {
        let Some(run) = self.run.lock().unwrap().take() else { return };
        if let Some((gate, sink)) = &run.outbound {
            gate.detach(Some(sink));
        }
        if let Some((wr, handle)) = &run.watch_relay {
            handle.abort();
            wr.stop();
        }
        if let Some((dn, handle)) = &run.db_notices {
            handle.abort();
            dn.stop();
        }
        card_followup::detach_sink(run.followups.as_ref());
        run.reminders.clear();
        run.desk.stop();
        task_words_followup::detach_sink(run.task_followups.as_ref());
        run.inbound.stop();
        run.poller.stop();
        run.queue.stop();
        if let Some((m, handle)) = &run.mirror {
            m.detach();
            handle.abort();
        }
        let _ = run.loop_handle.await;
        if release_connect {
            if let Some(release) = &run.release_connect {
                release();
            }
        }
        publish_health(false, None);
        let _ = (run.token, run.state, run.codes, run.client);
        log_info!("telegram", "Stopped reading Telegram");
    }

    async fn sync_env(&self, env: &dyn SyncEnv, restart: bool) {
        let _guard = self.lifecycle.lock().await;
        let Some((enabled, token)) = env.read_settings().await else { return };
        let valid = telegram_api::token_valid(&token);
        let same_token = self.run.lock().unwrap().as_ref().map(|r| r.token == token);
        match (enabled && valid, same_token) {
            (true, Some(true)) if !restart => {}
            (true, _) => {
                self.stop_locked(false).await;
                env.claim_connect(Some(token.clone())).await;
                let parts = env.build_parts(token).await;
                self.start_locked(parts, env.server(), env.on_release_connect());
            }
            (false, Some(_)) => self.stop_locked(true).await,
            (false, None) => env.release_connect(),
        }
    }
}

trait SyncEnv: Send + Sync {
    fn read_settings(&self) -> super::ports::BoxFut<Option<(bool, String)>>;
    fn claim_connect(&self, token: Option<String>) -> super::ports::BoxFut<()>;
    fn release_connect(&self);
    fn on_release_connect(&self) -> Option<Arc<dyn Fn() + Send + Sync>>;
    fn build_parts(&self, token: String) -> super::ports::BoxFut<Parts>;
    fn server(&self) -> Option<&Server>;
}

struct LiveSyncEnv(Server);

impl SyncEnv for LiveSyncEnv {
    fn read_settings(&self) -> super::ports::BoxFut<Option<(bool, String)>> {
        let s = self.0.clone();
        Box::pin(async move {
            api::db(s, |db| Ok((settings::config(db)["enabled"] == true, bots::token(db)))).await.ok()
        })
    }

    fn claim_connect(&self, token: Option<String>) -> super::ports::BoxFut<()> {
        let s = self.0.clone();
        Box::pin(async move {
            connect::bridge_reading_wait(&s, token.as_deref()).await;
        })
    }

    fn release_connect(&self) {
        connect::bridge_reading(&self.0, None);
    }

    fn on_release_connect(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        let s = self.0.clone();
        Some(Arc::new(move || connect::bridge_reading(&s, None)))
    }

    fn build_parts(&self, token: String) -> super::ports::BoxFut<Parts> {
        let s = self.0.clone();
        Box::pin(async move {
            let client = Arc::new(Client::curl_with_scrubber(&token, s.vault.scrubber.clone()));
            let backend: Arc<dyn Backend> = Arc::new(ServerBackend(s.clone(), Some(client.clone())));
            let bot_id = client.bot_id().to_owned();
            let initial = {
                let b = bot_id.clone();
                api::db(s.clone(), move |db| {
                    Ok(state::read(crate::notifications::read(db, state::ROW).map(|v| v.to_string()).as_deref(), Some(&b)))
                })
                .await
                .unwrap_or_default()
            };
            let store = state::Store::new(initial, saver(s));
            Parts { token, client, backend, store, poll_timeout_s: POLL_TIMEOUT_S, scale: |d| d }
        })
    }

    fn server(&self) -> Option<&Server> {
        Some(&self.0)
    }
}

pub async fn stop() {
    // Run inside a spawned task so an HTTP client disconnecting mid-transition cannot drop `stop_locked` before `loop_handle` exits.
    let _ = tokio::spawn(async { BRIDGE.stop().await }).await;
}

/// Start or stop the bridge to match the switch and the bot (`syncAssistantTelegram`). `restart` reads the bot again
/// with the token it now holds.
pub async fn sync(s: &Server, restart: bool) {
    let env = LiveSyncEnv(s.clone());
    // Spawn so request cancellation cannot abandon an in-flight teardown/handoff mid-lifecycle.
    let _ = tokio::spawn(async move { BRIDGE.sync_env(&env, restart).await }).await;
}

/// Writes every state change, in order, through one task (a change is a handful of bytes).
fn saver(s: Server) -> Arc<dyn Fn(Value) + Send + Sync> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    tokio::spawn(async move {
        while let Some(mut latest) = rx.recv().await {
            while let Ok(newer) = rx.try_recv() {
                latest = newer;
            }
            let _ = api::db(s.clone(), move |db| Ok(crate::notifications::write(db, state::ROW, &latest)?)).await;
        }
    });
    Arc::new(move |v| {
        let _ = tx.send(v);
    })
}

/// The agent org chart's switch moved: the bot's menu gains or loses `/team` now.
pub fn refresh_commands() {
    let target = BRIDGE.run.lock().unwrap().as_ref().map(|r| (r.client.clone(), r.backend.clone()));
    if let Some((client, backend)) = target {
        tokio::spawn(async move {
            let _ = client.set_my_commands(&bot_commands(backend.org_enabled())).await;
        });
    }
}

/// The pinned card desk's switch moved (Settings, or the feature's question): applied now.
pub fn refresh_card_desk(_s: &Server) {
    let desk = BRIDGE.run.lock().unwrap().as_ref().map(|r| r.desk.clone());
    if let Some(desk) = desk {
        tokio::spawn(async move {
            desk.refresh().await;
        });
    }
}

/// The chat was disconnected: unbound, and nothing more is sent to it — not even what was queued.
pub async fn forget_chat(s: &Server, chat_id: &str) {
    let id = chat_id.to_owned();
    let removed = api::db(s.clone(), move |db| Ok(binding::unbind_chat(db, &id)?)).await.unwrap_or(false);
    if removed {
        binding::announce(s, chat_id, None, None);
    }
    let run = BRIDGE.run.lock().unwrap();
    if let Some(r) = run.as_ref() {
        r.queue.forget(chat_id, "chat disconnected");
        r.approvals.forget_chat(chat_id);
        r.desk.forget_chat(chat_id);
        r.codes.drop_chat(chat_id);
        r.inbound.forget_chat(chat_id);
        r.state.forget_chat(chat_id);
        if let Some((m, _)) = &r.mirror {
            m.forget_chat(chat_id);
        }
    }
}

/// A chat was bound or unbound: the mirror asks which chats a session has again, and held cards catch up.
pub fn chats_changed() {
    let gate = {
        let run = BRIDGE.run.lock().unwrap();
        if let Some((m, _)) = run.as_ref().and_then(|r| r.mirror.as_ref()) {
            m.invalidate();
        }
        run.as_ref().and_then(|r| r.outbound.as_ref().map(|(g, _)| g.clone()))
    };
    if let Some(gate) = gate {
        gate.catch_up();
    }
}

/// Sends an open card once more, with its real buttons and `head_html` above it, to every chat the bridge serves now
/// (the Assistant's `card_offer`). The chats it went to; empty when the bridge is off or the card shows no button there.
pub fn offer_card(card: &serde_json::Value, head_html: &str) -> Vec<String> {
    let run = BRIDGE.run.lock().unwrap();
    let Some(r) = run.as_ref() else { return Vec::new() };
    let Some(relay) = r.relay.as_ref() else { return Vec::new() };
    r.backend
        .reachable_chat_ids()
        .into_iter()
        .filter(|chat| relay.offer(chat, card, head_html, None, None))
        .collect()
}

/// A push for a bound session says nothing the phone was not just told (`recentlyTold` in TS).
pub(crate) fn recently_told(queue: &SendQueue, backend: &dyn Backend, session_id: &str, now: Instant) -> bool {
    let window = Duration::from_millis(SUPPRESS_WINDOW_MS);
    backend.chats_for(session_id).into_iter().any(|chat_id| {
        backend.can_send(&chat_id)
            && queue
                .last_sent_at(&chat_id)
                .is_some_and(|at| now.saturating_duration_since(at) < window)
    })
}

fn manager_card_reaches_phone(s: &Server, session_id: &str, sink: &dyn Sink, backend: &dyn Backend) -> bool {
    if !sink.ready() || backend.in_quiet_hours() {
        return false;
    }
    let Ok(db) = crate::storage::open_known(&s.home, Some(s.db_id)) else {
        return false;
    };
    crate::assistant::report_tools::is_reporting_manager(&db, session_id).unwrap_or(false)
}

/// Whether Telegram is already telling the phone about this session (mirror active, sent within
/// `SUPPRESS_WINDOW_MS`, or a manager chat's approval card reaching the phone directly).
pub fn suppresses_notification(session_id: &str, kind: &str) -> bool {
    let run = BRIDGE.run.lock().unwrap();
    let Some(r) = run.as_ref() else {
        return false;
    };
    if r.mirror.as_ref().is_some_and(|(m, _)| m.telling(session_id)) {
        return true;
    }
    if recently_told(&r.queue, r.backend.as_ref(), session_id, Instant::now()) {
        return true;
    }
    if kind == "approval" {
        if let (Some(s), Some((_, sink))) = (r.server.as_ref(), r.outbound.as_ref()) {
            if manager_card_reaches_phone(s, session_id, sink.as_ref(), r.backend.as_ref()) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::telegram::{
        client::fake::{client, Fake},
        inbound::tests::FakeBackend,
        send_queue::Options,
    };

    #[test]
    fn recently_told_uses_last_sent_at_within_suppress_window() {
        let fake = Fake::new();
        let queue = SendQueue::new(
            Arc::new(client(&fake)),
            Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO },
        );
        let backend = FakeBackend::default();
        *backend.allowed_user.lock().unwrap() = Some(5);
        *backend.chats.lock().unwrap() = vec!["5".into()];

        let now = Instant::now();
        assert!(!recently_told(&queue, &backend, "s1", now), "nothing sent yet");

        queue.note_sent("5");
        let after_send = Instant::now();
        assert!(recently_told(&queue, &backend, "s1", after_send), "suppressed right after send");
        assert!(
            recently_told(&queue, &backend, "s1", after_send + Duration::from_millis(SUPPRESS_WINDOW_MS - 50)),
            "suppressed inside window"
        );
        assert!(
            !recently_told(&queue, &backend, "s1", after_send + Duration::from_millis(SUPPRESS_WINDOW_MS + 50)),
            "not suppressed once window elapsed"
        );
    }

    use crate::assistant::telegram::client::{Failure as ClientFailure, Options as ClientOptions, Transport};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;

    const TEST_BOT: &str = "123456789:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    struct PollCounter {
        active: AtomicUsize,
        peak: AtomicUsize,
        entered: Notify,
        /// Wakes any in-flight poll when the test finishes if a leaked reader were ever left behind.
        shutdown: Notify,
    }

    impl PollCounter {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                active: AtomicUsize::new(0),
                peak: AtomicUsize::new(0),
                entered: Notify::new(),
                shutdown: Notify::new(),
            })
        }

        fn enter(self: &Arc<Self>) -> PollGuard {
            let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            let mut prev = self.peak.load(Ordering::SeqCst);
            while now > prev {
                match self.peak.compare_exchange_weak(prev, now, Ordering::SeqCst, Ordering::SeqCst) {
                    Ok(_) => break,
                    Err(actual) => prev = actual,
                }
            }
            self.entered.notify_waiters();
            PollGuard(Arc::clone(self))
        }
    }

    struct PollGuard(Arc<PollCounter>);
    impl Drop for PollGuard {
        fn drop(&mut self) {
            self.0.active.fetch_sub(1, Ordering::SeqCst);
        }
    }

    struct BlockingPollTransport {
        counter: Arc<PollCounter>,
    }

    impl Transport for BlockingPollTransport {
        fn call(&self, method: &str, _body: Value, _timeout_s: u64) -> super::ports::BoxFut<Result<Value, ClientFailure>> {
            if method != "getUpdates" {
                return Box::pin(async { Ok(serde_json::json!({"ok": true, "result": true})) });
            }
            let counter = Arc::clone(&self.counter);
            Box::pin(async move {
                let _guard = counter.enter();
                counter.shutdown.notified().await;
                Ok(serde_json::json!({"ok": true, "result": []}))
            })
        }
    }

    struct TestSyncEnv {
        settings: Mutex<(bool, String)>,
        counter: Arc<PollCounter>,
        /// Optional one-shot gate inside `read_settings` (entered, release) after reading the snapshot.
        settings_gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
        /// Optional one-shot gate inside `build_parts` (entered, release).
        build_gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
    }

    impl TestSyncEnv {
        fn new(enabled: bool, token: &str, counter: Arc<PollCounter>) -> Arc<Self> {
            Arc::new(Self {
                settings: Mutex::new((enabled, token.to_owned())),
                counter,
                settings_gate: Mutex::new(None),
                build_gate: Mutex::new(None),
            })
        }

        fn set_enabled(&self, enabled: bool) {
            self.settings.lock().unwrap().0 = enabled;
        }

        fn arm_settings_gate(&self) -> (Arc<Notify>, Arc<Notify>) {
            let entered = Arc::new(Notify::new());
            let release = Arc::new(Notify::new());
            *self.settings_gate.lock().unwrap() = Some((Arc::clone(&entered), Arc::clone(&release)));
            (entered, release)
        }

        fn arm_build_gate(&self) -> (Arc<Notify>, Arc<Notify>) {
            let entered = Arc::new(Notify::new());
            let release = Arc::new(Notify::new());
            *self.build_gate.lock().unwrap() = Some((Arc::clone(&entered), Arc::clone(&release)));
            (entered, release)
        }
    }

    impl SyncEnv for TestSyncEnv {
        fn read_settings(&self) -> super::ports::BoxFut<Option<(bool, String)>> {
            let cur = self.settings.lock().unwrap().clone();
            let gate = self.settings_gate.lock().unwrap().take();
            Box::pin(async move {
                if let Some((entered, release)) = gate {
                    entered.notify_waiters();
                    release.notified().await;
                }
                Some(cur)
            })
        }

        fn claim_connect(&self, _token: Option<String>) -> super::ports::BoxFut<()> {
            Box::pin(async {})
        }

        fn release_connect(&self) {}

        fn on_release_connect(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
            None
        }

        fn build_parts(&self, token: String) -> super::ports::BoxFut<Parts> {
            let gate = self.build_gate.lock().unwrap().take();
            let counter = Arc::clone(&self.counter);
            Box::pin(async move {
                if let Some((entered, release)) = gate {
                    entered.notify_waiters();
                    release.notified().await;
                }
                let transport: Arc<dyn Transport> = Arc::new(BlockingPollTransport { counter });
                let client = Arc::new(Client::new(&token, transport, ClientOptions::default()));
                let backend: Arc<dyn Backend> = Arc::new(FakeBackend::default());
                let store = state::Store::new(state::State::default(), Arc::new(|_| {}));
                Parts { token, client, backend, store, poll_timeout_s: 25, scale: |_| Duration::ZERO }
            })
        }

        fn server(&self) -> Option<&Server> {
            None
        }
    }

    async fn wait_poll_active(counter: &PollCounter) {
        while counter.active.load(Ordering::SeqCst) == 0 {
            let notified = counter.entered.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if counter.active.load(Ordering::SeqCst) > 0 {
                return;
            }
            tokio::time::timeout(Duration::from_secs(3), notified)
                .await
                .expect("poller entered getUpdates");
        }
    }

    #[tokio::test]
    async fn overlapping_restarts_never_exceed_one_active_get_updates_and_leave_no_orphan() {
        let bridge = Arc::new(Bridge::new());
        let counter = PollCounter::new();
        let env = TestSyncEnv::new(true, TEST_BOT, Arc::clone(&counter));

        bridge.sync_env(env.as_ref(), false).await;
        wait_poll_active(&counter).await;
        assert_eq!(counter.active.load(Ordering::SeqCst), 1);
        assert_eq!(counter.peak.load(Ordering::SeqCst), 1);

        let (entered, release) = env.arm_build_gate();
        let b1 = Arc::clone(&bridge);
        let e1 = Arc::clone(&env);
        let t1 = tokio::spawn(async move { b1.sync_env(e1.as_ref(), true).await });
        tokio::time::timeout(Duration::from_secs(3), entered.notified())
            .await
            .expect("first restart reached build_parts");
        assert_eq!(counter.active.load(Ordering::SeqCst), 0, "old poller retired before build");

        let b2 = Arc::clone(&bridge);
        let e2 = Arc::clone(&env);
        let t2 = tokio::spawn(async move { b2.sync_env(e2.as_ref(), true).await });
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        release.notify_waiters();
        t1.await.unwrap();
        t2.await.unwrap();

        wait_poll_active(&counter).await;
        // Let any leaked second poller enter getUpdates before asserting.
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        assert_eq!(counter.peak.load(Ordering::SeqCst), 1, "peak active getUpdates must stay <= 1");
        assert_eq!(counter.active.load(Ordering::SeqCst), 1, "exactly one active reader after restarts");

        bridge.stop().await;
        assert!(!bridge.running());
        assert_eq!(counter.active.load(Ordering::SeqCst), 0, "stop must retire every reader");
        assert_eq!(counter.peak.load(Ordering::SeqCst), 1);
        counter.shutdown.notify_waiters();
    }

    #[tokio::test]
    async fn overlapping_restart_and_disable_leaves_zero_readers() {
        let bridge = Arc::new(Bridge::new());
        let counter = PollCounter::new();
        let env = TestSyncEnv::new(true, TEST_BOT, Arc::clone(&counter));

        bridge.sync_env(env.as_ref(), false).await;
        wait_poll_active(&counter).await;

        let (entered, release) = env.arm_build_gate();
        let b1 = Arc::clone(&bridge);
        let e1 = Arc::clone(&env);
        let t1 = tokio::spawn(async move { b1.sync_env(e1.as_ref(), true).await });
        tokio::time::timeout(Duration::from_secs(3), entered.notified())
            .await
            .expect("restart reached build_parts");

        // Disable arrives while restart is mid-flight.
        env.set_enabled(false);
        let b2 = Arc::clone(&bridge);
        let e2 = Arc::clone(&env);
        let t2 = tokio::spawn(async move { b2.sync_env(e2.as_ref(), false).await });
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        release.notify_waiters();
        t1.await.unwrap();
        t2.await.unwrap();
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }

        assert!(!bridge.running(), "bridge must stay stopped after disable");
        assert_eq!(counter.active.load(Ordering::SeqCst), 0, "zero active readers after disable");
        assert_eq!(counter.peak.load(Ordering::SeqCst), 1, "peak active getUpdates must stay <= 1");
        counter.shutdown.notify_waiters();
    }

    #[tokio::test]
    async fn overlapping_restart_and_stop_leaves_zero_readers() {
        let bridge = Arc::new(Bridge::new());
        let counter = PollCounter::new();
        let env = TestSyncEnv::new(true, TEST_BOT, Arc::clone(&counter));

        bridge.sync_env(env.as_ref(), false).await;
        wait_poll_active(&counter).await;

        let (entered, release) = env.arm_build_gate();
        let b1 = Arc::clone(&bridge);
        let e1 = Arc::clone(&env);
        let t1 = tokio::spawn(async move { b1.sync_env(e1.as_ref(), true).await });
        tokio::time::timeout(Duration::from_secs(3), entered.notified())
            .await
            .expect("restart reached build_parts");

        let b2 = Arc::clone(&bridge);
        let t2 = tokio::spawn(async move { b2.stop().await });
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        release.notify_waiters();
        t1.await.unwrap();
        t2.await.unwrap();
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }

        assert!(!bridge.running(), "bridge must stay stopped after stop()");
        assert_eq!(counter.active.load(Ordering::SeqCst), 0, "zero active readers after stop()");
        assert_eq!(counter.peak.load(Ordering::SeqCst), 1, "peak active getUpdates must stay <= 1");
        counter.shutdown.notify_waiters();
    }

    #[tokio::test]
    async fn overlapping_enable_paused_in_settings_read_and_disable_leaves_zero_readers() {
        let bridge = Arc::new(Bridge::new());
        let counter = PollCounter::new();
        let env = TestSyncEnv::new(true, TEST_BOT, Arc::clone(&counter));

        let (entered, release) = env.arm_settings_gate();
        let b1 = Arc::clone(&bridge);
        let e1 = Arc::clone(&env);
        let t1 = tokio::spawn(async move { b1.sync_env(e1.as_ref(), false).await });
        tokio::time::timeout(Duration::from_secs(3), entered.notified())
            .await
            .expect("enable sync entered read_settings");

        // Disable is saved and synced while enable sync still holds its stale true snapshot.
        env.set_enabled(false);
        let b2 = Arc::clone(&bridge);
        let e2 = Arc::clone(&env);
        let t2 = tokio::spawn(async move { b2.sync_env(e2.as_ref(), false).await });
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        release.notify_waiters();
        t1.await.unwrap();
        t2.await.unwrap();
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }

        assert!(!bridge.running(), "bridge must stay stopped after disable");
        assert_eq!(counter.active.load(Ordering::SeqCst), 0, "zero active readers after disable");
        assert!(counter.peak.load(Ordering::SeqCst) <= 1, "peak active getUpdates must stay <= 1");
        counter.shutdown.notify_waiters();
    }
}

/// A voice reply (TS `assistant-telegram-voice-reply.ts`): the Assistant's answer read aloud, sent as a voice note to a
/// chat the bridge serves for that session, behind the answer's own messages in that chat's lane. Silent, since the written answer already
/// rang the phone; marked as AI speech in its caption. Never sent again when Telegram may already have it (`maybe_sent`,
/// a 5xx): a lost voice note costs nothing, the text is there. False when the bridge is not running or not serving it.
pub fn send_voice_reply_to_session(session_id: &str, bytes: Vec<u8>, filename: &str, caption: &str) -> usize {
    let chats = {
        let run = BRIDGE.run.lock().unwrap();
        let Some(r) = run.as_ref() else { return 0 };
        r.backend.chats_for(session_id).into_iter().filter(|c| r.backend.can_send(c)).collect::<Vec<_>>()
    };
    chats.iter().filter(|c| send_voice_reply(c, bytes.clone(), filename, caption)).count()
}

fn send_voice_reply(chat_id: &str, bytes: Vec<u8>, filename: &str, caption: &str) -> bool {
    use super::send_queue::{outcome_of, Outcome, Task};
    let run = BRIDGE.run.lock().unwrap();
    let Some(r) = run.as_ref().filter(|r| r.backend.can_send(chat_id)) else {
        return false;
    };
    let (chat, bytes, filename, caption) = (chat_id.to_owned(), Arc::new(bytes), filename.to_owned(), caption.to_owned());
    let attempts = Arc::new(Mutex::new(0u32));
    let task_run: super::send_queue::Run = Arc::new(move |client: Arc<Client>| {
        let (chat, bytes, filename, caption, attempts) = (chat.clone(), bytes.clone(), filename.clone(), caption.clone(), attempts.clone());
        Box::pin(async move {
            let n = {
                let mut a = attempts.lock().unwrap();
                *a += 1;
                *a
            };
            let opts = super::client::SendOptions { reply_markup: None, reply_to: None, silent: true };
            match client.send_voice(&chat, (*bytes).clone(), &filename, Some(&caption), &opts).await {
                Ok(_) => Outcome::Done,
                Err(f) if f.maybe_sent => Outcome::Failed("may already have arrived; not sent again".into()),
                Err(f) if f.error_code.is_some_and(|c| c >= 500) => Outcome::Failed(format!("{}; not sent again", f.error_code.unwrap_or(0))),
                Err(f) => outcome_of(&Err(f), n),
            }
        })
    });
    r.queue.enqueue(chat_id, Task { key: None, final_: false, label: "voice reply".into(), run: task_run, on_dropped: None });
    true
}

/// A link to a chat or a file of PPM, sent to a Telegram chat the bridge serves (`open_for_user` when the user answered
/// a manager from Telegram). An https link is a button; any other (a `http://localhost` one) is written out, since
/// Telegram refuses such a URL on a button. False when the bridge is not running.
pub fn send_link(chat_id: &str, label: &str, url: &str) -> bool {
    use super::send_queue::{send_message_task, Message, SendTaskOptions};
    let run = BRIDGE.run.lock().unwrap();
    // The bridge runs, and still serves this chat (`canSendTo`): a chat disconnected since would drop the link unsent.
    let Some(r) = run.as_ref().filter(|r| r.backend.can_send(chat_id)) else {
        return false;
    };
    let esc = crate::notifications::format::escape_html;
    let link = super::followup_format::place_link(url, label);
    let html = link.inline.clone().unwrap_or_else(|| format!("<b>{}</b>", esc(label)));
    let markup = link.button.as_ref().map(|(text, url)| serde_json::json!({"inline_keyboard":[[{"text":text,"url":url}]]}));
    let fallback_html = markup.is_some().then(|| format!("{}: {}", esc(label), esc(url)));
    let message = Message { html, markup, fallback_html, reply_to: None };
    // A send that may have arrived is not tried again (`ifMaybeSent: "drop"`): a link twice is worse than once.
    let mut opts = SendTaskOptions::new("open for user");
    opts.resend_once = false;
    r.queue.enqueue(chat_id, send_message_task(&r.queue, chat_id, message, opts));
    true
}
