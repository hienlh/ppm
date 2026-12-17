//! The manager's answer to a reply the user gave on a card, put under the card and handed to the Telegram bridge (TS
//! `card-reply-followup.ts`). A reply is a question as often as an instruction, and its answer used to stay inside the manager
//! chat, which a user on their phone never opens. The turn the reply opened is followed (`card_followup_tracker`) and, when it
//! ends, its final text is kept on the card and handed to the sink — the bridge answers in the chat the reply came from,
//! under the card's message.
//!
//! A turn that opened a card answered with it: the card is kept as the answer (`newCards`) and the turn's text is dropped,
//! since it says what the card says. The text kept on the card is cut to `CARD_FOLLOWUP_MAX_CHARS`; what goes to Telegram is
//! further redacted and subject to the project's detail level there, exactly as the card was.
//!
//! Every reply is a round under the card (`followUps`, ppm/211): kept the moment it is sent (`state: "waiting"`), its answer
//! put into the same round when it comes, so the card shows each of the user's replies above the answer to it.
use super::{
    card_followup_tracker::*,
    card_store,
    telegram::ports::{self, Lifecycle, Outcome},
};
use crate::Server;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, OnceLock};

/// A finished follow-up, with the card as it is now and what was kept on it. The user's words travel only as `stored.reply`
/// (scrubbed and cut), never as typed: `result.reply` is always none.
#[derive(Clone, Debug)]
pub struct CardFollowupDelivery {
    pub result: FollowupResult,
    pub card: Value,
    pub stored: Value,
}

/// Where follow-ups go beyond the card in PPM: the Telegram bridge while it runs.
pub trait CardFollowupSink: Send + Sync {
    fn send(&self, delivery: CardFollowupDelivery);
    fn send_durable(&self, _server: &Server, _event: &str, _delivery: CardFollowupDelivery) -> bool { false }
}

pub trait CardDeps: Send + Sync {
    fn get(&self, card_id: &str) -> Option<Value>;
    /// Keeps the follow-up on a card that no longer waits; false when it still waits (or is gone).
    fn set_follow_up(&self, card_id: &str, follow_up: &Value) -> bool;
    /// Takes a reply's round off the card (its words never reached the manager chat); false when there was none.
    fn drop_round(&self, card_id: &str, round_id: &str) -> bool;
    fn now(&self) -> i64;
    fn sink(&self) -> Option<Arc<dyn CardFollowupSink>>;
    /// A vault value the manager repeats is replaced before the card keeps it or it is handed on.
    fn scrub(&self, text: &str) -> String {
        text.to_owned()
    }
}

/// The user's reply as the card keeps it: scrubbed, then cut with "…" (TS `keptReply`). None for images alone.
pub fn kept_reply(deps: &dyn CardDeps, replied: Option<&str>) -> Option<String> {
    let (text, truncated) = cut_followup_text(&deps.scrub(replied.unwrap_or_default()), CARD_FOLLOWUP_REPLY_MAX_CHARS, false);
    let text = if truncated && !text.is_empty() { format!("{text}…") } else { text };
    (!text.is_empty()).then_some(text)
}

/// The reply is being sent: the card shows it at once, waiting for its answer, so the user sees what they wrote before the
/// manager has said anything. Scrubbed and cut as the answered round keeps it. A card that still waits (a reply that does
/// not answer it) keeps no round, as it keeps no answer; a reply of images or files only has no words to show.
pub fn record_waiting_reply(deps: &dyn CardDeps, input: &Waiting) {
    let Some(reply) = kept_reply(deps, input.reply.as_deref()) else { return };
    deps.set_follow_up(
        &input.card_id,
        &json!({"id": input.client_message_id, "state": "waiting", "text": "", "truncated": false, "at": input.replied_at, "reply": reply, "repliedAt": input.replied_at}),
    );
}

/// The reply stopped being followed with no answer delivered. Words that never reached the manager chat (the send failed)
/// are taken off the card again; any other reply stays, saying no answer came back to the card.
pub fn record_dropped_reply(deps: &dyn CardDeps, input: &Dropped) {
    if input.why == DropReason::Abandoned {
        deps.drop_round(&input.card_id, &input.client_message_id);
        return;
    }
    let Some(card) = deps.get(&input.card_id) else { return };
    let Some(round) = card["followUps"].as_array().and_then(|rs| rs.iter().find(|r| r["id"] == input.client_message_id.as_str())) else { return };
    if round["state"] != "waiting" {
        return;
    }
    let mut round = round.clone();
    round["state"] = json!("unanswered");
    deps.set_follow_up(&input.card_id, &round);
}

/// Keeps the answer on the card, then hands it on; a sink that panics never reaches the chat.
pub fn deliver_card_followup(deps: &dyn CardDeps, input: FollowupResult) {
    // The user's words go on only as the copy kept on the card, which is scrubbed: the words as typed stay here.
    let replied = input.reply.clone();
    let result = FollowupResult { reply: None, ..input };
    let Some(card) = deps.get(&result.card_id) else { return };
    let id = result.card_id.clone();
    // The user's own reply, shown above the answer (on the card, and quoted on Telegram). PPM writes it into `ppm.db` and
    // hands it on, so it is scrubbed like the answer, and whole before the cut.
    let mut round = json!({"repliedAt": result.replied_at});
    if let Some(client) = &result.client_message_id {
        round["id"] = json!(client);
    }
    if let Some(reply) = kept_reply(deps, replied.as_deref()) {
        round["reply"] = json!(reply);
    }
    if result.stopped {
        // No answer to keep under the card: partial text is not an answer. The reply stays, saying the turn stopped. A reply
        // typed in PPM has the manager chat a click away; one typed on Telegram is told, since the user waits there.
        log_info!("assistant", "card {id}: the manager's turn was stopped before it answered the user's {} reply", result.origin.channel());
        if round.get("reply").is_some() {
            let mut stopped = round.clone();
            for (k, v) in [("state", json!("stopped")), ("text", json!("")), ("truncated", json!(false)), ("at", json!(deps.now()))] {
                stopped[k] = v;
            }
            deps.set_follow_up(&id, &stopped);
        }
        if result.origin.channel() != "telegram" || card["status"] == "open" {
            return;
        }
        let stored = json!({"text": "", "truncated": false, "at": deps.now()});
        hand_on(deps, CardFollowupDelivery { result, card, stored });
        return;
    }
    // The manager's answer is the AI's own text: scrubbed before the card keeps it and before the cut, so the cut cannot
    // halve a value. The new cards' titles are the AI's text too.
    let text = deps.scrub(&result.text);
    let new_cards: Vec<NewCard> = result.new_cards.iter().map(|c| NewCard { id: c.id.clone(), title: deps.scrub(&c.title) }).collect();
    // A new card is the answer: the turn's text only says again what the card says, so only the card is named under this
    // one (and the bridge sends the card itself under the user's message).
    let answered_with_card = !new_cards.is_empty();
    let (kept, truncated) = if answered_with_card { (String::new(), false) } else { cut_followup_text(&text, CARD_FOLLOWUP_MAX_CHARS, result.overflow) };
    // Put into the reply's own round (kept while it waited), so the answer sits under its reply.
    let mut stored = round;
    for (k, v) in [("text", json!(kept)), ("truncated", json!(truncated)), ("at", json!(deps.now()))] {
        stored[k] = v;
    }
    if answered_with_card {
        stored["newCards"] = Value::Array(new_cards.iter().map(|c| json!({"id": c.id, "title": c.title})).collect());
    }
    if !deps.set_follow_up(&id, &stored) {
        // The card waits again ("your answer did not reach the manager chat; send it again"): an answer on the phone would
        // contradict it, and the user would send the same words twice.
        log_info!("assistant", "card {id}: the manager's answer is not sent (the card waits again)");
        return;
    }
    if answered_with_card {
        let ids: Vec<&str> = new_cards.iter().map(|c| c.id.as_str()).collect();
        log_info!("assistant", "card {id}: the manager answered the user's {} reply with {} new card(s) ({}); its text is not passed on", result.origin.channel(), new_cards.len(), ids.join(", "));
    } else {
        log_info!("assistant", "card {id}: the manager answered the user's {} reply ({} chars{})", result.origin.channel(), text.chars().count(), if truncated { ", cut" } else { "" });
    }
    let card = deps.get(&id).unwrap_or(card);
    hand_on(deps, CardFollowupDelivery { result: FollowupResult { text, new_cards, ..result }, card, stored });
}

fn hand_on(deps: &dyn CardDeps, delivery: CardFollowupDelivery) {
    let Some(sink) = deps.sink() else { return };
    let id = delivery.card["id"].as_str().unwrap_or_default().to_owned();
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sink.send(delivery))).is_err() {
        log_warn!("assistant", "card {id}: the manager's answer could not be handed on");
    }
}

pub(super) static SINK: Mutex<Option<Arc<dyn CardFollowupSink>>> = Mutex::new(None);

/// The bridge started: follow-ups also go to Telegram.
pub fn attach_sink(sink: Arc<dyn CardFollowupSink>) {
    *SINK.lock().unwrap() = Some(sink);
}

/// The bridge stopped. With `Some`, only that sink is dropped, so a newer bridge's stays.
pub fn detach_sink(sink: Option<&Arc<dyn CardFollowupSink>>) {
    let mut slot = SINK.lock().unwrap();
    if sink.is_none_or(|s| slot.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, s))) {
        *slot = None;
    }
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// The card store on this server's database; a follow-up tells every PPM screen but not the card listeners.
struct LiveCards(Server);

impl CardDeps for LiveCards {
    fn get(&self, id: &str) -> Option<Value> {
        let db = crate::storage::open_known(&self.0.home, Some(self.0.db_id)).ok()?;
        card_store::read(&db, id).ok().flatten()
    }

    fn set_follow_up(&self, id: &str, follow_up: &Value) -> bool {
        self.edit(id, |db| card_store::set_follow_up(db, id, follow_up, now_ms()))
    }

    fn drop_round(&self, id: &str, round_id: &str) -> bool {
        self.edit(id, |db| card_store::drop_follow_up_round(db, id, round_id, now_ms()))
    }

    fn now(&self) -> i64 {
        now_ms()
    }

    fn sink(&self) -> Option<Arc<dyn CardFollowupSink>> {
        SINK.lock().unwrap().clone()
    }

    fn scrub(&self, text: &str) -> String {
        self.0.vault.scrubber.scrub(text, None)
    }
}

impl LiveCards {
    /// Changes what is under a card, then shows every PPM tab the card as it is now (whether it waits did not change). A
    /// round that cannot be written never stops the reply being sent or followed: it is logged and dropped.
    fn edit(&self, id: &str, write: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<bool>) -> bool {
        let Ok(db) = crate::storage::open_known(&self.0.home, Some(self.0.db_id)) else { return false };
        match write(&db) {
            Ok(true) => {}
            Ok(false) => return false,
            Err(e) => {
                log_warn!("assistant", "card {id}: the reply's round was not kept: {e}");
                return false;
            }
        }
        if let (Some(card), Ok(handle)) = (card_store::read(&db, id).ok().flatten(), tokio::runtime::Handle::try_current()) {
            let s = self.0.clone();
            handle.spawn(async move { card_store::announce_screens(&s, &card, false).await });
        }
        true
    }
}

/// What the tracker asks of this server: chat state from the chat engine, the clock, timers on the runtime.
struct LiveTracker(Server);

impl Deps for LiveTracker {
    fn canonical(&self, session_id: &str) -> String {
        crate::basic::sessions::live_id_for_server(&self.0, session_id)
    }

    fn is_idle(&self, session_id: &str) -> bool {
        !ports::get().and_then(|p| p.control.live_state(session_id)).is_some_and(|l| l.running)
    }

    fn turn_id(&self, session_id: &str) -> Option<String> {
        ports::get()?.control.live_state(session_id)?.turn_id
    }

    fn now(&self) -> i64 {
        now_ms()
    }

    fn set_timer(&self, f: Box<dyn FnOnce() + Send>, ms: i64) -> Cancel {
        let Ok(handle) = tokio::runtime::Handle::try_current() else { return Box::new(|| {}) };
        let task = handle.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(ms.max(0) as u64)).await;
            f();
        });
        Box::new(move || task.abort())
    }

    fn deliver(&self, result: FollowupResult) {
        let captured = super::card_reply_service::capture(&self.0, &result);
        // The reply took its card out of "Waiting on you", so whatever the manager did, an answer card comes back for it:
        // the manager's own is linked to the reply, and when it made none PPM files one (`card_owed_answer`). The ledger
        // has taken the result by now, so the card PPM files is the one the Telegram notice for it points to.
        let owed = super::card_owed_answer::turn_ended(&self.0, &result);
        if !captured {
            let mut result = result;
            // A stopped turn keeps its own line to a Telegram reply; any other answer is the filed card.
            if !result.stopped {
                result.new_cards.extend(owed);
            }
            deliver_card_followup(&LiveCards(self.0.clone()), result);
        }
    }

    fn on_waiting(&self, reply: Waiting) {
        record_waiting_reply(&LiveCards(self.0.clone()), &reply);
    }

    fn on_dropped(&self, reply: Dropped) {
        record_dropped_reply(&LiveCards(self.0.clone()), &reply);
        // A turn that wrote nothing, or a reply nobody answered in 12 hours, is still owed an answer card.
        if matches!(reply.why, DropReason::NoAnswer | DropReason::Expired) {
            super::card_owed_answer::gave_up(&self.0, &reply.card_id, &reply.client_message_id, reply.why == DropReason::Expired);
        }
    }

    fn wants_drops(&self) -> bool {
        true
    }
}

static TRACKER: OnceLock<FollowupTracker> = OnceLock::new();
static LISTENERS: Mutex<Vec<tokio::task::JoinHandle<()>>> = Mutex::new(Vec::new());

/// The process-wide tracker the card routes register a reply with; `None` until `start` ran.
pub fn tracker() -> Option<FollowupTracker> {
    TRACKER.get().cloned()
}

/// How a turn ended, for the follow-up. A Stop is not always reported as `stopped`: on the first turn of a fresh Claude
/// subprocess the provider ends an aborted turn with a normal `done`, so `turn_ended` says `done` with `cancelled_by` set.
/// Whoever asked, a turn cut short has no answer.
pub fn followup_outcome(outcome: &Outcome, cancelled_by: &Option<String>) -> Outcome {
    if cancelled_by.as_deref().is_some_and(|c| !c.is_empty()) {
        Outcome::Stopped
    } else {
        outcome.clone()
    }
}

/// Starts listening to the chat lifecycle and to new cards; the main process calls it once at startup, whether or not
/// Telegram is on (a reply typed in PPM is followed too). Calling it again replaces the listeners.
pub fn start(s: Server) {
    // Whatever was still waiting when PPM last stopped is followed by nobody now.
    match crate::storage::open_known(&s.home, Some(s.db_id)).and_then(|db| card_store::settle_orphan_waiting_rounds(&db, now_ms()).map_err(Into::into)) {
        Ok(0) => {}
        Ok(n) => log_info!("assistant", "{n} card(s) had a reply still waiting from before the restart; marked as not answered here"),
        Err(e) => log_warn!("assistant", "waiting card replies were not settled: {e}"),
    }
    let tracker = TRACKER.get_or_init(|| FollowupTracker::new(Arc::new(LiveTracker(s.clone())), Config::default())).clone();
    stop();
    let mut listeners = LISTENERS.lock().unwrap();
    let durable_server=s.clone();
    listeners.push(tokio::spawn(async move {
        let mut interval=tokio::time::interval(std::time::Duration::from_secs(15));
        loop { interval.tick().await;
            super::card_reply_reminders::tick(&durable_server).await;
            super::card_reply_outbox::tick(&durable_server).await;
        }
    }));
    if let Some(p) = ports::get() {
        let (tracker, mut rx) = (tracker.clone(), p.lifecycle.subscribe());
        let migration_server=s.clone();
        listeners.push(tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(Lifecycle::Stream { session_id, event }) => tracker.on_stream(&session_id, &event),
                    Ok(Lifecycle::TurnEnded { session_id, outcome, final_text, error, cancelled_by, turn_still_running, stop, .. }) => {
                        // The manager signals first, as the reference starts them before the follow-ups: the reply this
                        // turn answers is still known to `answering`.
                        super::manager_signals::turn_ended(&session_id, &super::manager_signals::TurnEnd {
                            outcome: &outcome, final_text: final_text.as_deref(), error: error.as_deref(), cancelled_by: cancelled_by.as_deref(), stop: stop.as_ref(),
                        });
                        tracker.on_turn_ended(&session_id, TurnEnd { outcome: Some(followup_outcome(&outcome, &cancelled_by)), turn_still_running, error });
                    }
                    Ok(Lifecycle::Migrated { old_session_id, new_session_id }) => {
                        tracker.on_migrated(&old_session_id, &new_session_id);
                        if let Ok(db)=crate::storage::open_known(&migration_server.home,Some(migration_server.db_id)) {
                            let _=db.execute("UPDATE assistant_card_replies SET session_id=?2 WHERE session_id=?1",rusqlite::params![old_session_id,new_session_id]);
                        }
                    },
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        }));
    }
    let mut cards = card_store::changes().subscribe();
    listeners.push(tokio::spawn(async move {
        loop {
            match cards.recv().await {
                Ok(change) if change.change == "created" => tracker.on_card_created(&CardCandidate::from_card(&change.card)),
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            }
        }
    }));
}

/// `start`, unless it already runs: the Telegram bridge calls this when it starts, so a build whose main process never calls
/// `start` still follows replies while the bridge is on.
pub fn ensure_started(s: Server) {
    if LISTENERS.lock().unwrap().iter().all(|h| h.is_finished()) {
        start(s);
    }
}

/// Stops listening and forgets every reply still followed.
pub fn stop() {
    for handle in LISTENERS.lock().unwrap().drain(..) {
        handle.abort();
    }
    if let Some(t) = TRACKER.get() {
        t.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn followup_resolves_a_migrated_chat_before_any_live_handle_exists() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        {
            let db = crate::storage::open_db_file(&server.home, &server.db_file, Some(server.db_id)).unwrap();
            db.execute_batch("INSERT INTO chat_sessions(id,project,title,created) VALUES('old-chat',NULL,'Chat','2026-01-01');
                INSERT INTO codex_sessions(id,thread_id) VALUES('old-chat','new-thread');").unwrap();
        }
        let tracker = LiveTracker(server);
        for id in ["old-chat", "new-thread"] { assert_eq!(tracker.canonical(id), "new-thread"); }
    }

    #[tokio::test]
    async fn card_replies_target_the_current_manager_from_either_stored_alias() {
        use crate::assistant::card_forward::ForwardEnv;
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        {
            let db = crate::storage::open_db_file(&server.home, &server.db_file, Some(server.db_id)).unwrap();
            db.execute_batch("INSERT INTO projects(path,name,sort_order) VALUES('/p/reply','reply',0);
                INSERT INTO chat_sessions(id,project,title,created) VALUES('old-chat','reply','Manager','2026-01-01');
                INSERT INTO codex_sessions(id,thread_id) VALUES('old-chat','new-thread');
                INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at)
                    VALUES('/p/reply','/p/reply','old-chat','codex','user',1);").unwrap();
        }
        let live = crate::assistant::card_live::Live::open(server).await;
        for id in ["old-chat", "new-thread"] {
            let target = live.manager_target(&json!({"sessionId":id,"projectKey":"/p/reply","projectName":"reply"})).await.unwrap();
            assert_eq!(target.session_id, "new-thread");
            assert_eq!(target.provider_id, "codex");
        }
    }

    struct Sink(Mutex<Vec<CardFollowupDelivery>>, bool);
    impl CardFollowupSink for Sink {
        fn send(&self, d: CardFollowupDelivery) {
            if self.1 {
                panic!("a sink that throws");
            }
            self.0.lock().unwrap().push(d);
        }
    }

    struct Fake {
        cards: Mutex<HashMap<String, Value>>,
        sink: Option<Arc<Sink>>,
    }

    impl Fake {
        fn with(status: &str, sink: Option<Arc<Sink>>) -> Fake {
            let card = json!({"id": "c1", "status": status, "kind": "needs_decision", "title": "T"});
            Fake { cards: Mutex::new(HashMap::from([("c1".to_owned(), card)])), sink }
        }
    }

    impl CardDeps for Fake {
        fn get(&self, id: &str) -> Option<Value> {
            self.cards.lock().unwrap().get(id).cloned()
        }
        /// The rounds as the store keeps them: replaced in place by id, else added; the latest answered one is `followUp`.
        fn set_follow_up(&self, id: &str, f: &Value) -> bool {
            let mut cards = self.cards.lock().unwrap();
            let Some(card) = cards.get_mut(id) else { return false };
            if card["status"] == "open" {
                return false;
            }
            let mut rounds = card["followUps"].as_array().cloned().unwrap_or_default();
            match f["id"].as_str().and_then(|rid| rounds.iter().position(|r| r["id"] == rid)) {
                Some(i) => rounds[i] = f.clone(),
                None => rounds.push(f.clone()),
            }
            card["followUps"] = Value::Array(rounds);
            if f["state"].is_null() {
                card["followUp"] = f.clone();
            }
            true
        }
        fn drop_round(&self, id: &str, round_id: &str) -> bool {
            let mut cards = self.cards.lock().unwrap();
            let Some(rounds) = cards.get_mut(id).and_then(|c| c["followUps"].as_array_mut()) else { return false };
            let before = rounds.len();
            rounds.retain(|r| r["id"] != round_id);
            rounds.len() != before
        }
        fn now(&self) -> i64 {
            5_000
        }
        fn sink(&self) -> Option<Arc<dyn CardFollowupSink>> {
            self.sink.clone().map(|s| s as Arc<dyn CardFollowupSink>)
        }
        fn scrub(&self, text: &str) -> String {
            text.replace("VAULT-VALUE", "[hidden]")
        }
    }

    fn result(text: &str) -> FollowupResult {
        FollowupResult {
            card_id: "c1".into(),
            client_message_id: Some("m1".into()),
            origin: Origin::Telegram { chat_id: "42".into(), reply_to: Some(7), message_id: Some(9) },
            session_id: "S".into(),
            text: text.into(),
            stopped: false,
            error: None,
            overflow: false,
            new_cards: Vec::new(),
            replied_at: 1,
            reply: Some("the user's words".into()),
        }
    }

    fn sink() -> Arc<Sink> {
        Arc::new(Sink(Mutex::new(Vec::new()), false))
    }

    #[test]
    fn an_answer_is_kept_on_the_card_and_handed_to_the_sink_without_the_users_words() {
        let sink = sink();
        let fake = Fake::with("answered", Some(sink.clone()));
        deliver_card_followup(&fake, result("Yes, go ahead."));
        let card = fake.get("c1").unwrap();
        assert_eq!(
            card["followUp"],
            json!({"id": "m1", "text": "Yes, go ahead.", "truncated": false, "at": 5000, "reply": "the user's words", "repliedAt": 1})
        );
        assert_eq!(card["followUps"], json!([card["followUp"]]), "the one round, its reply above its answer");
        let sent = sink.0.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].result.text, "Yes, go ahead.");
        assert_eq!(sent[0].result.reply, None, "the words go no further than the card");
        assert_eq!(sent[0].card["followUp"]["text"], "Yes, go ahead.", "the card as it is now");
        assert_eq!(sent[0].card["followUp"]["reply"], "the user's words");
    }

    #[test]
    fn a_vault_value_is_replaced_before_the_card_keeps_it_and_before_the_cut() {
        let sink = sink();
        let fake = Fake::with("answered", Some(sink.clone()));
        let mut r = result("token VAULT-VALUE");
        r.reply = Some(format!("{} VAULT-VALUE tail", "a ".repeat(76)));
        deliver_card_followup(&fake, r);
        assert_eq!(fake.get("c1").unwrap()["followUp"]["text"], "token [hidden]");
        let stored_reply = fake.get("c1").unwrap()["followUp"]["reply"].as_str().unwrap().to_owned();
        assert!(!stored_reply.contains("VAULT"), "secret leaked into reply preview: {stored_reply}");
        assert!(stored_reply.ends_with("tail"), "a short reply is kept whole: {stored_reply}");
        assert_eq!(sink.0.lock().unwrap()[0].result.text, "token [hidden]");
        assert_eq!(sink.0.lock().unwrap()[0].result.reply, None);
    }

    #[test]
    fn the_reply_is_kept_whole_up_to_its_cap_and_a_reply_of_no_words_keeps_none() {
        let fake = Fake::with("answered", None);
        let long = "word ".repeat(400);
        let kept = kept_reply(&fake, Some(&long)).unwrap();
        assert!(kept.ends_with('…'));
        assert!(kept.chars().count() <= CARD_FOLLOWUP_REPLY_MAX_CHARS + 1);
        assert_eq!(kept_reply(&fake, Some("## keep **markdown** as written")).as_deref(), Some("## keep **markdown** as written"));
        assert_eq!(kept_reply(&fake, Some("   \n ")), None);
        assert_eq!(kept_reply(&fake, None), None, "images alone");

        let mut r = result("Done.");
        r.reply = Some("   \n".into());
        deliver_card_followup(&fake, r);
        assert!(fake.get("c1").unwrap()["followUp"].get("reply").is_none());
    }

    fn waiting(id: &str, words: Option<&str>, at: i64) -> Waiting {
        Waiting { card_id: "c1".into(), client_message_id: id.into(), reply: words.map(str::to_owned), replied_at: at }
    }

    #[test]
    fn a_reply_shows_at_once_and_its_answer_fills_the_same_round_in_reply_order() {
        let fake = Fake::with("answered", None);
        record_waiting_reply(&fake, &waiting("m1", Some("first VAULT-VALUE"), 1));
        record_waiting_reply(&fake, &waiting("m2", Some("second"), 2));
        let rounds = fake.get("c1").unwrap()["followUps"].clone();
        assert_eq!(rounds[0], json!({"id": "m1", "state": "waiting", "text": "", "truncated": false, "at": 1, "reply": "first [hidden]", "repliedAt": 1}));
        assert_eq!(rounds[1]["state"], "waiting");
        assert!(fake.get("c1").unwrap().get("followUp").is_none(), "a waiting round is no answer");

        // The second reply's answer comes first: each answer lands in its own round, which keep the order of the replies.
        deliver_card_followup(&fake, FollowupResult { client_message_id: Some("m2".into()), reply: Some("second".into()), replied_at: 2, ..result("Two.") });
        deliver_card_followup(&fake, FollowupResult { client_message_id: Some("m1".into()), reply: Some("first VAULT-VALUE".into()), ..result("One.") });
        let card = fake.get("c1").unwrap();
        let rounds = card["followUps"].as_array().unwrap();
        assert_eq!(rounds.len(), 2);
        assert_eq!((rounds[0]["id"].as_str(), rounds[0]["text"].as_str()), (Some("m1"), Some("One.")));
        assert_eq!((rounds[1]["id"].as_str(), rounds[1]["text"].as_str()), (Some("m2"), Some("Two.")));
        assert!(rounds.iter().all(|r| r.get("state").is_none()), "both answered");
        assert_eq!(card["followUp"]["text"], "One.", "the latest answer to come");

        // A reply of no words keeps no waiting round; a card that still waits keeps none either.
        record_waiting_reply(&fake, &waiting("m3", None, 3));
        assert_eq!(fake.get("c1").unwrap()["followUps"].as_array().unwrap().len(), 2);
        let open = Fake::with("open", None);
        record_waiting_reply(&open, &waiting("m1", Some("words"), 1));
        assert!(open.get("c1").unwrap().get("followUps").is_none());
    }

    #[test]
    fn a_reply_that_never_arrived_is_taken_off_and_one_with_no_answer_says_so() {
        let fake = Fake::with("answered", None);
        record_waiting_reply(&fake, &waiting("m1", Some("lost on the way"), 1));
        record_waiting_reply(&fake, &waiting("m2", Some("no answer came"), 2));
        record_dropped_reply(&fake, &Dropped { card_id: "c1".into(), client_message_id: "m1".into(), why: DropReason::Abandoned });
        record_dropped_reply(&fake, &Dropped { card_id: "c1".into(), client_message_id: "m2".into(), why: DropReason::NoAnswer });
        let rounds = fake.get("c1").unwrap()["followUps"].clone();
        assert_eq!(rounds.as_array().unwrap().len(), 1, "words that never reached the manager are not shown as sent");
        assert_eq!((rounds[0]["id"].as_str(), rounds[0]["state"].as_str()), (Some("m2"), Some("unanswered")));

        // An answered round is never turned back into "no answer" by a late drop.
        deliver_card_followup(&fake, FollowupResult { client_message_id: Some("m2".into()), ..result("Late answer.") });
        record_dropped_reply(&fake, &Dropped { card_id: "c1".into(), client_message_id: "m2".into(), why: DropReason::Expired });
        assert!(fake.get("c1").unwrap()["followUps"][0].get("state").is_none());
    }

    #[test]
    fn an_answer_over_the_cap_is_cut_and_marked() {
        let fake = Fake::with("answered", None);
        deliver_card_followup(&fake, result(&"word ".repeat(400)));
        let stored = &fake.get("c1").unwrap()["followUp"];
        assert_eq!(stored["truncated"], true);
        assert!(stored["text"].as_str().unwrap().chars().count() <= CARD_FOLLOWUP_MAX_CHARS);
    }

    #[test]
    fn a_new_card_is_the_answer_and_the_text_is_not_kept() {
        let sink = sink();
        let fake = Fake::with("answered", Some(sink.clone()));
        let mut r = result("Card sent: see it.");
        r.new_cards = vec![NewCard { id: "n1".into(), title: "Decide VAULT-VALUE".into() }];
        deliver_card_followup(&fake, r);
        assert_eq!(
            fake.get("c1").unwrap()["followUp"],
            json!({"id": "m1", "repliedAt": 1, "text": "", "truncated": false, "at": 5000, "newCards": [{"id": "n1", "title": "Decide [hidden]"}], "reply": "the user's words"})
        );
        let sent = sink.0.lock().unwrap();
        assert_eq!(sent[0].result.new_cards[0].title, "Decide [hidden]");
        assert_eq!(sent[0].result.text, "Card sent: see it.", "the sink still sees the turn's text; it decides what to say");
    }

    #[test]
    fn a_card_that_waits_again_sends_nothing() {
        let sink = sink();
        let fake = Fake::with("open", Some(sink.clone()));
        deliver_card_followup(&fake, result("Answer."));
        assert!(sink.0.lock().unwrap().is_empty());
        assert!(fake.get("c1").unwrap().get("followUp").is_none());
    }

    #[test]
    fn a_stopped_turn_is_told_only_to_a_telegram_reply_and_keeps_the_reply_as_stopped() {
        let stopped = |origin: Origin| FollowupResult { stopped: true, text: String::new(), origin, ..result("") };
        let sink_t = sink();
        let fake = Fake::with("answered", Some(sink_t.clone()));
        deliver_card_followup(&fake, stopped(Origin::Telegram { chat_id: "42".into(), reply_to: None, message_id: None }));
        assert_eq!(sink_t.0.lock().unwrap().len(), 1);
        assert_eq!(sink_t.0.lock().unwrap()[0].stored, json!({"text": "", "truncated": false, "at": 5000}));
        let card = fake.get("c1").unwrap();
        assert!(card.get("followUp").is_none(), "partial text is not an answer");
        assert_eq!(card["followUps"][0]["state"], "stopped", "the reply stays, saying the turn stopped");
        assert_eq!(card["followUps"][0]["reply"], "the user's words");

        let sink_p = sink();
        deliver_card_followup(&Fake::with("answered", Some(sink_p.clone())), stopped(Origin::Ppm));
        assert!(sink_p.0.lock().unwrap().is_empty(), "a PPM reply has the chat at hand");

        let sink_o = sink();
        deliver_card_followup(&Fake::with("open", Some(sink_o.clone())), stopped(Origin::Telegram { chat_id: "42".into(), reply_to: None, message_id: None }));
        assert!(sink_o.0.lock().unwrap().is_empty(), "a card that waits again says nothing");
    }

    #[test]
    fn a_gone_card_or_a_missing_or_throwing_sink_never_reaches_the_chat() {
        let fake = Fake::with("answered", None);
        deliver_card_followup(&fake, FollowupResult { card_id: "nope".into(), ..result("x") });
        deliver_card_followup(&fake, result("kept with no sink"));
        assert_eq!(fake.get("c1").unwrap()["followUp"]["text"], "kept with no sink");
        let thrower = Arc::new(Sink(Mutex::new(Vec::new()), true));
        deliver_card_followup(&Fake::with("answered", Some(thrower)), result("x"));
    }

    #[test]
    fn the_stored_follow_up_comes_back_on_the_card_and_an_open_card_takes_none() {
        let db = card_store::memory_db();
        for (id, status, answer) in [("open1", "open", None), ("done1", "dismissed", None), ("ans1", "answered", Some(r#"{"by":"ppm","channel":"ppm","at":1}"#))] {
            db.execute(
                "INSERT INTO assistant_cards(id,kind,title,body,status,answer_json,outbound,wake,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?)",
                rusqlite::params![id, "done", "T", "B", status, answer, "sent", "none", 1, 1],
            )
            .unwrap();
        }
        let follow = json!({"text": "Yes.", "truncated": false, "at": 9});
        assert!(!card_store::set_follow_up(&db, "open1", &follow, 10).unwrap());
        assert!(!card_store::set_follow_up(&db, "missing", &follow, 10).unwrap());
        assert!(card_store::set_follow_up(&db, "done1", &follow, 10).unwrap());
        assert!(card_store::set_follow_up(&db, "ans1", &follow, 10).unwrap());
        let done = card_store::read(&db, "done1").unwrap().unwrap();
        assert_eq!(done["followUp"], follow);
        assert_eq!(done["followUps"], json!([follow]), "the one round");
        assert_eq!(done["answer"], Value::Null, "no answer is made up for a report that had none");
        assert_eq!(done["updatedAt"], 10);
        let answered = card_store::read(&db, "ans1").unwrap().unwrap();
        assert_eq!(answered["followUp"], follow);
        assert_eq!(answered["answer"]["by"], "ppm", "the answer is kept beside it");
    }

    #[test]
    fn a_stop_with_a_canceller_is_a_stop_whatever_the_provider_called_it() {
        assert_eq!(followup_outcome(&Outcome::Done, &Some("ws".into())), Outcome::Stopped);
        assert_eq!(followup_outcome(&Outcome::Done, &None), Outcome::Done);
        assert_eq!(followup_outcome(&Outcome::Failed, &None), Outcome::Failed);
    }
}
