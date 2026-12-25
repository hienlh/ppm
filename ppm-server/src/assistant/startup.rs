//! Starts the Assistant's wake machinery in production (`assistant-hub-startup.ts`): the wake queue with its real
//! dependencies, the watch service, restart news and the morning digest, in the reference's order (watch, restart
//! news, wake queue, digest) and stopped in reverse.
//!
//! Everything the services need from PPM is an adapter here over what the Rust server has today: the `settings` table
//! for the rows the reference keeps in its config (`assistant_wake_turns`, `server_run_log`, `assistant_restart_news`,
//! `assistant_digest_state`), the chat engine's `ChatControl` and lifecycle bus from `telegram::ports`, the
//! notification dispatcher for a watch's push. What the engine cannot give yet is named in `docs/p8-startup.md`
//! ("Gaps") and each is an explicit `None`, no-op or error here, never a guess.
use super::{
    card_store,
    digest::{self, AskOut, Cancel, Deps as DigestDeps, Digest, DigestSettings, Manager, RowState},
    card_followup, digest_cards, digest_sections, forward_blocks,
    manager_signals::{self, ManagerSignals, SignalDeps},
    waiting_cards::{self, CardOps, CardOwner, NewCard},
    restart_manager_notice,
    restart_news::{self, RowStore, Scans, SourceDeps},
    restart_scan,
    sessions,
    telegram::ports::{self, ChatControl, Lifecycle, Ports},
    wake::{TurnLog, WakeDeps, WakeItem, WakeQueue, WakeSource},
    watch::{self, WatchService},
};
use crate::{chat::socket, notifications, Server};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex},
};

/// What `/api/info` reports and a run of the server is recorded under.
pub const VERSION: &str = crate::ops::upgrade::VERSION;

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn open(s: &Server) -> Result<crate::storage::Db, String> {
    crate::storage::open_known(&s.home, Some(s.db_id)).map_err(|e| e.to_string())
}

/// One row of the `settings` table: a restart-news row, the run log, the wake-turn log or the digest's state.
struct Row {
    s: Server,
    key: &'static str,
}

impl Row {
    fn read(&self) -> Option<String> {
        let loaded = open(&self.s).and_then(|db| {
            db.query_row("SELECT value FROM settings WHERE key=?", [self.key], |r| r.get(0))
                .optional()
                .map_err(|e| e.to_string())
        });
        match loaded {
            Ok(v) => v,
            Err(e) => {
                log_warn!("assistant-startup", "could not read {}: {e}", self.key);
                None
            }
        }
    }
    fn write(&self, json: &str) {
        let saved = open(&self.s).and_then(|db| {
            db.execute("INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [self.key, json]).map_err(|e| e.to_string())
        });
        if let Err(e) = saved {
            log_warn!("assistant-startup", "could not save {}: {e}", self.key);
        }
    }
}

impl RowStore for Row {
    fn load(&self) -> Option<String> {
        self.read()
    }
    fn save(&self, json: &str) {
        self.write(json)
    }
}

impl TurnLog for Row {
    fn load(&self) -> Option<String> {
        self.read()
    }
    fn save(&self, json: &str) {
        self.write(json)
    }
}

fn row(s: &Server, key: &'static str) -> Row {
    Row { s: s.clone(), key }
}

/// The `assistant` settings row (null when unsaved).
fn assistant_settings(s: &Server) -> Result<Value, String> {
    let stored: Option<String> = open(s)?.query_row("SELECT value FROM settings WHERE key='assistant'", [], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
    Ok(stored.and_then(|raw| serde_json::from_str(&raw).ok()).unwrap_or(Value::Null))
}

/// The manager chat `id` is, if it is one (`managerChats.forSession`: the id or the one it goes by now), as the owner of
/// its cards: the project's name, the key its cards are filed under, and the manager's session id as stored.
fn manager_project(s: &Server, id: &str) -> Option<CardOwner> {
    let db = open(s).ok()?;
    let now = s.chats.canonical_of(id);
    let (name, key, path, session): (String, String, String, String) = db
        .query_row(
            &crate::chat::remembered_approvals::key_join("SELECT coalesce(p.name,''),m.project_key,m.project_path,m.session_id FROM manager_chats m LEFT JOIN projects p ON p.path=m.project_key
              WHERE m.session_id IN (?1,?2) LIMIT 1"),
            [id, now.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .ok()??;
    let project_name = if name.is_empty() { path.rsplit(['/', '\\']).find(|p| !p.is_empty()).unwrap_or("").to_owned() } else { name };
    Some(CardOwner { project_name, project_key: key, session_id: session, chat: None, design: None })
}

/// An ordinary chat of a registered project, when its waiting cards are the Assistant's to show (`ordinaryChatFor`).
fn ordinary_chat(s: &Server, id: &str) -> Option<CardOwner> {
    let place = s.chats.card_place(id)?;
    let db = open(s).ok()?;
    // The chat's project: by its folder, else by its name.
    let (name, key): (String, String) = db
        .query_row(
            "SELECT name,path FROM projects WHERE path=?1 OR name=?2 ORDER BY path=?1 DESC LIMIT 1",
            [place.project_path.as_str(), place.project_name.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .ok()??;
    let is_assistant: bool = db
        .query_row("SELECT EXISTS(SELECT 1 FROM assistant_sessions a LEFT JOIN codex_sessions c ON c.id=a.id WHERE a.id=?1 OR c.thread_id=?1)", [id], |r| r.get(0))
        .unwrap_or(false);
    let design_slug: Option<String> = db.query_row("SELECT design_slug FROM session_designs WHERE session_id=?1", [id], |r| r.get(0)).optional().ok().flatten();
    let facts = waiting_cards::ChatFacts { is_assistant, is_manager: manager_project(s, id).is_some(), extension_turn: place.extension_turn, design_slug, title: title_of(s, id) };
    waiting_cards::ordinary_chat_owner(id, &name, Some(&key), &place.provider_id, &facts)
}

/// The reports a manager chat made since `since` (`countSessionCardsSince` over `REPORT_KINDS`).
fn reports_since(s: &Server, id: &str, since: i64) -> i64 {
    let Ok(db) = open(s) else { return 0 };
    db.query_row(
        "SELECT COUNT(*) FROM assistant_cards WHERE session_id=?1 AND kind IN ('needs_decision','urgent','done','failed','digest') AND created_at>=?2",
        rusqlite::params![id, since],
        |r| r.get(0),
    )
    .unwrap_or(0)
}

/// The card store as the waiting-card mirror uses it: the server's database, every change told in order by one task.
struct LiveCards {
    s: Server,
    told: tokio::sync::mpsc::UnboundedSender<(Value, bool, &'static str)>,
}

impl LiveCards {
    fn tell(&self, db: &Connection, id: &str, waiting_moved: Option<bool>, change: &'static str) {
        if let Ok(Some(card)) = card_store::read(db, id) {
            let moved = waiting_moved.unwrap_or_else(|| card_store::is_waiting(&card));
            let _ = self.told.send((card, moved, change));
        }
    }
}

impl CardOps for LiveCards {
    fn open_request_card(&self, session_id: Option<&str>, request_id: &str) -> Option<Value> {
        let db = open(&self.s).ok()?;
        // The chat under every id it had: the one the event names, its canonical id, and a Codex chat's thread.
        let sessions = session_id.map(|id| {
            let mut ids = vec![id.to_owned(), self.s.chats.canonical_of(id)];
            for known in ids.clone() {
                if let Ok(mut q) = db.prepare("SELECT id FROM codex_sessions WHERE thread_id=?1 UNION SELECT thread_id FROM codex_sessions WHERE id=?1") {
                    if let Ok(rows) = q.query_map([&known], |r| r.get::<_, Option<String>>(0)) {
                        ids.extend(rows.flatten().flatten());
                    }
                }
            }
            ids.retain(|i| !i.is_empty());
            ids.sort();
            ids.dedup();
            serde_json::to_string(&ids).unwrap_or_default()
        });
        db.query_row(
            &crate::chat::remembered_approvals::key_join("SELECT c.*,p.name AS project_name FROM assistant_cards c LEFT JOIN projects p ON p.path=c.project_key
              WHERE c.status='open' AND c.kind IN ('approval','question')
                AND json_extract(CASE WHEN json_valid(c.payload_json) THEN c.payload_json END,'$.requestId')=?1
                AND (?2 IS NULL OR c.session_id IN (SELECT value FROM json_each(?2)))
              ORDER BY c.created_at DESC LIMIT 1"),
            rusqlite::params![request_id, sessions],
            super::cards::render,
        )
        .optional()
        .ok()
        .flatten()
    }

    fn open_mcp_sign_in_card(&self, server: &str) -> Option<Value> {
        super::mcp_sign_in_notice::open_notice(&*open(&self.s).ok()?, server)
    }

    fn create(&self, card: NewCard) {
        let Ok(db) = open(&self.s) else { return };
        let mut payload = card.payload;
        payload["projectName"] = json!(card.project_name);
        let stored = super::card_store::insert(
            &db,
            &super::card_store::NewCardRow {
                kind: card.kind,
                project_key: Some(&card.project_key),
                session_id: Some(&card.session_id),
                title: &card.title,
                body: &card.body,
                payload: &payload,
                wake: "none",
                at: now_ms(),
            },
        );
        match stored {
            Ok(id) => {
                log_info!("assistant-cards", "card {id} {} project={}", card.kind, card.project_name);
                self.tell(&db, &id, None, "created");
            }
            Err(e) => log_warn!("assistant-cards", "could not store a {} card: {e}", card.kind),
        }
    }

    fn patch_payload(&self, id: &str, patch: serde_json::Map<String, Value>, change: &'static str) {
        let Ok(mut db) = open(&self.s) else { return };
        // Read and written in one write transaction: two patches at once (the task-closure listener and a manager's
        // report) would otherwise each merge into the same old payload, and the later write would drop the other's keys.
        let Ok(tx) = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate) else { return };
        let stored: Option<Option<String>> = tx.query_row("SELECT payload_json FROM assistant_cards WHERE id=?1 AND status='open'", [id], |r| r.get(0)).optional().ok().flatten();
        let Some(raw) = stored else { return };
        let mut payload: Value = raw.and_then(|r| serde_json::from_str(&r).ok()).filter(Value::is_object).unwrap_or_else(|| json!({}));
        let merged = payload.as_object_mut().expect("an object");
        for (k, v) in patch {
            if v.is_null() {
                merged.remove(&k);
            } else {
                merged.insert(k, v);
            }
        }
        let written = tx.execute("UPDATE assistant_cards SET payload_json=?1,updated_at=?2 WHERE id=?3 AND status='open'", rusqlite::params![payload.to_string(), now_ms(), id]).unwrap_or(0) > 0;
        if written && tx.commit().is_ok() {
            self.tell(&db, id, Some(false), change);
        }
    }

    fn resolve(&self, id: &str, answer: Value) {
        let Ok(mut db) = open(&self.s) else { return };
        if let Ok(moved) = card_store::cas(&mut db, id, "open", "resolved", Some(&answer), now_ms()) {
            if let (true, Some(card)) = (moved.ok, moved.card) {
                let _ = self.told.send((card, moved.waiting_moved, "changed"));
            }
        }
    }

    fn scrub(&self, value: Value, session_id: &str) -> Value {
        self.s.vault.scrubber.scrub_in(&value, Some(session_id))
    }
}

fn main_session(s: &Server) -> Option<String> {
    sessions::main_id(&*open(s).ok()?).ok().flatten()
}

/// The provider a chat runs on (`basic::sessions::chat_provider`), else nothing.
fn provider_of(s: &Server, id: &str) -> Option<String> {
    if let Some(p) = s.chats.session_live(id).and_then(|l| l.provider_id) {
        return Some(p);
    }
    let db = open(s).ok()?;
    crate::basic::sessions::chat_provider(&db, id).map(str::to_owned)
}

fn title_of(s: &Server, id: &str) -> Option<String> {
    let db = open(s).ok()?;
    let named: Option<String> = db.query_row("SELECT title FROM session_titles WHERE session_id=?", [id], |r| r.get(0)).optional().ok()?;
    named.filter(|t| !t.is_empty()).or_else(|| db.query_row("SELECT title FROM chat_sessions WHERE id=?", [id], |r| r.get::<_, String>(0)).optional().ok().flatten().filter(|t| !t.is_empty()))
}

/// The Telegram chats bound to an Assistant session: where a watch's news also goes.
fn bound_chats(s: &Server, id: &str) -> Vec<String> {
    let Ok(db) = open(s) else { return vec![] };
    let Ok(mut stmt) = db.prepare("SELECT telegram_chat_id FROM assistant_telegram_bindings WHERE session_id=? ORDER BY updated_at") else { return vec![] };
    let rows = stmt.query_map([id], |r| r.get::<_, String>(0)).map(|rows| rows.flatten().collect()).unwrap_or_default();
    rows
}

/// Quiet hours now; a settings row that cannot be read counts as quiet, as the queue treats an `Err`.
fn quiet_now(s: &Server) -> Result<bool, String> {
    let settings = assistant_settings(s)?;
    Ok(super::quiet_hours::in_quiet(now_ms(), &super::quiet_hours::Quiet::from_settings(&settings), settings["timezone"].as_str()))
}

pub fn wake_deps(s: &Server, control: Arc<dyn ChatControl>) -> WakeDeps {
    let mut deps = WakeDeps::new(control, Arc::new(now_ms));
    let (p, c, q, w) = (s.clone(), s.clone(), s.clone(), s.clone());
    deps.provider = Arc::new(move |id| provider_of(&p, id));
    deps.canon = Arc::new(move |id| c.chats.assistant_canonical(id));
    deps.quiet = Arc::new(move || quiet_now(&q));
    deps.turn_log = Arc::new(row(s, "assistant_wake_turns"));
    deps.interrupt_waits = Arc::new(move |id| w.collab_waits.incoming(id, json!({"kind": "ppm", "queued": true})));
    deps
}

fn watch_deps(s: &Server, control: Arc<dyn ChatControl>) -> watch::Deps {
    let trace_home = s.home.clone();
    let (d, c, t, p, b, n) = (s.clone(), s.clone(), s.clone(), s.clone(), s.clone(), s.clone());
    watch::Deps {
        db: Arc::new(move || open(&d)),
        control,
        now: Arc::new(now_ms),
        canon: Arc::new(move |id| c.chats.assistant_canonical(id)),
        title: Arc::new(move |id| title_of(&t, id)),
        provider: Arc::new(move |id| provider_of(&p, id)),
        bound_chats: Arc::new(move |id| bound_chats(&b, id)),
        // A watch's push goes out as a `done` notification (`watch-push.ts`).
        notify: Arc::new(move |payload| {
            let s = n.clone();
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(async move {
                    notifications::broadcast(&s, "done", payload, notifications::Options::default()).await;
                });
            }
        }),
        turn_end_since: Arc::new(move |id, since| crate::session_trace::turn_end_since(&trace_home, id, since).ok().flatten()),
        emit: Arc::new(|kind, payload| {
            let _ = watch::watch_events().send((kind.to_owned(), payload));
        }),
    }
}

fn digest_managers(s: &Server) -> Vec<Manager> {
    let Ok(db) = open(s) else { return vec![] };
    let Ok(mut stmt) = db.prepare(
        &crate::chat::remembered_approvals::key_join("SELECT m.project_key,coalesce(p.name,''),m.project_path,m.session_id,m.provider_id,m.digest,m.telegram_detail
           FROM manager_chats m LEFT JOIN projects p ON p.path=m.project_key ORDER BY m.assigned_at"),
    ) else {
        return vec![];
    };
    let rows = stmt
        .query_map([], |r| {
            let (key, name, path): (String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
            let name = if name.is_empty() { path.rsplit(['/', '\\']).find(|p| !p.is_empty()).unwrap_or("").to_owned() } else { name };
            Ok(Manager { project_key: key, project_name: name, project_path: path, session_id: r.get(3)?, provider_id: r.get(4)?, digest: r.get(5)?, title_only: r.get::<_, String>(6)? == "title" })
        })
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default();
    rows
}

fn report_withdraw_on(s: &Server) -> bool {
    let Ok(db) = open(s) else { return false };
    let Ok(ai) = crate::chat::prepare::config(&db) else { return false };
    ai["ppm_tools"]["report_withdraw"].as_bool().unwrap_or(false)
}

const DIGEST_NEWS_ITEMS: usize = 12;

struct PendingCardRow {
    id: String,
    kind: String,
    project_name: String,
    session_id: Option<String>,
    title: String,
    body: Option<String>,
    payload: Value,
    created_at: i64,
}

fn card_wake_news(row: &PendingCardRow) -> Value {
    if row.kind == "digest" {
        if let Some(projects) = row.payload["projects"].as_array() {
            let mut items: Vec<String> = Vec::new();
            let mut body_parts: Vec<String> = Vec::new();
            for p in projects {
                let name = p["name"].as_str().unwrap_or("project");
                let state = p["state"].as_str().unwrap_or("no_answer");
                let p_items = p["items"].as_array();
                let count = p_items.map_or(0, Vec::len);
                if state == "answered" {
                    body_parts.push(format!("{name}: {count} item(s)"));
                } else {
                    body_parts.push(format!("{name}: no answer"));
                }
                if let Some(arr) = p_items {
                    for item in arr {
                        if items.len() >= DIGEST_NEWS_ITEMS {
                            break;
                        }
                        if let Some(s) = item.as_str() {
                            items.push(format!("{name}: {s}"));
                        }
                    }
                }
            }
            let body = body_parts.join("; ");
            let mut notice = json!({
                "kind": "report",
                "key": row.id,
                "project": "",
                "sessionId": "",
                "at": row.created_at,
                "reportKind": "digest",
                "title": row.title,
            });
            if !body.is_empty() {
                notice["body"] = json!(body);
            }
            if !items.is_empty() {
                notice["items"] = json!(items);
            }
            return notice;
        }
    }
    let report_kind = match row.kind.as_str() {
        // A manager's blocked answer, filed by PPM as a report (`card_owed_answer`).
        _ if row.payload["blocked"] == true => "blocked",
        "done" | "failed" | "urgent" | "digest" => row.kind.as_str(),
        _ => "done",
    };
    let mut notice = json!({
        "kind": "report",
        "key": row.id,
        "project": row.project_name,
        "sessionId": row.session_id.as_deref().unwrap_or(""),
        "at": row.created_at,
        "reportKind": report_kind,
        "title": row.title,
    });
    if let Some(body) = row.body.as_deref().filter(|b| !b.is_empty()) {
        notice["body"] = json!(body);
    }
    if let Some(items) = row.payload["items"].as_array().filter(|a| !a.is_empty()) {
        notice["items"] = json!(items);
    }
    if row.payload["subagent"] == true {
        notice["subagent"] = json!(true);
    }
    notice
}

/// Wake source for `assistant_cards` rows with `wake = 'pending'` (`manager-wake-sources.ts::createCardWakeSource`).
struct CardWakeSource {
    s: Server,
}

impl CardWakeSource {
    fn new(s: Server) -> Arc<Self> {
        Arc::new(Self { s })
    }
    fn pending_rows(&self) -> Vec<PendingCardRow> {
        let Ok(db) = open(&self.s) else { return vec![] };
        let Ok(mut stmt) = db.prepare(
            &crate::chat::remembered_approvals::key_join("SELECT c.id, c.kind, coalesce(p.name, 'a project'), c.session_id, c.title, c.body, c.payload_json, c.created_at
               FROM assistant_cards c LEFT JOIN projects p ON p.path = c.project_key
              WHERE c.wake = 'pending' ORDER BY c.created_at"),
        ) else {
            return vec![];
        };
        stmt.query_map([], |r| {
            let payload_raw: String = r.get(6)?;
            let payload: Value = serde_json::from_str(&payload_raw).unwrap_or_else(|_| json!({}));
            Ok(PendingCardRow {
                id: r.get(0)?,
                kind: r.get(1)?,
                project_name: r.get(2)?,
                session_id: r.get(3)?,
                title: r.get(4)?,
                body: r.get(5)?,
                payload,
                created_at: r.get(7)?,
            })
        })
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
    }
    fn mark_delivered(&self, id: &str) {
        if let Ok(db) = open(&self.s) {
            let _ = db.execute("UPDATE assistant_cards SET wake = 'delivered' WHERE id = ?", [id]);
        }
    }
    fn finish(&self, items: &[WakeItem]) {
        for item in items {
            self.mark_delivered(&item.key);
        }
    }
}

/// The wake queue name of [`CardWakeSource`].
pub(crate) const CARD_WAKE_SOURCE_NAME: &str = "cards";

impl WakeSource for CardWakeSource {
    fn name(&self) -> &'static str {
        CARD_WAKE_SOURCE_NAME
    }
    fn sessions(&self) -> Vec<String> {
        if self.pending_rows().is_empty() {
            return vec![];
        }
        main_session(&self.s).into_iter().collect()
    }
    fn pending(&self, session_id: &str) -> Vec<WakeItem> {
        let Some(main) = main_session(&self.s) else { return vec![] };
        if self.s.chats.canonical_of(session_id) != self.s.chats.canonical_of(&main) {
            return vec![];
        }
        self.pending_rows()
            .into_iter()
            .map(|row| WakeItem {
                key: row.id.clone(),
                at: row.created_at,
                urgent: row.kind == "urgent",
                cap_exempt: false,
                watch: None,
                news: Some(card_wake_news(&row)),
            })
            .collect()
    }
    fn delivered(&self, _session_id: &str, items: &[WakeItem], _text: &str) {
        self.finish(items);
    }
    fn ended(&self, _session_id: &str, items: &[WakeItem], _by: &str) {
        self.finish(items);
    }
    fn failed(&self, _session_id: &str, items: &[WakeItem], _why: &str) -> bool {
        let mut retry = false;
        for item in items {
            let again = open(&self.s).and_then(|db| super::report_wake::failed(&db, &item.key).map_err(|e| e.to_string())).unwrap_or(true);
            if !again {
                log_warn!("assistant-wake", "card {}: wake exhausted after three tries; the card stands", item.key);
            } else {
                retry = true;
            }
        }
        retry
    }
}

fn digest_deps(s: &Server, wake_queue: WakeQueue) -> DigestDeps {
    let (st, ms, mn, cn, ex, cr, ask, wt, rs, vl, js) = (
        s.clone(),
        s.clone(),
        s.clone(),
        s.clone(),
        s.clone(),
        s.clone(),
        s.clone(),
        s.clone(),
        s.clone(),
        s.clone(),
        s.clone(),
    );
    DigestDeps {
        clock: Arc::new(super::telegram::card_relay::SystemClock),
        settings: Arc::new(move || {
            let settings = assistant_settings(&st).unwrap_or(Value::Null);
            let d = &settings["digest"];
            (
                DigestSettings { enabled: d["enabled"].as_bool().unwrap_or(true), time: d["time"].as_str().unwrap_or("08:00").to_owned() },
                settings["timezone"].as_str().filter(|z| !z.is_empty()).map(str::to_owned),
            )
        }),
        managers: Arc::new(move || digest_managers(&ms)),
        main_session: Arc::new(move || main_session(&mn)),
        state: Arc::new(RowState(Arc::new(row(s, digest::DIGEST_STATE_ROW)))),
        deliver_ask: Arc::new(move |manager, from, register_pending| {
            let s = ask.clone();
            Box::pin(async move {
                let withdraw = report_withdraw_on(&s);
                let body = digest::digest_ask_text(withdraw);
                let from_provider = provider_of(&s, &from).unwrap_or_else(|| "claude".into());
                let from_title = title_of(&s, &from).unwrap_or_else(|| "PPM Assistant".into());
                let content = forward_blocks::encode_digest_ask_blocks(
                    &body,
                    &from,
                    &from_provider,
                    &from_title,
                    now_ms(),
                );
                let chat = socket::open_for_delivery_provider(
                    s.clone(),
                    manager.project_name.clone(),
                    manager.session_id.clone(),
                    &manager.provider_id,
                )
                .await
                .map_err(|e| e.1)?;
                let running_before = chat.live().running;
                let client_message_id = format!("session-{}", uuid::Uuid::new_v4());
                // Register BEFORE submitting so a fast `turn_started` event cannot beat `pending.insert`.
                register_pending(&client_message_id);
                chat.submit(json!({
                    "type": "message",
                    "clientMessageId": client_message_id,
                    "content": content,
                    "images": [],
                    "priority": "later",
                    "_origin": "session",
                    "_queuedBy": from,
                }))
                .map_err(|e| e.to_string())?;
                let mut notice = json!({
                    "kind": "assistant",
                    "sessionId": from,
                    "title": forward_blocks::normalize_from_session_title(&from_title).chars().take(160).collect::<String>(),
                });
                if running_before {
                    notice["queued"] = json!(true);
                }
                s.collab_waits.incoming(&manager.session_id, notice);
                // Never infer `started` from Handle::submit: `taken` is persisted ONLY when `turn_started`
                // carrying this exact `client_message_id` arrives via `on_turn_bound`.
                Ok(AskOut { client_message_id, started: false })
            })
        }),
        on_turn_bound: Arc::new(|hear| -> Cancel {
            let Some(ports) = ports::get() else { return Box::new(|| {}) };
            let mut rx = ports.lifecycle.subscribe();
            let Ok(rt) = tokio::runtime::Handle::try_current() else { return Box::new(|| {}) };
            let handle = rt.spawn(async move {
                loop {
                    match rx.recv().await {
                        Ok(Lifecycle::Stream { event, .. })
                            if event["type"] == "turn_started" =>
                        {
                            if let Some(cid) = event["clientMessageId"].as_str().filter(|s| !s.is_empty()) {
                                hear(cid);
                            }
                        }
                        Ok(_) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            });
            Box::new(move || handle.abort())
        }),
        existing_card: Arc::new(move |date| digest_cards::existing(&*open(&ex)?, date).map_err(|e| e.to_string())),
        create_card: Arc::new(move |mut card| {
            let mut db = open(&cr)?;
            // ppm/154: the lessons waiting on the person, one line on the digest.
            if let Some(line) = crate::learn::digest_line(&db) {
                card["payload"]["learning"] = line;
            }
            super::card_weekly_stats::add_to_digest(&db, &mut card);
            let (id, created) = digest_cards::create(&mut db, &card, now_ms()).map_err(|e| e.to_string())?;
            if created {
                if let Ok(Some(rendered)) = card_store::read(&db, &id) {
                    let s = cr.clone();
                    if let Ok(rt) = tokio::runtime::Handle::try_current() {
                        rt.spawn(async move {
                            card_store::announce(&s, &rendered, false, "created").await;
                        });
                    }
                }
                if card["wake"] == true {
                    if let Some(main) = main_session(&cr) {
                        wake_queue.schedule(&main);
                    }
                }
            }
            Ok(id)
        }),
        canonical: Arc::new(move |id| crate::basic::sessions::live_id_for_server(&cn, id)),
        waiting_tasks: Some(Arc::new(move |project_key| {
            let db = open(&wt)?;
            digest_sections::waiting_tasks(&db, project_key, now_ms())
        })),
        resurfaced: Some(Arc::new(move |date| {
            let mut db = open(&rs)?;
            digest_sections::resurfaced(&mut db, date, now_ms())
        })),
        voice_learned: Some(Arc::new(move |date| {
            let db = open(&vl)?;
            digest_sections::voice_learned(&db, date, now_ms())
        })),
        journal_suggestions: Some(Arc::new(move |date| {
            let db = open(&js)?;
            let title_only: std::collections::HashSet<String> = digest_managers(&js)
                .into_iter()
                .filter(|m| m.title_only)
                .map(|m| m.project_key)
                .collect();
            digest_sections::journal_suggestions(&db, date, &|k| title_only.contains(k))
        })),
    }
}

/// Both restart scans for `start` (`scanLive`): the chats cut off mid-turn, then the chats between turns whose
/// background work stopped.
fn scan_restart(s: &Server, start: &restart_news::ServerStart) -> Result<Scans, String> {
    let db = open(s)?;
    let trace = crate::session_trace::open(&s.home).map_err(|e| e.to_string())?;
    let probe = restart_scan::TaskOutputProbe::new(restart_scan::claude_task_bases());
    let deps = restart_scan::LiveDeps::new(&db, Box::new(|id| provider_of(s, id)), Some(probe));
    let previous = start.previous.as_ref();
    let (cut_off, background) = restart_scan::scan(&trace, &deps, previous.map_or(0, |p| p.started_at), start.run.started_at, previous.and_then(|p| p.stopped_at))
        .map_err(|e| e.to_string())?;
    log_info!("restart-news", "{} chat(s) cut off, {} chat(s) with background work stopped", cut_off.chats.len() as u64 + cut_off.more, background.chats.len() as u64 + background.more);
    Ok(Scans { cut_off, background })
}

/// How long after a start PPM waits before telling the managers: the chat engine is up by then, and a chat that started
/// working again in the meantime is left out.
const RESTART_NOTICE_DELAY: std::time::Duration = std::time::Duration::from_secs(20);

/// The restart safety net (`restart_manager_notice`): each project's manager chat is told, in the PPM Assistant's name,
/// which of its chats this restart cut off, so resuming them does not hang on the Assistant's restart news turn.
fn tell_managers_after_restart(s: Server, restart: Value, scans: Scans) {
    if scans.cut_off.chats.is_empty() && scans.background.chats.is_empty() {
        return;
    }
    let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
    rt.spawn(async move {
        tokio::time::sleep(RESTART_NOTICE_DELAY).await;
        let Some(from) = main_session(&s) else {
            log_warn!("restart-news", "no PPM Assistant session to tell the managers about the restart in the name of");
            return;
        };
        let from_provider = provider_of(&s, &from).unwrap_or_else(|| "claude".into());
        let from_title = title_of(&s, &from).unwrap_or_else(|| "PPM Assistant".into());
        let cut: Vec<Value> = scans.cut_off.chats.iter().filter(|c| still_cut_off(&s, c)).cloned().collect();
        let managers: Vec<restart_manager_notice::ManagerRef> = digest_managers(&s)
            .into_iter()
            .map(|m| restart_manager_notice::ManagerRef { project_name: m.project_name, session_id: m.session_id, provider_id: m.provider_id })
            .collect();
        for n in restart_manager_notice::build_notices(&restart, &cut, &scans.background.chats, &managers) {
            let content = restart_manager_notice::encode(&n, &from, &from_provider, &from_title, now_ms());
            match deliver_in_assistants_name(&s, &n.project_name, &n.session_id, &n.provider_id, &from, &from_title, content).await {
                Ok(()) => log_info!("restart-news", "told the manager chat of {} about {} chat(s) the restart cut off", n.project_name, n.restart_chats.len()),
                Err(e) => log_warn!("restart-news", "could not tell the manager chat of {} about the restart: {e}", n.project_name),
            }
        }
    });
}

/// Puts `content` (already carrying its provenance and from-session blocks) into a manager chat as a message from the
/// PPM Assistant, behind any turn running there, the way the morning digest's ask goes in.
async fn deliver_in_assistants_name(s: &Server, project_name: &str, session_id: &str, provider_id: &str, from: &str, from_title: &str, content: String) -> Result<(), String> {
    let chat = socket::open_for_delivery_provider(s.clone(), project_name.to_owned(), session_id.to_owned(), provider_id).await.map_err(|e| e.1)?;
    let running_before = chat.live().running;
    chat.submit(json!({
        "type": "message",
        "clientMessageId": format!("session-{}", uuid::Uuid::new_v4()),
        "content": content,
        "images": [],
        "priority": "later",
        "_origin": "session",
        "_queuedBy": from,
    }))
    .map_err(|e| e.to_string())?;
    let mut notice = json!({
        "kind": "assistant",
        "sessionId": from,
        "title": forward_blocks::normalize_from_session_title(from_title).chars().take(160).collect::<String>(),
    });
    if running_before {
        notice["queued"] = json!(true);
    }
    s.collab_waits.incoming(session_id, notice);
    Ok(())
}

/// Whether a listed chat still waits when the news goes out; a database that cannot be read leaves it listed.
fn still_cut_off(s: &Server, chat: &Value) -> bool {
    let (Ok(db), Ok(trace)) = (open(s), crate::session_trace::open(&s.home)) else { return true };
    restart_scan::still_cut_off(&db, &trace, chat["sessionId"].as_str().unwrap_or(""), chat["restartAt"].as_i64().unwrap_or(0))
}

/// Everything started, so `stop` can end it in reverse order.
pub struct Started {
    pub queue: WakeQueue,
    pub watch: WatchService,
    pub digest: Digest,
    /// What this run's start was recorded as, when it was recorded.
    pub start: Option<restart_news::ServerStart>,
    save_listener: Mutex<Option<super::save_listeners::Subscription>>,
    card_news: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// The waiting-card mirror's listener and the task telling its card changes.
    mirror: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

static STARTED: Mutex<Option<Arc<Started>>> = Mutex::new(None);

pub fn started() -> Option<Arc<Started>> {
    STARTED.lock().unwrap().clone()
}

/// Whether an active Assistant watch report turn holds back the chat's own "Chat completed" alert
/// (`assistant-watch.service.ts:144`).
pub(crate) fn suppresses_done_notification(session_id: &str) -> bool {
    started().is_some_and(|st| st.watch.holds_alert_for(session_id))
}

/// Records this run, queues its restart news, and starts the services. Calling it again replaces the first run's
/// services (a test restarts one server in one process); returns `None` when no chat engine is installed.
pub fn start(s: Server) -> Option<Arc<Started>> {
    let Ports { control, lifecycle } = ports::get()?;
    stop();
    // The cards the user answered that no turn read yet, the previous run's included: before any turn can start, so the
    // restart news of an install the user approved on a card still says they approved it.
    super::card_notes::install_store(Arc::new(row(&s, super::card_notes::CARD_NOTES_ROW)));

    let queue = WakeQueue::new(wake_deps(&s, control.clone()));
    let watch = WatchService::new(watch_deps(&s, control.clone()), queue.clone());

    // The run log and this start's news, before anything can ask for it.
    let now = now_ms();
    let given = restart_news::read_start_reason_env(|k| std::env::var(k).ok());
    let home = s.home.clone();
    let log = row(&s, restart_news::SERVER_RUN_LOG_ROW);
    let news_row = Arc::new(row(&s, restart_news::RESTART_NEWS_ROW));
    let enabled = {
        let s = s.clone();
        move || assistant_settings(&s).map(|a| a["restart_news"] != false).unwrap_or(true)
    };
    let start = restart_news::record_server_start(&log, now, std::process::id() as i64, VERSION, crate::ops::upgrade::BUILD_SHA, given.as_ref(), |previous| {
        restart_news::take_ordered_stop(&home, previous.pid, previous.started_at, now)
    });
    // The previous run's start bounds both scans: older unfinished work is not this restart's doing.
    let found: Mutex<Option<Scans>> = Mutex::new(None);
    let queued = restart_news::queue_start(&start, &*news_row, &enabled, |st| {
        let scans = scan_restart(&s, st);
        if let Ok(sc) = &scans {
            *found.lock().unwrap() = Some(sc.clone());
        }
        scans
    });
    if let Some(scans) = found.into_inner().unwrap().filter(|_| queued) {
        tell_managers_after_restart(s.clone(), start.restart.clone(), scans);
    }
    // AI messages the last run dropped unread while they waited behind a card (killed, crashed or stopped): taken off the
    // disk now, before any chat can send, and each sender told once, a few seconds apart.
    if let Some(left) = crate::chat::messages_behind_cards::take_left_list(&s) {
        tokio::spawn(crate::chat::messages_behind_cards::tell_senders_after_restart(s.clone(), left, crate::chat::messages_behind_cards::NOTE_GAP));
    }

    // Order of the reference: watch, restart news, wake queue, digest.
    watch.start(lifecycle.subscribe());
    let (mn, cn, ms, sc) = (s.clone(), s.clone(), s.clone(), s.clone());
    queue.add_source(restart_news::create_source(SourceDeps {
        store: news_row,
        main_session: Arc::new(move || main_session(&mn)),
        canonical: Arc::new(move |id| crate::basic::sessions::live_id_for_server(&cn, id)),
        managers: Arc::new(move || Ok(digest_managers(&ms).into_iter().map(|m| (m.project_name, m.session_id)).collect())),
        still_cut_off: Some(Arc::new(move |c| still_cut_off(&sc, c))),
        task_output_probe: Some(Arc::new(|| {
            let probe = restart_scan::TaskOutputProbe::new(restart_scan::claude_task_bases());
            Arc::new(move |session: &str, task: &str, since: i64| probe.written_since(session, task, since)) as restart_news::TaskOutputProbe
        })),
        now: Arc::new(now_ms),
        enabled: Some(Arc::new(enabled)),
    }));
    // Memory waits that last, found by the chat alerts: one line each for the main session.
    let news_source = super::memory_wait_news::source();
    news_source.bind(Some({
        let (ms, cs, ws, ls, weak) = (s.clone(), s.clone(), s.clone(), s.clone(), queue.downgrade());
        super::memory_wait_news::Binding {
            main_session: Arc::new(move || main_session(&ms)),
            canon: Arc::new(move |id| cs.chats.assistant_canonical(id)),
            on_news: Arc::new(move |id| {
                if let Some(queue) = weak.upgrade() {
                    queue.schedule(id);
                }
            }),
            // The chat's live wait. A wait asked under another id the chat went by (a Codex thread id) is the same chat's,
            // as the alerts read it.
            live_wait: Arc::new(move |id| {
                ws.memory_waits.list().into_iter().find(|w| w.session_id == id || ws.chats.canonical_of(&w.session_id) == id).map(|w| {
                    crate::tasks::child_alerts::alerts::LiveWait {
                        needs_gb: crate::memory_guard::config::fmt_gb_number(w.free_gb),
                        note: crate::tasks::child_alerts::alerts::note_suffix(&w),
                    }
                })
            }),
            free_mb: Arc::new(|| crate::metrics::read_system_commit().map(|c| c.free_mb)),
            // The memory guard's own warning floor: the user's `ai.memory_warn_free_gb` when set, else the guard's
            // default scaled to this machine's commit limit (read as the guard reads it, once per delivered news).
            machine_low: Arc::new(move |mb| {
                let ai = open(&ls)
                    .ok()
                    .and_then(|db| db.query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get::<_, String>(0)).optional().ok().flatten())
                    .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                    .unwrap_or_else(|| json!({}));
                let floor = crate::memory_guard::config::memory_guard_settings(&ai).warn_free_gb;
                crate::memory_guard::config::below_free_gb(mb, floor)
            }),
            now: Arc::new(|| jiff::Timestamp::now().as_millisecond()),
        }
    }));
    queue.add_source(news_source);
    // A watched machine back online after being offline (ppm/404 P2): told by the live-state refresher below, and
    // carried by the next turn PPM opens for other news (it never opens one itself).
    let back_source = super::machine_back_news::source();
    back_source.bind(Some({
        let (ms, cs) = (s.clone(), s.clone());
        super::machine_back_news::Binding {
            main_session: Arc::new(move || main_session(&ms)),
            canon: Arc::new(move |id| cs.chats.assistant_canonical(id)),
        }
    }));
    queue.add_source(back_source.clone());
    // The live state every Assistant turn shows (memory, disks, watched machines), read once a minute.
    let live_refresher = super::live_state::start(
        s.clone(),
        Arc::new(move |name: &str, host: Option<&str>, offline_ms: i64| {
            back_source.add(super::machine_back_news::MachineBack { name: name.to_owned(), host: host.map(str::to_owned), at: now_ms(), offline_ms });
        }),
    );
    queue.add_source(CardWakeSource::new(s.clone()));
    // Messages managers wrote to the Assistant (`message_assistant`, a blocked card's `needs`).
    queue.add_source(crate::ai_messages::wake_source::AiMessageSource::new(s.clone()));
    // Late replies (`createLateReplySource`): a manager answering a message nobody waited for, news for the asker.
    let late = {
        let cl = s.clone();
        manager_signals::LateReplySource::for_queue(Arc::new(move |id| cl.chats.assistant_canonical(id)), &queue)
    };
    queue.add_source(late.clone());
    // The cards every chat waits on, mirrored for the Assistant: stored here, told in order by one task.
    let (told, mut to_tell) = tokio::sync::mpsc::unbounded_channel::<(Value, bool, &'static str)>();
    let announcer = {
        let s = s.clone();
        tokio::spawn(async move {
            while let Some((card, moved, change)) = to_tell.recv().await {
                card_store::announce(&s, &card, moved, change).await;
            }
        })
    };
    let (mp, cm, oc, sh, ex, rs) = (s.clone(), s.clone(), s.clone(), s.clone(), s.clone(), s.clone());
    let overdue_test_ms = std::env::var("PPM_APPROVAL_OVERDUE_MS").ok().and_then(|v| v.parse::<u64>().ok()).filter(|&ms| ms > 0);
    let signals = ManagerSignals::new(SignalDeps {
        manager_for: Arc::new(move |id| manager_project(&mp, id)),
        chat_for: Arc::new(move |id| ordinary_chat(&oc, id)),
        cards: Arc::new(LiveCards { s: s.clone(), told }),
        showing: Arc::new(move |id| sh.chats.card_place(id).and_then(|p| p.showing)),
        expires_at: Arc::new(move |id| ex.collab_approvals.expires_at(id)),
        // An end-to-end test shortens the wait (`PPM_APPROVAL_OVERDUE_MS`); nothing else sets it.
        reports_since: Arc::new(move |id, since| reports_since(&rs, id, since)),
        grace_ms: manager_signals::FAILED_CARD_GRACE_MS,
        overdue_ms: overdue_test_ms.unwrap_or(manager_signals::APPROVAL_OVERDUE_MS),
        // Told again at 20 minutes and an hour: the test's shortened first wait keeps only the first.
        overdue_repeats_ms: if overdue_test_ms.is_some() { Vec::new() } else { crate::chat::approval_overdue::APPROVAL_OVERDUE_REPEATS_MS.to_vec() },
        canon: Arc::new(move |id| crate::basic::sessions::live_id_for_server(&cm, id)),
        now: Arc::new(now_ms),
        answers_card_reply: Arc::new(|id| card_followup::tracker().is_some_and(|t| !t.answering(Some(id)).is_empty())),
        late_reply: Arc::new(move |reply| late.add(reply)),
    });
    manager_signals::install(Some(signals.clone()));
    let mirror = {
        let mut rx = lifecycle.subscribe();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(event) => signals.on_lifecycle(&event),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
        })
    };
    queue.start(lifecycle.subscribe());
    // A new card may carry news: the main session hears of it as soon as the queue lets it.
    let card_news = {
        let (s, queue) = (s.clone(), queue.clone());
        let mut changes = super::card_store::changes().subscribe();
        tokio::spawn(async move {
            loop {
                match changes.recv().await {
                    Ok(c) if c.change == "created" => {
                        if let Some(main) = main_session(&s) {
                            queue.schedule(&main);
                        }
                    }
                    // card_store::announce persists answer notes before this lossy broadcast.
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => break,
                }
            }
        })
    };
    // Match TS `assistant-cards-startup.ts`: prune closed non-pending cards past 90 days and
    // settle any open approval/question cards whose provider request died on restart before
    // serving HTTP or waking the Assistant.
    match open(&s) {
        Ok(mut db) => {
            let now = now_ms();
            match card_store::prune_old_card_rows(&db, now.saturating_sub(card_store::CARD_RETENTION_MS)) {
                Ok(n) if n > 0 => log_info!("assistant-cards", "{n} card(s) older than 90 days and no longer waiting removed"),
                Ok(_) => {}
                Err(e) => log_warn!("assistant-cards", "could not prune old cards: {e}"),
            }
            match card_store::sweep_gone_request_cards(&mut db, now, |sid| s.chats.live_card_state(sid)) {
                Ok(swept) if !swept.is_empty() => {
                    log_info!("assistant-cards", "{} approval or question card(s) no longer waiting after a restart", swept.len());
                }
                Ok(_) => {}
                Err(e) => log_warn!("assistant-cards", "could not settle the cards a restart left: {e}"),
            }
            match crate::org::sweep_stale_rules_cards_in_db(&mut db, now) {
                Ok(swept) if !swept.is_empty() => {
                    log_info!("assistant-cards", "{} rules card(s) closed: their layer no longer holds the change", swept.len());
                }
                Ok(_) => {}
                Err(e) => log_warn!("assistant-cards", "could not check the open rules cards: {e}"),
            }
        }
        Err(e) => log_warn!("assistant-cards", "could not open database for startup sweep: {e}"),
    }
    queue.tick();
    // A card about a task follows the task: told it was closed, and kept until the user dismisses it.
    let task_closure = super::card_task_closure::start(s.clone());
    // Snoozed cards come back when due; the first pass catches up what fell due while PPM was off.
    let snooze_wake = super::card_snooze_service::spawn_wake_loop(s.clone());
    let card_stats = super::card_weekly_stats::start(s.clone());
    // A decision card held behind its series goes to the user as soon as the card ahead of it is answered.
    let card_queue = super::card_queue::start(s.clone());

    let digest = Digest::new(digest_deps(&s, queue.clone()));
    digest.start();
    let rearm = digest.clone();
    let subscription = s.assistant_saves.subscribe(move |before, after| {
        if before["digest"] != after["digest"] || before["timezone"] != after["timezone"] {
            rearm.rearm();
        }
    });

    let started = Arc::new(Started { queue, watch, digest, start: Some(start), save_listener: Mutex::new(Some(subscription)), card_news: Mutex::new(Some(card_news)), mirror: Mutex::new(vec![mirror, announcer, task_closure, snooze_wake, card_stats, card_queue, live_refresher]) });
    *STARTED.lock().unwrap() = Some(started.clone());
    Some(started)
}

/// Stops what `start` started, in reverse order.
pub fn stop() {
    let Some(started) = STARTED.lock().unwrap().take() else { return };
    started.save_listener.lock().unwrap().take();
    if let Some(task) = started.card_news.lock().unwrap().take() {
        task.abort();
    }
    manager_signals::install(None);
    super::memory_wait_news::source().bind(None);
    super::machine_back_news::source().bind(None);
    for task in started.mirror.lock().unwrap().drain(..) {
        task.abort();
    }
    started.digest.stop();
    started.queue.stop();
    started.watch.stop();
}

/// Clean shutdown sequence invoked by `main.rs`'s unified signal handler (Unix SIGTERM/SIGINT,
/// Windows console control events and `.server-shutdown` file): writes the clean stop row first
/// (matching TS `noteServerStop`, on a blocking thread so `busy_timeout` never stalls async tasks),
/// then stops PTYs, always-on script schedules (`scheduler-core.ts::stop`), the Telegram bridge,
/// and the memory host concurrently, before stopping command scopes and tearing down the Assistant
/// wake services.
pub(crate) async fn shutdown(s: &Server, trigger: &str) {
    shutdown_inner(s, Some(trigger)).await;
}

/// Unclean teardown when the HTTP listener exits with an error: runs the same resource teardown as
/// `shutdown`, but deliberately omits `record_clean_stop` so the next start reads this run as a crash.
pub(crate) async fn shutdown_unclean(s: &Server) {
    shutdown_inner(s, None).await;
}

async fn shutdown_inner(s: &Server, trigger: Option<&str>) {
    if let Some(trigger) = trigger {
        let s_stop = s.clone();
        let trigger_owned = trigger.to_owned();
        let _ = tokio::task::spawn_blocking(move || record_clean_stop(&s_stop, &trigger_owned)).await;
    }
    // Before any chat goes, clean stop or not: the list of AI messages still waiting behind a card is brought up to date
    // for the next start (it is kept on disk as it changes, so a kill leaves it too). On a blocking thread: it writes the
    // database.
    let s_cards = s.clone();
    let _ = tokio::task::spawn_blocking(move || crate::chat::messages_behind_cards::record_on_shutdown(&s_cards)).await;
    tokio::join!(
        s.terminals.kill_all(),
        crate::schedules::stop(s),
        super::telegram::bridge::stop(),
        s.memory_host.stop(),
        s.references.stop(),
    );
    crate::chat_session_processes::stop_command_scopes_sync();
    stop();
}

#[cfg(any(windows, test))]
pub(crate) fn take_shutdown_file(path: &std::path::Path) -> bool {
    if path.exists() {
        let _ = std::fs::remove_file(path);
        true
    } else {
        false
    }
}

/// A clean stop of this run (the reference's `noteServerStop`); a supervised stop is also told by the supervisor's
/// ordered-stop note.
pub fn record_clean_stop(s: &Server, trigger: &str) {
    if let Some(started) = started() {
        if let Some(run) = started.start.as_ref().map(|st| st.run.started_at) {
            restart_news::record_server_stop(&row(s, restart_news::SERVER_RUN_LOG_ROW), run, now_ms(), trigger);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_wake_news_formats_digest_notice_matching_ts_shape() {
        let row = PendingCardRow {
            id: "card-digest-1".into(),
            kind: "digest".into(),
            project_name: String::new(),
            session_id: None,
            title: "Morning digest · 2 projects, 2 items".into(),
            body: None,
            payload: json!({
                "date": "2026-12-01",
                "projects": [
                    {"name": "alpha", "state": "answered", "items": ["CI green", "PR #12"]},
                    {"name": "beta", "state": "no_answer", "items": []},
                ]
            }),
            created_at: 1_764_576_000_000,
        };
        assert_eq!(
            card_wake_news(&row),
            json!({
                "kind": "report",
                "key": "card-digest-1",
                "project": "",
                "sessionId": "",
                "at": 1_764_576_000_000i64,
                "reportKind": "digest",
                "title": "Morning digest · 2 projects, 2 items",
                "body": "alpha: 2 item(s); beta: no answer",
                "items": ["alpha: CI green", "alpha: PR #12"],
            })
        );
    }

    #[test]
    fn take_shutdown_file_consumes_marker_once() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join(".server-shutdown");
        assert!(!take_shutdown_file(&marker));
        std::fs::write(&marker, "1").unwrap();
        assert!(take_shutdown_file(&marker));
        assert!(!marker.exists());
        assert!(!take_shutdown_file(&marker));
    }

    #[tokio::test]
    async fn shutdown_stops_always_on_scheduler_supervisor() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        assert!(!server.schedules.always().is_shut_down());
        shutdown(&server, "SIGTERM").await;
        assert!(server.schedules.always().is_shut_down());
    }

    #[test]
    fn record_server_stop_retries_transient_db_lock_and_ignores_sustained_lock() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let store = row(&server, restart_news::SERVER_RUN_LOG_ROW);
        let first = restart_news::record_server_start(&store, 1_000, 42, VERSION, None, None, |_| None);
        assert_eq!(first.run.started_at, 1_000);

        // 1) Transient write lock (200ms < 5s busy_timeout): SQLite retries and saves stoppedAt.
        let lock_conn = Connection::open(dir.path().join("ppm-rs.db")).unwrap();
        lock_conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            lock_conn.execute_batch("COMMIT;").unwrap();
        });
        restart_news::record_server_stop(&store, 1_000, 1_500, "SIGTERM");
        releaser.join().unwrap();
        let runs = restart_news::parse_runs(store.read().as_deref());
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].stopped_at, Some(1_500));
        assert_eq!(runs[0].stop_trigger.as_deref(), Some("SIGTERM"));

        // 2) Sustained write lock (> 5s busy_timeout): logs WARN, never panics, leaves second run unclean.
        let second = restart_news::record_server_start(&store, 2_000, 43, VERSION, None, None, |_| None);
        assert_eq!(second.run.started_at, 2_000);
        let held = Connection::open(dir.path().join("ppm-rs.db")).unwrap();
        held.execute_batch("BEGIN IMMEDIATE;").unwrap();
        restart_news::record_server_stop(&store, 2_000, 2_500, "SIGTERM");
        held.execute_batch("COMMIT;").unwrap();
        drop(held);

        let runs = restart_news::parse_runs(store.read().as_deref());
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[1].stopped_at, None);
        let third = restart_news::describe_start(3_000, VERSION, None, None, runs.last(), None);
        assert_eq!(third["cleanStop"], json!(false));
        assert_eq!(third["kind"], json!("crash"));
    }
}
