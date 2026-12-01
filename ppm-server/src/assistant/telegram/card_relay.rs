//! The Assistant's cards on Telegram (`assistant-telegram-manager-cards.ts`): every connected chat gets each card the
//! outbound gate lets through (`card_outbound.rs`), formatted at the project's detail level, its buttons behind codes and
//! its message ids recorded as (chat, message) pairs, which is how a reply to it is found. When a card stops waiting,
//! every copy loses its buttons and says how it ended.
//!
//! Not in this build (each is a gap the manager's engine or a later phase fills): an approval or question card (the
//! relay of the live request), a card's pictures and files, the link to its chat, the pinned card desk, the reminder for
//! a decision sent silently, threading a card under the user's reply or the card it replaces, waiting notices, and the
//! Approve / Revert buttons of a rules change. `Live*` are the production pieces on the server's database.
use super::{
    buttons::Codes,
    card_format::{card_end_line, format_manager_card, CardView, Detail, Op},
    card_replies::{Actions, CardPress},
    inbound::Action,
    ports::BoxFut,
    send_queue::{edit_message_task, send_message_task, Message, SendQueue, SendTaskOptions},
};
use crate::{
    api,
    assistant::{
        card_actions::{self, Actor, Fail, Sent},
        card_live::Live,
        card_outbound::{Deps, Listener, Sink},
        card_store,
        digest::{Cancel, Clock},
        quiet_hours::{window_end, Quiet},
    },
    notifications::escape_html,
    Server,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::sync::Arc;

/// Copies of one card the store keeps, oldest dropped first; follow-up messages are kept apart (a handful).
const MAX_REFS: usize = 20;
const MAX_FOLLOWUP_REFS: usize = 5;

/// Where a card's Telegram copies are recorded, and why one never arrived.
pub trait RelayStore: Send + Sync {
    fn add_ref(&self, card_id: &str, chat: &str, message_id: i64);
    /// The card's own copies (not follow-ups), as (chat, message id).
    fn refs(&self, card_id: &str) -> Vec<(String, i64)>;
    /// Telegram refused the card for good: on record, not assumed sent.
    fn failed(&self, card_id: &str, why: &str);
}

pub struct Relay {
    pub queue: SendQueue,
    pub codes: Arc<Codes<Action>>,
    /// The chats a card may go to now.
    pub recipients: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    pub detail_of: Arc<dyn Fn(&Value) -> Detail + Send + Sync>,
    /// Whether the user is at PPM, so a card goes out without a sound.
    pub silent: Arc<dyn Fn() -> bool + Send + Sync>,
    pub store: Arc<dyn RelayStore>,
}

fn group_of(card_id: &str, chat: &str) -> String {
    format!("mcard:{card_id}:{chat}")
}

impl Relay {
    fn view<'a>(card: &'a Value) -> CardView<'a> {
        CardView { card, ok_offered: card["okOffered"] == true, file_link_base: None }
    }

    /// A card's text and buttons for one chat, its codes minted in the card's group there. Approve and Revert have
    /// nothing to run in this build, so they are not shown.
    fn message(&self, chat: &str, card: &Value, detail: Detail) -> (String, Vec<Value>) {
        let formatted = format_manager_card(Self::view(card), detail);
        let id = card["id"].as_str().unwrap_or_default();
        let group = group_of(id, chat);
        let mut choices = vec![];
        let mut others = vec![];
        for b in &formatted.buttons {
            let press = match b.op {
                Op::Ok => CardPress {
                    card_id: id.into(),
                    op: "ok".into(),
                    draft_sha256: card["payload"]["draft"]["sha256"].as_str().map(str::to_owned),
                    option_id: None,
                    pending_id: None,
                },
                Op::Choose => CardPress { card_id: id.into(), op: "choose".into(), draft_sha256: None, option_id: b.option_id.clone(), pending_id: None },
                Op::Approve | Op::Revert => continue,
            };
            let key = json!({"text": b.text, "callback_data": self.codes.mint(chat, &group, Action::Card(press))});
            if b.op == Op::Choose { choices.push(json!([key])) } else { others.push(key) }
        }
        // One choice per row, so a long label is read whole; any other buttons share a row.
        let mut rows = choices;
        if !others.is_empty() {
            rows.push(Value::Array(others));
        }
        (formatted.html, rows)
    }

    fn send_one(&self, chat: &str, card: &Value) {
        let id = card["id"].as_str().unwrap_or_default().to_owned();
        let kind = card["kind"].as_str().unwrap_or_default().to_owned();
        if kind == "approval" || kind == "question" {
            eprintln!("[telegram] card {id}: its request is relayed by the chat engine, not here");
            return;
        }
        let (html, rows) = self.message(chat, card, (self.detail_of)(card));
        let (store, chat_s, silent) = (self.store.clone(), chat.to_owned(), self.silent.clone());
        let (codes, group, store_f, id_f) = (self.codes.clone(), group_of(&id, chat), self.store.clone(), id.clone());
        let mut opts = SendTaskOptions::new(&format!("{kind} card"));
        // An urgent card rings even while the user is at PPM: it is the one kind that asked to be heard.
        opts.silent = Some(Arc::new(move || kind != "urgent" && silent()));
        let id_sent = id.clone();
        opts.on_sent = Some(Arc::new(move |message_id, _silent| store.add_ref(&id_sent, &chat_s, message_id)));
        // Refused (a 400 is never retried), past its deadline or its chat gone: on record, not assumed sent.
        opts.on_dropped = Some(Arc::new(move |why| {
            codes.drop_group(&group);
            store_f.failed(&id_f, why);
        }));
        let message = Message { html, markup: (!rows.is_empty()).then(|| json!({"inline_keyboard": rows})), fallback_html: None, reply_to: None };
        self.queue.enqueue(chat, send_message_task(&self.queue, chat, message, opts));
    }
}

impl Sink for Relay {
    fn ready(&self) -> bool {
        !(self.recipients)().is_empty()
    }

    fn send(&self, cards: &[Value], header: Option<&str>) {
        let chats = (self.recipients)();
        for chat in &chats {
            if let Some(header) = header {
                let mut opts = SendTaskOptions::new("away header");
                let silent = self.silent.clone();
                opts.silent = Some(Arc::new(move || silent()));
                let message = Message { html: format!("<b>{}</b>", escape_html(header)), markup: None, fallback_html: None, reply_to: None };
                self.queue.enqueue(chat, send_message_task(&self.queue, chat, message, opts));
            }
            for card in cards {
                self.send_one(chat, card);
            }
        }
    }

    fn changed(&self, card: &Value) {
        let kind = card["kind"].as_str().unwrap_or_default();
        // The relay's own cards end themselves when their request does.
        if kind == "approval" || kind == "question" {
            return;
        }
        let id = card["id"].as_str().unwrap_or_default();
        let html = format!("{}\n\n{}", format_manager_card(Self::view(card), (self.detail_of)(card)).html, card_end_line(card));
        let reachable = (self.recipients)();
        for (chat, message_id) in self.store.refs(id) {
            self.codes.drop_group(&group_of(id, &chat));
            if !reachable.contains(&chat) {
                continue;
            }
            let mut opts = SendTaskOptions::new("card ended");
            opts.final_ = true;
            self.queue.enqueue(&chat, edit_message_task(&chat, message_id, html.clone(), None, opts, true));
        }
    }
}

// ---- the server's own pieces -------------------------------------------------------------------------------------

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// The wall clock, with timers on tokio.
pub struct SystemClock;
impl Clock for SystemClock {
    fn now(&self) -> i64 {
        now_ms()
    }
    fn set_timer(&self, f: Box<dyn FnOnce() + Send>, ms: i64) -> Cancel {
        let task = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(ms.max(0) as u64)).await;
            f();
        });
        Box::new(move || task.abort())
    }
}

fn open(s: &Server) -> Result<Connection, String> {
    crate::storage::open_known(&s.home, Some(s.db_id)).map_err(|e| e.to_string())
}

fn assistant_settings(db: &Connection) -> rusqlite::Result<Value> {
    let stored: Option<String> = db.query_row("SELECT value FROM settings WHERE key='assistant'", [], |r| r.get(0)).optional()?;
    Ok(stored.and_then(|raw| serde_json::from_str(&raw).ok()).unwrap_or(Value::Null))
}

fn cards_where(db: &Connection, clause: &str) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = db.prepare(&format!("SELECT c.*,p.name AS project_name FROM assistant_cards c LEFT JOIN projects p ON p.path=c.project_key WHERE {clause}"))?;
    let rows = stmt.query_map([], crate::assistant::cards::render)?.collect();
    rows
}

/// The card store behind the relay, on the server's database.
pub struct LiveStore(pub Server);

impl RelayStore for LiveStore {
    fn add_ref(&self, card_id: &str, chat: &str, message_id: i64) {
        self.record(card_id, chat, message_id, false);
    }

    fn refs(&self, card_id: &str) -> Vec<(String, i64)> {
        let stored = open(&self.0).ok().and_then(|db| db.query_row("SELECT telegram_refs_json FROM assistant_cards WHERE id=?", [card_id], |r| r.get::<_, Option<String>>(0)).optional().ok().flatten().flatten());
        let all: Vec<Value> = stored.and_then(|raw| serde_json::from_str(&raw).ok()).unwrap_or_default();
        all.iter().filter(|r| r["followUp"] != true).filter_map(|r| Some((r["chatId"].as_str()?.to_owned(), r["messageId"].as_i64()?))).collect()
    }

    fn failed(&self, card_id: &str, why: &str) {
        // The Rust card table has no `outbound_error` column yet: the reason is in the log.
        eprintln!("[telegram] card {card_id}: Telegram refused it: {why}");
    }
}

impl LiveStore {
    /// Records a message of the card; `follow_up` marks the manager's answer to a reply, which is kept apart from the
    /// card's own copies and is never one to answer under.
    pub fn record(&self, card_id: &str, chat: &str, message_id: i64, follow_up: bool) {
        let result = open(&self.0).and_then(|mut db| {
            let tx = db.transaction().map_err(|e| e.to_string())?;
            let stored: Option<Option<String>> = tx.query_row("SELECT telegram_refs_json FROM assistant_cards WHERE id=?", [card_id], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
            let Some(stored) = stored else { return Ok(()) };
            let mut refs: Vec<Value> = stored.and_then(|raw| serde_json::from_str(&raw).ok()).unwrap_or_default();
            refs.retain(|r| !(r["chatId"] == chat && r["messageId"] == message_id));
            refs.push(if follow_up { json!({"chatId": chat, "messageId": message_id, "followUp": true}) } else { json!({"chatId": chat, "messageId": message_id}) });
            let (follow, copies): (Vec<Value>, Vec<Value>) = refs.into_iter().partition(|r| r["followUp"] == true);
            let keep = |mut v: Vec<Value>, max: usize| {
                let extra = v.len().saturating_sub(max);
                v.drain(..extra);
                v
            };
            let all: Vec<Value> = keep(copies, MAX_REFS).into_iter().chain(keep(follow, MAX_FOLLOWUP_REFS)).collect();
            tx.execute("UPDATE assistant_cards SET telegram_refs_json=? WHERE id=?", params![Value::Array(all).to_string(), card_id]).map_err(|e| e.to_string())?;
            tx.commit().map_err(|e| e.to_string())
        });
        if let Err(e) = result {
            eprintln!("[telegram] card {card_id}: could not record its message: {e}");
        }
    }
}

/// The detail a project's cards show on a phone: a project with no setting gets the title only (the safe side for
/// work whose details must not reach a phone); PPM's own cards with no project are shown in full.
pub fn live_detail(s: &Server, card: &Value) -> Detail {
    let Some(key) = card["projectKey"].as_str().filter(|k| !k.is_empty()) else { return Detail::Full };
    let found = open(s).ok().and_then(|db| {
        db.query_row("SELECT telegram_detail FROM manager_chats WHERE project_key=?", [key], |r| r.get::<_, String>(0))
            .optional()
            .ok()
            .flatten()
            .or_else(|| db.query_row("SELECT telegram_detail FROM manager_project_settings WHERE project_key=?", [key], |r| r.get::<_, String>(0)).optional().ok().flatten())
    });
    match found.as_deref() {
        Some("full") => Detail::Full,
        _ => Detail::Title,
    }
}

/// The outbound gate on the server's database, clock and card changes.
pub struct LiveDeps {
    pub s: Server,
    pub clock: Arc<dyn Clock>,
}

impl Deps for LiveDeps {
    fn clock(&self) -> Arc<dyn Clock> {
        self.clock.clone()
    }

    fn on_change(&self, listener: Listener) -> Cancel {
        let mut rx = card_store::changes().subscribe();
        let task = tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(change) => listener(&change.card, change.change),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => return,
                }
            }
        });
        Box::new(move || task.abort())
    }

    fn quiet_end(&self) -> Result<Option<i64>, String> {
        let db = open(&self.s)?;
        let settings = assistant_settings(&db).map_err(|e| e.to_string())?;
        Ok(window_end(self.clock.now(), &Quiet::from_settings(&settings), settings["timezone"].as_str()))
    }

    fn held(&self) -> Vec<Value> {
        open(&self.s).and_then(|db| cards_where(&db, "c.outbound='held' ORDER BY c.created_at, c.rowid").map_err(|e| e.to_string())).unwrap_or_default()
    }

    fn unsent_waiting(&self) -> Option<Result<Vec<Value>, String>> {
        let clause = "c.outbound IN ('pending','skipped') AND c.status='open' AND c.kind IN ('approval','question') AND COALESCE(json_extract(CASE WHEN json_valid(c.payload_json) THEN c.payload_json END,'$.queued'),0)=0 ORDER BY c.created_at, c.rowid";
        Some(open(&self.s).and_then(|db| cards_where(&db, clause).map_err(|e| e.to_string())))
    }

    fn row(&self, id: &str) -> Option<Value> {
        open(&self.s).ok().and_then(|db| card_store::read(&db, id).ok().flatten())
    }

    fn set_outbound(&self, id: &str, outbound: &'static str, at: i64) {
        let done = open(&self.s).and_then(|db| db.execute("UPDATE assistant_cards SET outbound=?,updated_at=? WHERE id=?", params![outbound, at, id]).map_err(|e| e.to_string()));
        if let Err(e) = done {
            eprintln!("[telegram] card {id}: could not record that it was {outbound}: {e}");
        }
    }
}

/// The card actions the replies call, on the server.
pub struct LiveActions(pub Server);

impl Actions for LiveActions {
    fn find(&self, chat: &str, message_id: i64) -> BoxFut<Option<Value>> {
        let (s, chat) = (self.0.clone(), chat.to_owned());
        Box::pin(async move {
            api::db(s, move |db| {
                // The same message id in another chat is another message.
                let id: Option<String> = db
                    .query_row(
                        "SELECT id FROM assistant_cards WHERE telegram_refs_json IS NOT NULL AND EXISTS (SELECT 1 FROM json_each(assistant_cards.telegram_refs_json) AS r WHERE json_extract(r.value,'$.chatId')=?1 AND json_extract(r.value,'$.messageId')=?2) ORDER BY created_at DESC LIMIT 1",
                        params![chat, message_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                Ok(match id {
                    Some(id) => card_store::read(db, &id)?,
                    None => None,
                })
            })
            .await
            .ok()
            .flatten()
        })
    }

    fn get(&self, id: &str) -> BoxFut<Option<Value>> {
        let (s, id) = (self.0.clone(), id.to_owned());
        Box::pin(async move { api::db(s, move |db| Ok(card_store::read(db, &id)?)).await.ok().flatten() })
    }

    fn ok(&self, id: &str, body: Value, actor: Actor) -> BoxFut<Result<Sent, Fail>> {
        let (s, id) = (self.0.clone(), id.to_owned());
        Box::pin(async move {
            let live = Live::open(s).await;
            let forward = live.forward();
            card_actions::ok_card(&id, &body, actor, &live, &live, &forward).await
        })
    }

    fn choose(&self, id: &str, body: Value, actor: Actor) -> BoxFut<Result<Sent, Fail>> {
        let (s, id) = (self.0.clone(), id.to_owned());
        Box::pin(async move {
            let live = Live::open(s).await;
            let forward = live.forward();
            card_actions::choose_card_option(&id, &body, actor, &live, &live, &forward).await
        })
    }

    fn reply(&self, id: &str, body: Value, actor: Actor) -> BoxFut<Result<Sent, Fail>> {
        let (s, id) = (self.0.clone(), id.to_owned());
        Box::pin(async move {
            let live = Live::open(s).await;
            let forward = live.forward();
            card_actions::reply_to_card(&id, &body, actor, &live, &live, &forward).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::telegram::{
        client::fake::{client, Fake},
        send_queue::Options,
    };
    use std::{sync::Mutex, time::Duration};

    #[derive(Default)]
    struct Store {
        refs: Mutex<Vec<(String, String, i64)>>,
        failed: Mutex<Vec<String>>,
    }
    impl RelayStore for Store {
        fn add_ref(&self, card: &str, chat: &str, message_id: i64) {
            self.refs.lock().unwrap().push((card.into(), chat.into(), message_id));
        }
        fn refs(&self, card: &str) -> Vec<(String, i64)> {
            self.refs.lock().unwrap().iter().filter(|r| r.0 == card).map(|r| (r.1.clone(), r.2)).collect()
        }
        fn failed(&self, card: &str, why: &str) {
            self.failed.lock().unwrap().push(format!("{card}: {why}"));
        }
    }

    struct Rig {
        relay: Relay,
        fake: Arc<Fake>,
        store: Arc<Store>,
        codes: Arc<Codes<Action>>,
        silent: Arc<Mutex<bool>>,
    }

    fn rig(chats: Vec<&'static str>, detail: Detail) -> Rig {
        let fake = Fake::new();
        let c = Arc::new(client(&fake));
        let queue = SendQueue::new(c, Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO });
        let store = Arc::new(Store::default());
        let codes = Arc::new(Codes::system_clock());
        let silent = Arc::new(Mutex::new(false));
        let s = silent.clone();
        let relay = Relay {
            queue,
            codes: codes.clone(),
            recipients: Arc::new(move || chats.iter().map(|c| c.to_string()).collect()),
            detail_of: Arc::new(move |_| detail),
            silent: Arc::new(move || *s.lock().unwrap()),
            store: store.clone(),
        };
        Rig { relay, fake, store, codes, silent }
    }

    fn decision(id: &str) -> Value {
        json!({"id":id,"kind":"needs_decision","projectName":"ppm","title":"Ship it?","body":"ready","payload":{},"status":"open","okOffered":true,"answer":null})
    }

    #[tokio::test]
    async fn a_decision_goes_to_every_chat_with_an_ok_that_works_only_there_and_is_recorded() {
        let r = rig(vec!["5", "6"], Detail::Full);
        assert!(r.relay.ready());
        r.relay.send(&[decision("c1")], Some("While you were away: 1 item"));
        r.relay.queue.when_idle().await;
        let sent = r.fake.sent("sendMessage");
        assert_eq!(sent.len(), 4, "a header and a card in each chat");
        assert_eq!(sent[0]["text"], "<b>While you were away: 1 item</b>");
        let card = sent.iter().find(|m| m["chat_id"] == "5" && m["text"].as_str().unwrap().contains("Ship it?")).unwrap();
        let data = card["reply_markup"]["inline_keyboard"][0][0]["callback_data"].as_str().unwrap();
        assert!(matches!(r.codes.peek(Some(data), "5"), super::super::buttons::Take::Ok { action: Action::Card(p), .. } if p.op == "ok" && p.card_id == "c1"));
        assert!(matches!(r.codes.peek(Some(data), "6"), super::super::buttons::Take::No), "a code works in its own chat only");
        assert_eq!(r.store.refs("c1").len(), 2);
    }

    #[tokio::test]
    async fn choices_get_a_row_each_and_the_title_detail_has_no_buttons() {
        let r = rig(vec!["5"], Detail::Full);
        // A decision with choices shows each on its own row, and no OK.
        let mut card = decision("c2");
        card["payload"] = json!({"options":[{"id":"a","label":"Yes"},{"id":"b","label":"No"}]});
        r.relay.send(&[card.clone()], None);
        r.relay.queue.when_idle().await;
        let rows = r.fake.sent("sendMessage")[0]["reply_markup"]["inline_keyboard"].as_array().unwrap().clone();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][0]["text"], "1. Yes");
        assert_eq!(rows[1][0]["text"], "2. No");

        let t = rig(vec!["5"], Detail::Title);
        t.relay.send(&[decision("c3")], None);
        t.relay.queue.when_idle().await;
        let sent = t.fake.sent("sendMessage");
        assert!(sent[0].get("reply_markup").is_none_or(|m| m.is_null()));
        assert!(!sent[0]["text"].as_str().unwrap().contains("ready"), "the body stays off the phone");
    }

    #[tokio::test]
    async fn urgent_rings_while_the_user_is_at_ppm_and_others_do_not() {
        let r = rig(vec!["5"], Detail::Full);
        *r.silent.lock().unwrap() = true;
        let mut urgent = decision("u1");
        urgent["kind"] = json!("urgent");
        r.relay.send(&[urgent, decision("c4")], None);
        r.relay.queue.when_idle().await;
        let sent = r.fake.sent("sendMessage");
        assert_ne!(sent[0]["disable_notification"], true);
        assert_eq!(sent[1]["disable_notification"], true);
    }

    #[tokio::test]
    async fn an_approval_is_left_to_the_chat_engine_and_a_card_that_ended_is_rewritten_without_buttons() {
        let r = rig(vec!["5"], Detail::Full);
        let mut approval = decision("a1");
        approval["kind"] = json!("approval");
        r.relay.send(&[approval, decision("c5")], None);
        r.relay.queue.when_idle().await;
        assert_eq!(r.fake.sent("sendMessage").len(), 1);

        let mut ended = decision("c5");
        ended["status"] = json!("answered");
        ended["answer"] = json!({"by":"user","note":"Sent to the ppm manager."});
        ended["okOffered"] = json!(false);
        r.relay.changed(&ended);
        r.relay.queue.when_idle().await;
        let edits = r.fake.sent("editMessageText");
        assert_eq!(edits.len(), 1);
        assert!(edits[0]["text"].as_str().unwrap().ends_with("<i>Sent to the ppm manager.</i>"));
        assert!(edits[0].get("reply_markup").is_none_or(|m| m.is_null()));
        // The card's codes are spent.
        assert_eq!(r.codes.len(), 0);
    }

    #[tokio::test]
    async fn no_chat_means_not_ready_and_nothing_is_sent() {
        let r = rig(vec![], Detail::Full);
        assert!(!r.relay.ready());
        r.relay.send(&[decision("c6")], Some("x"));
        r.relay.queue.when_idle().await;
        assert!(r.fake.sent("sendMessage").is_empty());
    }
}
