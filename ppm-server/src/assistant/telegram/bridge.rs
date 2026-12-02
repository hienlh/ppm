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
    card_replies::CardReplies,
    client::Client,
    commands::bot_commands,
    connect,
    inbound::{Deps, Inbound, TasksBridge},
    poller::Poller,
    send_queue::{Options as QueueOptions, Outcome, SendQueue, Task},
    mirror::Mirror,
    ports, settings, state,
    task_actions::TelegramTasks,
    task_card_extras,
    task_created::TelegramTaskCreated,
    task_followups::{TaskFollowupDeps, TelegramTaskFollowups},
    task_message::TelegramTaskMessages,
};
use crate::{
    api,
    assistant::{
        card_followup::{self, CardFollowupSink},
        card_outbound::{CardOutbound, Sink},
        task_words_followup::{self, TaskFollowupSink},
    },
    notifications::telegram as telegram_api,
    Server,
};
use serde_json::Value;
use std::{
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

pub const POLL_TIMEOUT_S: u64 = 25;
pub const RESTARTED_TEXT: &str = "⚠️ PPM restarted — this answer was cut off.";

/// Everything one running bridge holds; gone when it stops.
struct Running {
    token: String,
    poller: Arc<Poller>,
    queue: SendQueue,
    inbound: Arc<Inbound>,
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
}

static RUN: LazyLock<Mutex<Option<Running>>> = LazyLock::new(Default::default);

pub fn running() -> bool {
    RUN.lock().unwrap().is_some()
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

/// Start with these parts; tests pass their own backend and client.
pub struct Parts {
    pub token: String,
    pub client: Arc<Client>,
    pub backend: Arc<dyn Backend>,
    pub store: state::Store,
    pub poll_timeout_s: u64,
    pub scale: fn(Duration) -> Duration,
}

fn start_with(parts: Parts, s: Option<&Server>) {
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
    let approvals = ApprovalCards::for_backend(queue.clone(), codes.clone(), store.clone(), backend.clone(), Arc::new(|| jiff::Timestamp::now().as_millisecond()));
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
    let inbound = Inbound::new(Deps {
        approvals: approvals.clone(),
        tasks: tasks_bridge.clone(),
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
            Some(s) => CardReplies::new(Box::new(LiveActions(s.clone()))),
            None => CardReplies::none(),
        }),
    });
    let dispatch = {
        let inbound = inbound.clone();
        Arc::new(move |update: Value| inbound.dispatch(update))
    };
    let poller = Poller::new(client.clone(), store.clone(), dispatch, scale);
    *poller_slot.lock().unwrap() = Some(poller.clone());

    recover_interrupted(&queue, &store);
    if let Some(s) = s {
        connect::bridge_reading(s, Some(&token));
    }
    {
        let (client, backend) = (client.clone(), backend.clone());
        tokio::spawn(async move {
            let _ = client.set_my_commands(&bot_commands(backend.org_enabled())).await;
        });
    }
    eprintln!("[telegram] Reading Telegram bot {}", client.bot_id());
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
    // The chat engine installs its ports at startup, before the bridge is synced; without them there is nothing to mirror.
    let mirror = ports::get().map(|p| {
        let m = Mirror::new(backend.clone(), p.control.clone(), queue.clone(), store.clone(), Arc::new(|| jiff::Timestamp::now().as_millisecond()));
        m.set_approvals(approvals.clone());
        let handle = m.spawn(p.lifecycle.subscribe());
        (m, handle)
    });
    // Whether the user is actively at PPM and "quiet while at PPM" is on.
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
    // The cards the Assistant files go to every connected chat once the gate lets them through (quiet hours hold them).
    let (outbound, relay_ref) = match s {
        Some(s) => {
            let reachable = backend.clone();
            let (detail_server, store_server, link_server) = (s.clone(), s.clone(), s.clone());
            let relay_concrete = Arc::new(Relay {
                queue: queue.clone(),
                codes: codes.clone(),
                recipients: Arc::new(move || reachable.reachable_chat_ids()),
                detail_of: Arc::new(move |card| live_detail(&detail_server, card)),
                silent: in_ppm_flag.clone().unwrap(),
                store: Arc::new(LiveStore(store_server)),
                home: Some((*s.home).clone()),
                chat_link: Some(Arc::new(move |card| {
                    if let Some(sid) = card["sessionId"].as_str().filter(|s| !s.is_empty()) {
                        if let Some(url) = live_chat_link(&link_server, card, sid) {
                            return Some(url);
                        }
                    }
                    let db = crate::storage::open_known(&link_server.home, Some(link_server.db_id)).ok()?;
                    let main = crate::assistant::sessions::main_id(&db).ok().flatten()?;
                    Some(format!(
                        "http://localhost:{}{}",
                        crate::notifications::port(),
                        crate::notifications::format::notification_path("__assistant__", &main, Some("claude"), None)
                    ))
                })),
                file_link_base: Some(Arc::new(|| Some(format!("http://localhost:{}", crate::notifications::port())))),
                answering: Some(Arc::new(|sid| {
                    let mut out = card_followup::tracker().map(|t| t.answering(sid)).unwrap_or_default();
                    out.extend(task_words_followup::answering(sid));
                    out
                })),
                threaded: Arc::default(),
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
                        if !has_tasks && !has_changes {
                            return None;
                        }
                        let db = crate::storage::open_known(&ts.home, Some(ts.db_id)).ok()?;
                        task_card_extras::task_card_extras(&db, card, &task_card_extras::default_chat_link)
                    }))
                },
            });
            let relay: Arc<dyn Sink> = relay_concrete.clone();
            let gate = CardOutbound::new(Arc::new(LiveDeps { s: s.clone(), clock: Arc::new(SystemClock) }));
            gate.attach(relay.clone());
            gate.catch_up();
            (Some((gate, relay)), Some(relay_concrete))
        }
        None => (None, None),
    };
    // The manager's answer to a reply on a card goes back under that card's message. Replies are followed from here on,
    // whether or not the main process started the tracker itself.
    let followups = s.map(|s| {
        let (link_server, detail_server) = (s.clone(), s.clone());
        let (quiet, sendable) = (backend.clone(), backend.clone());
        let threaded_relay = relay_ref.clone();
        let sink: Arc<dyn CardFollowupSink> = Arc::new(CardFollowups::new(FollowupDeps {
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
    *RUN.lock().unwrap() = Some(Running { token, poller, queue, inbound, state: store, codes, client, loop_handle, mirror, server: s.cloned(), outbound, followups, task_followups });
}

pub async fn stop() {
    let Some(run) = RUN.lock().unwrap().take() else { return };
    if let Some((gate, sink)) = &run.outbound {
        gate.detach(Some(sink));
    }
    card_followup::detach_sink(run.followups.as_ref());
    task_words_followup::detach_sink(run.task_followups.as_ref());
    run.inbound.stop();
    run.poller.stop();
    run.queue.stop();
    if let Some((_, handle)) = &run.mirror {
        handle.abort();
    }
    let _ = run.loop_handle.await;
    if let Some(s) = &run.server {
        connect::bridge_reading(s, None);
    }
    publish_health(false, None);
    let _ = (run.token, run.state, run.codes, run.client);
    eprintln!("[telegram] Stopped reading Telegram");
}

/// Start or stop the bridge to match the switch and the bot (`syncAssistantTelegram`). `restart` reads the bot again
/// with the token it now holds.
pub async fn sync(s: &Server, restart: bool) {
    let (enabled, token) = match api::db(s.clone(), |db| Ok((settings::config(db)["enabled"] == true, bots::token(db)))).await {
        Ok(v) => v,
        Err(_) => return,
    };
    let valid = telegram_api::token_valid(&token);
    let same_token = RUN.lock().unwrap().as_ref().map(|r| r.token == token);
    match (enabled && valid, same_token) {
        (true, Some(true)) if !restart => {}
        (true, _) => {
            stop().await;
            let client = Arc::new(Client::curl_with_scrubber(&token, s.vault.scrubber.clone()));
            let backend: Arc<dyn Backend> = Arc::new(ServerBackend(s.clone(), Some(client.clone())));
            let bot_id = client.bot_id().to_owned();
            let initial = {
                let b = bot_id.clone();
                api::db(s.clone(), move |db| Ok(state::read(crate::notifications::read(db, state::ROW).map(|v| v.to_string()).as_deref(), Some(&b))))
                    .await
                    .unwrap_or_default()
            };
            let store = state::Store::new(initial, saver(s.clone()));
            start_with(Parts { token, client, backend, store, poll_timeout_s: POLL_TIMEOUT_S, scale: |d| d }, Some(s));
        }
        (false, Some(_)) => stop().await,
        (false, None) => {
            // Not running, not to be: the connect link may still need to read the bot itself.
            connect::bridge_reading(s, None);
        }
    }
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

pub fn refresh_card_desk(_s: &Server) {}

/// The chat was disconnected: unbound, and nothing more is sent to it — not even what was queued.
pub async fn forget_chat(s: &Server, chat_id: &str) {
    let id = chat_id.to_owned();
    let removed = api::db(s.clone(), move |db| Ok(binding::unbind_chat(db, &id)?)).await.unwrap_or(false);
    if removed {
        binding::announce(s, chat_id, None, None);
    }
    let run = RUN.lock().unwrap();
    if let Some(r) = run.as_ref() {
        r.queue.forget(chat_id, "chat disconnected");
        r.codes.drop_chat(chat_id);
        r.inbound.forget_chat(chat_id);
        r.state.forget_chat(chat_id);
        if let Some((m, _)) = &r.mirror {
            m.forget_chat(chat_id);
        }
    }
}

/// A chat was bound or unbound: the mirror asks which chats a session has again.
pub fn chats_changed() {
    if let Some((m, _)) = RUN.lock().unwrap().as_ref().and_then(|r| r.mirror.as_ref()) {
        m.invalidate();
    }
}

/// Whether Telegram is currently mirroring this session's turn (so a separate push/Telegram alert would duplicate it).
pub fn suppresses_notification(session_id: &str) -> bool {
    RUN.lock()
        .unwrap()
        .as_ref()
        .and_then(|r| r.mirror.as_ref())
        .is_some_and(|(m, _)| m.telling(session_id))
}

#[cfg(test)]
pub async fn test_inbound_settle() {
    let inbound = RUN.lock().unwrap().as_ref().map(|r| r.inbound.clone());
    if let Some(i) = inbound {
        i.settle().await;
    }
    let queue = RUN.lock().unwrap().as_ref().map(|r| r.queue.clone());
    if let Some(q) = queue {
        q.when_idle().await;
    }
}
