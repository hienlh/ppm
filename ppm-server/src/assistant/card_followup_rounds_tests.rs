//! A reply on a card shows on the card from the moment it is sent, waiting for the manager's answer, and the answer goes
//! into that same round when it comes. A round whose words never reached the manager chat is taken off again; one that got no
//! answer says so; one still waiting when PPM stopped is settled at the next start (TS `card-reply-waiting-round.test.ts`).
//! Rounds are written to an in-memory database with the real schema.
use super::{
    card_followup::*,
    card_followup_tracker::*,
    card_store::{self, CARD_FOLLOWUP_ROUNDS_MAX},
    telegram::ports::Delivery,
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

type Timer = (Option<Box<dyn FnOnce() + Send>>, i64, Arc<AtomicBool>);

/// The tracker's world: a clock the test moves, timers it fires, and what the card was told.
#[derive(Default)]
struct World {
    clock: Mutex<i64>,
    turn: Mutex<String>,
    timers: Mutex<Vec<Timer>>,
    waiting: Mutex<Vec<Waiting>>,
    dropped: Mutex<Vec<(String, DropReason)>>,
    delivered: Mutex<Vec<String>>,
}

impl Deps for World {
    fn canonical(&self, s: &str) -> String {
        s.to_owned()
    }
    fn is_idle(&self, _: &str) -> bool {
        true
    }
    fn turn_id(&self, _: &str) -> Option<String> {
        Some(self.turn.lock().unwrap().clone())
    }
    fn now(&self) -> i64 {
        *self.clock.lock().unwrap()
    }
    fn set_timer(&self, f: Box<dyn FnOnce() + Send>, ms: i64) -> Cancel {
        let cancelled = Arc::new(AtomicBool::new(false));
        self.timers.lock().unwrap().push((Some(f), ms, cancelled.clone()));
        Box::new(move || cancelled.store(true, Ordering::SeqCst))
    }
    fn deliver(&self, r: FollowupResult) {
        self.delivered.lock().unwrap().push(r.text);
    }
    fn on_waiting(&self, r: Waiting) {
        self.waiting.lock().unwrap().push(r);
    }
    fn wants_dropped(&self) -> bool {
        true
    }
    fn on_dropped(&self, r: Dropped) {
        self.dropped.lock().unwrap().push((r.client_message_id, r.why));
    }
}

impl World {
    fn new(turn: &str) -> Arc<World> {
        let w = World::default();
        *w.turn.lock().unwrap() = turn.to_owned();
        Arc::new(w)
    }

    /// Fires the timers set so far, in the order they were set (never one under the world's own lock).
    fn fire(&self, index: Option<usize>) {
        let fns: Vec<Box<dyn FnOnce() + Send>> = {
            let mut timers = self.timers.lock().unwrap();
            match index {
                Some(i) => timers[i].0.take().into_iter().collect(),
                None => timers.iter_mut().filter_map(|t| t.0.take()).collect(),
            }
        };
        for f in fns {
            f();
        }
    }

    fn dropped(&self) -> Vec<(String, DropReason)> {
        self.dropped.lock().unwrap().clone()
    }
}

fn tracker(world: &Arc<World>, max_age_ms: i64) -> FollowupTracker {
    FollowupTracker::new(world.clone(), Config { max_age_ms, ..Config::default() })
}

fn expect(t: &FollowupTracker, id: &str, reply: Option<&str>) -> FollowupHandle {
    t.expect(Expect { card_id: "c1".into(), client_message_id: id.into(), origin: Origin::Ppm, session_id: "s".into(), reply: reply.map(str::to_owned) })
}

#[test]
fn the_tracker_tells_the_card_about_a_reply_as_it_is_sent_and_again_when_it_is_given_up() {
    let w = World::new("turn-1");
    let t = tracker(&w, 100);
    let sent = expect(&t, "m1", Some("Ship it?"));
    assert_eq!(
        *w.waiting.lock().unwrap(),
        vec![Waiting { card_id: "c1".into(), client_message_id: "m1".into(), reply: Some("Ship it?".into()), replied_at: 0 }]
    );
    sent.abandon();
    sent.abandon();
    assert_eq!(w.dropped(), vec![("m1".into(), DropReason::Abandoned)]);

    // A named turn that wrote nothing: no answer to deliver.
    expect(&t, "m2", None).attach(Some(Delivery::Started));
    t.on_stream("s", &json!({"type": "turn_started", "turnId": "turn-2", "clientMessageId": "m2"}));
    t.on_turn_ended("s", TurnEnd::default());
    assert_eq!(w.dropped().last().cloned(), Some(("m2".into(), DropReason::NoAnswer)));

    // Never named, and older than the tracker keeps anything.
    expect(&t, "m3", None).attach(Some(Delivery::Queued));
    *w.clock.lock().unwrap() = 500;
    expect(&t, "m4", None);
    assert_eq!(w.dropped().last().cloned(), Some(("m3".into(), DropReason::Expired)));
}

#[test]
fn a_reply_another_turn_ran_ahead_of_is_unanswered_and_still_takes_its_own_turn_s_answer_later() {
    let w = World::new("turn-1");
    let t = tracker(&w, FOLLOWUP_MAX_AGE_MS);
    // Pushed into the running turn; Claude never names such a reply.
    expect(&t, "m1", Some("and the logs?")).attach(Some(Delivery::Inserted));
    *w.turn.lock().unwrap() = "turn-2".into(); // a schedule's turn opened before the judgement
    t.on_turn_ended("s", TurnEnd::default());
    w.fire(None);
    assert_eq!(w.dropped(), vec![("m1".into(), DropReason::Unanswered)]);
    assert_eq!(t.size(), 1);
    // Its own turn is named after all: the answer still comes, into the same round.
    t.on_stream("s", &json!({"type": "turn_started", "turnId": "turn-3", "clientMessageId": "m1"}));
    t.on_stream("s", &json!({"type": "text", "content": "Logs are clean."}));
    t.on_turn_ended("s", TurnEnd::default());
    assert_eq!(*w.delivered.lock().unwrap(), vec!["Logs are clean.".to_owned()]);
}

#[test]
fn a_reply_ages_out_on_its_own_timer_without_another_reply_to_prune_it() {
    let w = World::new("turn-1");
    let t = tracker(&w, 1_000);
    expect(&t, "m1", None).attach(Some(Delivery::Queued));
    expect(&t, "m2", None).abandon();
    let timers: Vec<(i64, bool)> = w.timers.lock().unwrap().iter().map(|x| (x.1, x.2.load(Ordering::SeqCst))).collect();
    assert_eq!(timers, vec![(1_000, false), (1_000, true)]);
    *w.clock.lock().unwrap() = 1_000;
    w.fire(Some(0));
    assert_eq!(w.dropped(), vec![("m2".into(), DropReason::Abandoned), ("m1".into(), DropReason::Expired)]);
    assert_eq!(t.size(), 0);
}

/// The card store on an in-memory database; a vault value is replaced as the live scrubber would.
struct DbCards {
    db: Mutex<Connection>,
    now: Mutex<i64>,
}

impl CardDeps for DbCards {
    fn get(&self, id: &str) -> Option<Value> {
        card_store::read(&self.db.lock().unwrap(), id).ok().flatten()
    }
    fn set_follow_up(&self, id: &str, f: &Value) -> bool {
        card_store::set_follow_up(&self.db.lock().unwrap(), id, f, self.now()).unwrap()
    }
    fn drop_round(&self, id: &str, round_id: &str) -> bool {
        card_store::drop_follow_up_round(&self.db.lock().unwrap(), id, round_id, self.now()).unwrap()
    }
    fn now(&self) -> i64 {
        *self.now.lock().unwrap()
    }
    fn sink(&self) -> Option<Arc<dyn CardFollowupSink>> {
        None
    }
    fn scrub(&self, text: &str) -> String {
        text.replace("CANARY-T2-waiting", "[vault:NI]")
    }
}

impl DbCards {
    fn new() -> DbCards {
        DbCards { db: Mutex::new(card_store::memory_db()), now: Mutex::new(1_000) }
    }

    fn card(&self, id: &str, kind: &str, status: &str, answer: Option<Value>) {
        self.db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO assistant_cards(id,kind,session_id,title,body,status,answer_json,outbound,wake,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
                params![id, kind, "mgr", "T", "B", status, answer.map(|a| a.to_string()), "sent", "none", 1, 1],
            )
            .unwrap();
    }

    /// A done report the user replied to in PPM: answered, so it keeps rounds.
    fn answered(&self) -> &'static str {
        self.card("c1", "done", "answered", Some(json!({"by": "user", "channel": "ppm", "at": 1_000, "note": "You replied in PPM"})));
        "c1"
    }

    fn rounds(&self, id: &str) -> Vec<Value> {
        self.get(id).unwrap()["followUps"].as_array().cloned().unwrap_or_default()
    }
}

fn waiting(id: &str, reply: &str, at: i64) -> Waiting {
    Waiting { card_id: "c1".into(), client_message_id: id.into(), reply: Some(reply.into()), replied_at: at }
}

fn answer(id: &str, text: &str, at: i64, reply: Option<&str>) -> FollowupResult {
    FollowupResult {
        card_id: "c1".into(),
        client_message_id: Some(id.into()),
        origin: Origin::Ppm,
        session_id: "mgr".into(),
        text: text.into(),
        stopped: false,
        error: None,
        overflow: false,
        new_cards: Vec::new(),
        replied_at: at,
        reply: reply.map(str::to_owned),
    }
}

fn dropped(id: &str, why: DropReason) -> Dropped {
    Dropped { card_id: "c1".into(), client_message_id: id.into(), why }
}

fn pick(rounds: &[Value], keys: &[&str]) -> Vec<Vec<Value>> {
    rounds.iter().map(|r| keys.iter().map(|k| if *k == "state" { r.get("state").cloned().unwrap_or(json!("answered")) } else { r[*k].clone() }).collect()).collect()
}

#[test]
fn a_round_shows_the_reply_at_once_scrubbed_then_takes_the_answer_into_the_same_round() {
    let cards = DbCards::new();
    let id = cards.answered();
    record_waiting_reply(&cards, &waiting("m1", "Use NI CANARY-T2-waiting, then ship", 900));
    *cards.now.lock().unwrap() = 1_100;
    record_waiting_reply(&cards, &waiting("m2", "And tag it", 1_100));
    let card = cards.get(id).unwrap();
    assert!(!card.to_string().contains("CANARY"));
    assert_eq!(
        pick(&cards.rounds(id), &["id", "state", "reply"]),
        vec![vec![json!("m1"), json!("waiting"), json!("Use NI [vault:NI], then ship")], vec![json!("m2"), json!("waiting"), json!("And tag it")]]
    );
    // Nothing answered yet: the card has no `followUp` (no "manager answered").
    assert!(card.get("followUp").is_none());

    // The first reply's answer comes after the second reply was sent: it still lands in round one.
    *cards.now.lock().unwrap() = 1_200;
    deliver_card_followup(&cards, answer("m1", "Shipped.", 900, Some("Use NI CANARY-T2-waiting, then ship")));
    assert_eq!(
        pick(&cards.rounds(id), &["id", "state", "text"]),
        vec![vec![json!("m1"), json!("answered"), json!("Shipped.")], vec![json!("m2"), json!("waiting"), json!("")]]
    );
    let latest = &cards.get(id).unwrap()["followUp"];
    assert_eq!((&latest["id"], &latest["text"], &latest["reply"]), (&json!("m1"), &json!("Shipped."), &json!("Use NI [vault:NI], then ship")));
    assert_eq!((&latest["repliedAt"], &latest["at"]), (&json!(900), &json!(1_200)));
}

#[test]
fn a_round_is_taken_off_when_the_words_never_arrived_and_says_so_when_no_answer_came() {
    let cards = DbCards::new();
    let id = cards.answered();
    record_waiting_reply(&cards, &waiting("lost", "first", 900));
    record_waiting_reply(&cards, &waiting("quiet", "second", 950));
    record_dropped_reply(&cards, &dropped("lost", DropReason::Abandoned));
    record_dropped_reply(&cards, &dropped("quiet", DropReason::NoAnswer));
    assert_eq!(pick(&cards.rounds(id), &["id", "state"]), vec![vec![json!("quiet"), json!("unanswered")]]);
    // An answer already in the round is never turned back into "no answer".
    deliver_card_followup(&cards, answer("quiet", "Late answer.", 950, None));
    record_dropped_reply(&cards, &dropped("quiet", DropReason::Expired));
    assert_eq!(pick(&cards.rounds(id), &["state"]), vec![vec![json!("answered")]]);
}

#[test]
fn a_stopped_turn_keeps_the_reply_as_stopped_and_no_answer_for_it() {
    let cards = DbCards::new();
    let id = cards.answered();
    record_waiting_reply(&cards, &waiting("m1", "why?", 900));
    deliver_card_followup(&cards, FollowupResult { stopped: true, ..answer("m1", "", 900, Some("why?")) });
    assert_eq!(pick(&cards.rounds(id), &["state", "reply"]), vec![vec![json!("stopped"), json!("why?")]]);
    assert!(cards.get(id).unwrap().get("followUp").is_none());
}

#[test]
fn a_card_that_still_waits_keeps_no_round() {
    let cards = DbCards::new();
    cards.card("c1", "needs_decision", "open", None);
    record_waiting_reply(&cards, &waiting("m1", "hmm", 900));
    assert!(cards.get("c1").unwrap().get("followUps").is_none());
}

#[test]
fn rounds_outlive_the_card_being_opened_again_and_the_cap_never_drops_a_round_still_waiting() {
    let cards = DbCards::new();
    let id = cards.answered();
    record_waiting_reply(&cards, &waiting("first", "first reply", 900));
    for i in 1..CARD_FOLLOWUP_ROUNDS_MAX as i64 + 3 {
        *cards.now.lock().unwrap() = 1_000 + i;
        deliver_card_followup(&cards, answer(&format!("a{i}"), &format!("Answer {i}."), 900 + i, None));
    }
    let rounds = cards.rounds(id);
    assert_eq!(rounds.len(), CARD_FOLLOWUP_ROUNDS_MAX);
    assert_eq!((&rounds[0]["id"], &rounds[0]["state"]), (&json!("first"), &json!("waiting")));
    let last = format!("Answer {}.", CARD_FOLLOWUP_ROUNDS_MAX + 2);
    assert_eq!(rounds.last().unwrap()["text"], json!(last));
    // Opened again (one reply's words never arrived): the rounds stay under it.
    let moved = card_store::reopen(&mut cards.db.lock().unwrap(), id, None, 2_000).unwrap();
    assert!(moved.ok);
    let reopened = cards.get(id).unwrap();
    assert_eq!(reopened["status"], "open");
    assert_eq!(reopened["followUps"].as_array().unwrap().len(), CARD_FOLLOWUP_ROUNDS_MAX);
    assert_eq!(reopened["followUp"]["text"], json!(last));
    assert_eq!(reopened["answer"], Value::Null, "no answer is made up for it");
}

#[test]
fn a_round_still_waiting_when_ppm_stopped_is_settled_at_start() {
    let cards = DbCards::new();
    let id = cards.answered();
    record_waiting_reply(&cards, &waiting("m1", "still there?", 900));
    assert_eq!(card_store::settle_orphan_waiting_rounds(&cards.db.lock().unwrap(), 2_000).unwrap(), 1);
    assert_eq!(pick(&cards.rounds(id), &["state"]), vec![vec![json!("unanswered")]]);
    assert_eq!(card_store::settle_orphan_waiting_rounds(&cards.db.lock().unwrap(), 2_000).unwrap(), 0);
}
