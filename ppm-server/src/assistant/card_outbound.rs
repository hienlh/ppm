//! Which of the Assistant's cards go to the user's phone, and when (TS `card-outbound.ts`).
//!
//! A new card goes to Telegram at once, unless quiet hours are on: then it is `held` in the database, and the first moment
//! they are over — a clock timer at the window's end, or the bridge starting after PPM was off through it — sends one
//! "While you were away" header and the held cards, oldest first. A held card that stopped waiting meanwhile is skipped
//! rather than sent late. An `urgent` card always goes at once, and so does a card that answers a reply the user typed on
//! Telegram moments ago, or a schedule's chat stuck on it.
//!
//! A chat's approval or question made while nothing could carry it to the phone is not lost: once a chat can be reached it
//! goes out under one "Still waiting for you" header, if it still waits — the chat it came from is stopped until someone
//! answers. Other kinds made then stay in PPM.
//!
//! Everything outside is injected: the store, the clock and the place the cards are shown (`Sink`), so a trace from the
//! pinned TypeScript gate replays here unchanged.
use super::card_store::truthy;
use super::digest::{Cancel, Clock};
use serde_json::Value;
use std::sync::{Arc, Mutex};

/// Where cards are shown on the phone: the Telegram bridge while it runs.
pub trait Sink: Send + Sync {
    /// Whether a send now reaches anyone: the bridge runs and some chat is connected.
    fn ready(&self) -> bool;
    /// Shows these cards, after `header` when there is one.
    fn send(&self, cards: &[Value], header: Option<&str>);
    /// A card shown earlier stopped waiting: its copies lose their buttons and say how it ended.
    fn changed(&self, card: &Value);
    /// A card shown earlier was rewritten by its manager while it still waits: its copies show the new version.
    fn updated(&self, _card: &Value) {}
    /// A card sent earlier has stood unanswered past the overdue limit: one more message, with a sound.
    fn overdue(&self, _card: &Value) {}
    /// A card waiting on the user was held for the end of quiet hours: listed on the pinned desk now,
    /// which an edit does without a sound, so it is not out of sight until the window ends.
    fn list_held(&self, _card: &Value) {}
    /// The user snoozed a card: its copies keep their text, lose the buttons that answer, say until when, and offer
    /// Show now; it leaves the pinned desk. Nothing rings.
    fn snoozed(&self, _card: &Value) {}
    /// A snoozed card came back: the copies already on the phone point at the new message about to ring.
    fn resurfaced(&self, _card: &Value) {}
    /// The user brought a snoozed card back themselves: its copies get their buttons back, edited without a sound.
    fn unsnoozed(&self, _card: &Value) {}
}

/// The line a card back from a snooze rings under.
pub const REMINDER_HEADER: &str = "⏰ Reminder you set";

/// A snoozed card: it rings for nothing until it comes back (`card_snooze.rs`).
fn is_snoozed(card: &Value) -> bool {
    card["snoozedUntil"].is_number()
}

pub type Listener = Arc<dyn Fn(&Value, &str) + Send + Sync>;

pub trait Deps: Send + Sync {
    fn clock(&self) -> Arc<dyn Clock>;
    /// Hears every change of every card (`created`, `shown`, `overdue`, `restored`, anything else); the answer stops it.
    fn on_change(&self, listener: Listener) -> Cancel;
    /// When the quiet window now running ends; `None` outside quiet hours. An `Err` is logged and counts as not quiet.
    fn quiet_end(&self) -> Result<Option<i64>, String>;
    /// Cards held for the end of quiet hours, oldest first.
    fn held(&self) -> Vec<Value>;
    /// Open approvals and questions that never went out; `None` when this deployment leaves the catch-up out.
    fn unsent_waiting(&self) -> Option<Result<Vec<Value>, String>> {
        None
    }
    /// The stored card, as far as its status and `outbound` go.
    fn row(&self, id: &str) -> Option<Value>;
    /// The card as the screens and the phone read it.
    fn to_card(&self, row: &Value) -> Value {
        row.clone()
    }
    fn set_outbound(&self, id: &str, outbound: &'static str, at: i64);
    /// Whether the card answers a reply the user typed on Telegram moments ago: they are holding the phone and waiting.
    fn answers_phone(&self, _card: &Value) -> bool {
        false
    }
}

const STILL_SHOWN: [&str; 2] = ["open", "info"];
const MIN_TIMER_MS: i64 = 1000;

pub fn away_header(n: usize) -> String {
    format!("While you were away: {n} item{}", if n == 1 { "" } else { "s" })
}
pub fn still_waiting_header(n: usize) -> String {
    format!("Still waiting for you: {n} item{}", if n == 1 { "" } else { "s" })
}

#[derive(Default)]
struct State {
    sink: Option<Arc<dyn Sink>>,
    off: Option<Cancel>,
    timer: Option<Cancel>,
}

pub struct CardOutbound {
    deps: Arc<dyn Deps>,
    st: Mutex<State>,
}

fn shown(status: &Value) -> bool {
    status.as_str().is_some_and(|s| STILL_SHOWN.contains(&s))
}

impl CardOutbound {
    pub fn new(deps: Arc<dyn Deps>) -> Arc<Self> {
        Arc::new(Self { deps, st: Mutex::new(State::default()) })
    }

    fn sink(&self) -> Option<Arc<dyn Sink>> {
        self.st.lock().unwrap().sink.clone()
    }

    fn ready_sink(&self) -> Option<Arc<dyn Sink>> {
        self.sink().filter(|s| s.ready())
    }

    fn safe_quiet_end(&self) -> Option<i64> {
        match self.deps.quiet_end() {
            Ok(end) => end,
            Err(e) => {
                plog!(Warn, "assistant-cards", "", "quiet hours unreadable, sending: {e}");
                None
            }
        }
    }

    fn rings_now(&self, card: &Value) -> bool {
        card["kind"] == "urgent" || card["payload"]["scheduledTurn"] == true || self.deps.answers_phone(card)
    }

    fn outbound_of(&self, id: &str) -> Option<String> {
        self.deps.row(id).and_then(|r| r["outbound"].as_str().map(str::to_owned))
    }

    fn schedule(self: &Arc<Self>, at: i64) {
        let clock = self.deps.clock();
        let gate = self.clone();
        let cancel = clock.set_timer(
            Box::new(move || {
                gate.st.lock().unwrap().timer = None;
                gate.flush();
            }),
            (at - clock.now()).max(MIN_TIMER_MS),
        );
        let previous = self.st.lock().unwrap().timer.replace(cancel);
        if let Some(previous) = previous {
            previous();
        }
    }

    fn on_created(self: &Arc<Self>, card: &Value) {
        self.deliver(card, None);
    }

    /// Sends a card now, under `header` when there is one, unless quiet hours hold it for their end.
    fn deliver(self: &Arc<Self>, card: &Value, header: Option<&str>) {
        // A card waiting behind another of its chat has no buttons yet: it goes out once in front.
        if truthy(&card["payload"]["queued"]) {
            return;
        }
        // An MCP sign-in notice stays in PPM: signing in never waits on the user, so nothing rings for it.
        if super::mcp_sign_in_notice::is_notice(card) {
            return;
        }
        let id = card["id"].as_str().unwrap_or("");
        let now = self.deps.clock().now();
        let Some(sink) = self.ready_sink() else { return self.deps.set_outbound(id, "skipped", now) };
        let end = if self.rings_now(card) { None } else { self.safe_quiet_end() };
        if let Some(end) = end {
            self.deps.set_outbound(id, "held", now);
            self.list_held(card);
            if self.st.lock().unwrap().timer.is_none() {
                self.schedule(end);
            }
            return;
        }
        self.deps.set_outbound(id, "sent", now);
        sink.send(std::slice::from_ref(card), header);
    }

    /// The card as it is stored now, when it still waits and is not snoozed: an event read before a later answer or
    /// snooze must not ring for a card that no longer waits.
    fn still_back(&self, card: &Value) -> bool {
        let row = self.deps.row(card["id"].as_str().unwrap_or(""));
        let row = row.as_ref().unwrap_or(card);
        shown(&row["status"]) && !is_snoozed(row)
    }

    /// A queued card reached the front of its chat: it goes out now, as a new card would.
    fn on_shown(self: &Arc<Self>, card: &Value) {
        if is_snoozed(card) {
            return;
        }
        if matches!(self.outbound_of(card["id"].as_str().unwrap_or("")).as_deref(), Some("sent" | "held")) {
            return;
        }
        self.on_created(card);
    }

    /// A card left unanswered too long: rung once more, or sent now if it never went out.
    fn on_overdue(self: &Arc<Self>, card: &Value) {
        if !shown(&card["status"]) || is_snoozed(card) {
            return;
        }
        let Some(sink) = self.ready_sink() else { return };
        let id = card["id"].as_str().unwrap_or("");
        let outbound = self.outbound_of(id);
        if outbound.as_deref() != Some("sent") {
            // Held for quiet hours, or made while nothing could be reached: a schedule's stuck chat goes now; anything
            // else keeps waiting for quiet hours to end like every other held card.
            if outbound.as_deref() == Some("held") && !self.rings_now(card) {
                return;
            }
            self.deps.set_outbound(id, "sent", self.deps.clock().now());
            sink.send(std::slice::from_ref(card), None);
            return;
        }
        if !self.rings_now(card) && self.safe_quiet_end().is_some() {
            return;
        }
        // The first mark (3 minutes) only says since when the card waits; the phone rings once, at the 20-minute
        // reminder. A card that rings now (urgent, a schedule's chat nobody is at) still rings at the first mark.
        if is_first_overdue_mark(card) && !self.rings_now(card) {
            return;
        }
        sink.overdue(card);
    }

    /// A withdrawn card the user brought back: its copy on the phone lost its buttons when it was withdrawn, so it goes out
    /// once more; one that never went out goes out now as a new card would.
    fn on_restored(self: &Arc<Self>, card: &Value) {
        if self.outbound_of(card["id"].as_str().unwrap_or("")).as_deref() == Some("sent") {
            if let Some(sink) = self.ready_sink() {
                sink.send(std::slice::from_ref(card), None);
            }
            return;
        }
        self.on_created(card);
    }

    /// The user snoozed a card. Copies on the phone say so; one held for quiet hours is no longer owed (it is owed again
    /// when it comes back), so the end of the window does not send it.
    fn on_snoozed(self: &Arc<Self>, card: &Value) {
        let id = card["id"].as_str().unwrap_or("");
        let outbound = self.outbound_of(id);
        if outbound.as_deref() == Some("held") {
            self.deps.set_outbound(id, "skipped", self.deps.clock().now());
        }
        if matches!(outbound.as_deref(), Some("sent" | "held")) {
            if let Some(sink) = self.sink() {
                sink.snoozed(card);
            }
        }
    }

    /// A snoozed card came back: a new message rings under "⏰ Reminder you set", as a new card would (quiet hours hold
    /// it, an urgent card rings).
    fn on_resurfaced(self: &Arc<Self>, card: &Value) {
        if shown(&card["status"]) && !is_snoozed(card) && self.still_back(card) {
            if let Some(sink) = self.sink() {
                sink.resurfaced(card);
            }
            self.deliver(card, Some(REMINDER_HEADER));
        }
    }

    /// The user's own Show now: the copies get their buttons back, silently; nothing new is sent.
    fn on_unsnoozed(self: &Arc<Self>, card: &Value) {
        if self.outbound_of(card["id"].as_str().unwrap_or("")).as_deref() != Some("sent") || !self.still_back(card) {
            return;
        }
        if let Some(sink) = self.ready_sink() {
            sink.unsnoozed(card);
        }
    }

    fn on_changed(self: &Arc<Self>, card: &Value) {
        let outbound = self.outbound_of(card["id"].as_str().unwrap_or(""));
        let sent = outbound.as_deref() == Some("sent");
        if is_snoozed(card) && shown(&card["status"]) {
            return;
        }
        // Answered on the phone, then opened again because the words never arrived: the copy there has lost its buttons, so
        // the card goes out once more, saying why.
        if card["status"] == "open" && truthy(&card["answer"]["note"]) {
            if sent {
                if let Some(sink) = self.ready_sink() {
                    sink.send(std::slice::from_ref(card), None);
                }
            }
            return;
        }
        if shown(&card["status"]) {
            return;
        }
        // A held card has no message to rewrite, but may be listed on the desk: it leaves there now.
        if sent || outbound.as_deref() == Some("held") {
            if let Some(sink) = self.sink() {
                sink.changed(card);
            }
        }
    }

    /// A card its manager rewrote (`report_update`): copies already on the phone are edited and rung once. One held for
    /// quiet hours goes out in its new version when they end (the held list reads it then); one never sent waits too.
    fn on_updated(self: &Arc<Self>, card: &Value) {
        if !shown(&card["status"]) {
            return self.on_changed(card);
        }
        if self.outbound_of(card["id"].as_str().unwrap_or("")).as_deref() != Some("sent") {
            return;
        }
        if let Some(sink) = self.ready_sink() {
            // A snoozed card rewritten by its manager stays snoozed: its copies keep saying so, without answer buttons.
            if is_snoozed(card) {
                sink.snoozed(card);
            } else {
                sink.updated(card);
            }
        }
    }

    /// Puts a held card waiting on the user on the pinned desk; a failure there never stops it being held.
    fn list_held(&self, card: &Value) {
        if !card["kind"].as_str().is_some_and(|k| super::card_store::WAITING_CARD_KINDS.contains(&k)) {
            return;
        }
        if let Some(sink) = self.sink() {
            sink.list_held(card);
        }
    }

    /// Sends what quiet hours held, once they are over; skips cards that stopped waiting.
    pub fn flush(self: &Arc<Self>) {
        if let Some(end) = self.safe_quiet_end() {
            return self.schedule(end);
        }
        let rows = self.deps.held();
        let Some(sink) = self.ready_sink().filter(|_| !rows.is_empty()) else { return };
        let now = self.deps.clock().now();
        let mut sendable = Vec::new();
        for row in &rows {
            if shown(&row["status"]) {
                sendable.push(self.deps.to_card(row));
            } else {
                self.deps.set_outbound(row["id"].as_str().unwrap_or(""), "skipped", now);
            }
        }
        if sendable.is_empty() {
            return;
        }
        for card in &sendable {
            self.deps.set_outbound(card["id"].as_str().unwrap_or(""), "sent", now);
        }
        sink.send(&sendable, Some(&away_header(sendable.len())));
    }

    /// Sends the open cards waiting on the user that never went out, now that a chat can be reached; in quiet hours they are
    /// held for the window's end like any card made then. A chat may have become reachable (connected, bound): call again.
    pub fn catch_up(self: &Arc<Self>) {
        let Some(sink) = self.ready_sink() else { return };
        let Some(rows) = self.deps.unsent_waiting() else { return };
        let rows = match rows {
            Ok(rows) => rows,
            Err(e) => return plog!(Warn, "assistant-cards", "", "unsent cards unreadable: {e}"),
        };
        if rows.is_empty() {
            return;
        }
        let now = self.deps.clock().now();
        if let Some(end) = self.safe_quiet_end() {
            for row in &rows {
                self.deps.set_outbound(row["id"].as_str().unwrap_or(""), "held", now);
                self.list_held(&self.deps.to_card(row));
            }
            if self.st.lock().unwrap().timer.is_none() {
                self.schedule(end);
            }
            return;
        }
        let cards: Vec<Value> = rows.iter().map(|r| self.deps.to_card(r)).collect();
        for card in &cards {
            self.deps.set_outbound(card["id"].as_str().unwrap_or(""), "sent", now);
        }
        sink.send(&cards, Some(&still_waiting_header(cards.len())));
    }

    /// The bridge started: cards go to it, and what quiet hours held goes out if they are over.
    pub fn attach(self: &Arc<Self>, sink: Arc<dyn Sink>) {
        let listen = {
            let mut st = self.st.lock().unwrap();
            st.sink = Some(sink);
            st.off.is_none()
        };
        if listen {
            let gate = self.clone();
            let off = self.deps.on_change(Arc::new(move |card, change| match change {
                "created" => gate.on_created(card),
                "shown" => gate.on_shown(card),
                "overdue" => gate.on_overdue(card),
                "restored" => gate.on_restored(card),
                "updated" => gate.on_updated(card),
                "snoozed" => gate.on_snoozed(card),
                "resurfaced" => gate.on_resurfaced(card),
                "unsnoozed" => gate.on_unsnoozed(card),
                _ => gate.on_changed(card),
            }));
            self.st.lock().unwrap().off = Some(off);
        }
        self.flush();
        self.catch_up();
    }

    /// Stops listening; with `sink`, only when that sink is still the attached one.
    pub fn detach(&self, sink: Option<&Arc<dyn Sink>>) {
        let (off, timer) = {
            let mut st = self.st.lock().unwrap();
            if let (Some(given), Some(current)) = (sink, &st.sink) {
                if !Arc::ptr_eq(given, current) {
                    return;
                }
            } else if sink.is_some() {
                // Asked to detach a sink when none is attached: nothing to compare, so it differs.
                return;
            }
            st.sink = None;
            (st.off.take(), st.timer.take())
        };
        if let Some(off) = off {
            off();
        }
        if let Some(timer) = timer {
            timer();
        }
    }
}

/// Whether an overdue change is a card's first mark: `waiting_cards::mark_overdue` wrote `overdueRound` 0 at
/// `APPROVAL_OVERDUE_MS`, before any reminder. A card with no round written (an older row) rings as before.
fn is_first_overdue_mark(card: &Value) -> bool {
    card["payload"]["overdueRound"].as_u64() == Some(0)
}

/// Replays the scenarios in `tests/contracts/card-outbound-traces` (golden traces from the pinned TypeScript gate,
/// `tests/contracts/card-outbound-trace.ts`): what went to the phone, what the gate wrote into the store, the live timers.
#[cfg(test)]
mod card_outbound_trace {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeMap;

    struct Timer {
        id: usize,
        at: i64,
        f: Option<Box<dyn FnOnce() + Send>>,
        live: bool,
    }
    struct FakeClock {
        t: Mutex<i64>,
        timers: Mutex<Vec<Arc<Mutex<Timer>>>>,
    }
    impl Clock for FakeClock {
        fn now(&self) -> i64 {
            *self.t.lock().unwrap()
        }
        fn set_timer(&self, f: Box<dyn FnOnce() + Send>, ms: i64) -> Cancel {
            let mut all = self.timers.lock().unwrap();
            let timer = Arc::new(Mutex::new(Timer { id: all.len(), at: self.now() + ms.max(0), f: Some(f), live: true }));
            all.push(timer.clone());
            Box::new(move || timer.lock().unwrap().live = false)
        }
    }

    #[derive(Default)]
    struct World {
        rows: Mutex<BTreeMap<String, Value>>,
        order: Mutex<i64>,
        quiet_end: Mutex<Option<i64>>,
        quiet_throws: Mutex<bool>,
        unsent_throws: Mutex<bool>,
        no_unsent: bool,
        ready: Mutex<bool>,
        phone: Mutex<Vec<String>>,
        listener: Mutex<Option<Listener>>,
        calls: Mutex<Vec<Value>>,
    }

    struct FakeDeps {
        w: Arc<World>,
        clock: Arc<FakeClock>,
    }
    impl Deps for FakeDeps {
        fn clock(&self) -> Arc<dyn Clock> {
            self.clock.clone()
        }
        fn on_change(&self, listener: Listener) -> Cancel {
            *self.w.listener.lock().unwrap() = Some(listener);
            let w = self.w.clone();
            Box::new(move || *w.listener.lock().unwrap() = None)
        }
        fn quiet_end(&self) -> Result<Option<i64>, String> {
            if *self.w.quiet_throws.lock().unwrap() {
                return Err("unreadable".into());
            }
            Ok(*self.w.quiet_end.lock().unwrap())
        }
        fn held(&self) -> Vec<Value> {
            let mut held: Vec<Value> = self.w.rows.lock().unwrap().values().filter(|r| r["outbound"] == "held").cloned().collect();
            held.sort_by_key(|r| (r["createdAt"].as_i64(), r["order"].as_i64()));
            held
        }
        fn unsent_waiting(&self) -> Option<Result<Vec<Value>, String>> {
            if self.w.no_unsent {
                return None;
            }
            if *self.w.unsent_throws.lock().unwrap() {
                return Some(Err("unreadable".into()));
            }
            let mut rows: Vec<Value> = self
                .w
                .rows
                .lock()
                .unwrap()
                .values()
                .filter(|r| {
                    let kind = r["kind"].as_str().unwrap_or("");
                    let owed = super::super::card_store::WAITING_CARD_KINDS.contains(&kind)
                        || (r["resurfacedAt"].is_number() && super::super::card_store::REPORT_CARD_KINDS.contains(&kind));
                    matches!(r["outbound"].as_str(), Some("pending" | "skipped")) && r["status"] == "open" && r["snoozedUntil"].is_null() && owed && !truthy(&r["payload"]["queued"])
                })
                .cloned()
                .collect();
            rows.sort_by_key(|r| (r["createdAt"].as_i64(), r["order"].as_i64()));
            Some(Ok(rows))
        }
        fn row(&self, id: &str) -> Option<Value> {
            self.w.rows.lock().unwrap().get(id).cloned()
        }
        fn set_outbound(&self, id: &str, outbound: &'static str, at: i64) {
            if let Some(r) = self.w.rows.lock().unwrap().get_mut(id) {
                r["outbound"] = json!(outbound);
            }
            self.w.calls.lock().unwrap().push(json!({"outbound":id,"to":outbound,"at":at}));
        }
        fn answers_phone(&self, card: &Value) -> bool {
            self.w.phone.lock().unwrap().iter().any(|p| Some(p.as_str()) == card["id"].as_str())
        }
    }

    struct FakeSink(Arc<World>);
    impl Sink for FakeSink {
        fn ready(&self) -> bool {
            *self.0.ready.lock().unwrap()
        }
        fn send(&self, cards: &[Value], header: Option<&str>) {
            let mut call = json!({"send":cards.iter().map(|c| c["id"].clone()).collect::<Vec<_>>()});
            if let Some(h) = header {
                call["header"] = json!(h);
            }
            self.0.calls.lock().unwrap().push(call);
        }
        fn changed(&self, card: &Value) {
            self.0.calls.lock().unwrap().push(json!({"changed":card["id"]}));
        }
        fn overdue(&self, card: &Value) {
            self.0.calls.lock().unwrap().push(json!({"overdue":card["id"]}));
        }
        fn list_held(&self, card: &Value) {
            self.0.calls.lock().unwrap().push(json!({"listHeld":card["id"]}));
        }
        fn snoozed(&self, card: &Value) {
            self.0.calls.lock().unwrap().push(json!({"snoozed":card["id"]}));
        }
        fn unsnoozed(&self, card: &Value) {
            self.0.calls.lock().unwrap().push(json!({"unsnoozed":card["id"]}));
        }
    }

    fn replay(source: &str) -> Value {
        let scenario: Value = serde_json::from_str(source).unwrap();
        let w = Arc::new(World { no_unsent: scenario["noUnsent"] == true, ready: Mutex::new(true), ..World::default() });
        let clock = Arc::new(FakeClock { t: Mutex::new(scenario["start"].as_i64().unwrap()), timers: Mutex::new(vec![]) });
        let gate = CardOutbound::new(Arc::new(FakeDeps { w: w.clone(), clock: clock.clone() }));
        let sink: Arc<dyn Sink> = Arc::new(FakeSink(w.clone()));
        let mut out = Vec::new();
        for (n, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
            let op = step["op"].as_str().unwrap();
            match op {
                "card" => {
                    let now = clock.now();
                    let mut order = w.order.lock().unwrap();
                    let label = step["label"].as_str().unwrap().to_owned();
                    w.rows.lock().unwrap().insert(
                        label.clone(),
                        json!({"id":label,"kind":step["kind"],"status":step.get("status").unwrap_or(&json!("open")),"payload":step.get("payload").cloned().unwrap_or(json!({})),
                            "answer":step.get("answer").cloned().unwrap_or(Value::Null),"sessionId":step.get("session").cloned().unwrap_or(Value::Null),
                            "outbound":step.get("outbound").unwrap_or(&json!("pending")),"createdAt":step.get("createdAt").cloned().unwrap_or(json!(now)),"order":*order}),
                    );
                    *order += 1;
                }
                "set" => {
                    let mut rows = w.rows.lock().unwrap();
                    let row = rows.get_mut(step["card"].as_str().unwrap()).unwrap();
                    for (k, v) in step["fields"].as_object().unwrap() {
                        row[k] = v.clone();
                    }
                }
                "quiet" => {
                    *w.quiet_end.lock().unwrap() = step["end"].as_i64();
                    *w.quiet_throws.lock().unwrap() = step["throws"] == true;
                }
                "ready" => *w.ready.lock().unwrap() = step["value"].as_bool().unwrap(),
                "phone" => *w.phone.lock().unwrap() = step["labels"].as_array().unwrap().iter().map(|l| l.as_str().unwrap().to_owned()).collect(),
                "unsentThrows" => *w.unsent_throws.lock().unwrap() = step["value"].as_bool().unwrap(),
                "event" => {
                    let card = {
                        let mut rows = w.rows.lock().unwrap();
                        let row = rows.get_mut(step["card"].as_str().unwrap()).unwrap();
                        if let Some(fields) = step["fields"].as_object() {
                            for (k, v) in fields {
                                row[k] = v.clone();
                            }
                        }
                        row.clone()
                    };
                    let listener = w.listener.lock().unwrap().clone();
                    if let Some(listener) = listener {
                        listener(&card, step["change"].as_str().unwrap());
                    }
                }
                "advance" => {
                    let target = clock.now() + step["ms"].as_i64().unwrap();
                    loop {
                        let due = {
                            let all = clock.timers.lock().unwrap();
                            all.iter().filter(|t| {
                                let t = t.lock().unwrap();
                                t.live && t.at <= target
                            }).min_by_key(|t| {
                                let t = t.lock().unwrap();
                                (t.at, t.id)
                            }).cloned()
                        };
                        let Some(due) = due else { break };
                        let f = {
                            let mut t = due.lock().unwrap();
                            let mut now = clock.t.lock().unwrap();
                            *now = (*now).max(t.at);
                            t.live = false;
                            t.f.take()
                        };
                        if let Some(f) = f {
                            f();
                        }
                    }
                    *clock.t.lock().unwrap() = target;
                }
                "attach" => gate.attach(sink.clone()),
                "detach" => {
                    if step["other"] == true {
                        let other: Arc<dyn Sink> = Arc::new(FakeSink(w.clone()));
                        gate.detach(Some(&other));
                    } else {
                        gate.detach(Some(&sink));
                    }
                }
                "flush" => gate.flush(),
                "catchUp" => gate.catch_up(),
                other => panic!("unknown op {other}"),
            }
            let calls = std::mem::take(&mut *w.calls.lock().unwrap());
            let timers: Vec<i64> = clock.timers.lock().unwrap().iter().filter_map(|t| {
                let t = t.lock().unwrap();
                t.live.then_some(t.at)
            }).collect();
            let outbound: serde_json::Map<String, Value> = w.rows.lock().unwrap().values().map(|r| (r["id"].as_str().unwrap().to_owned(), r["outbound"].clone())).collect();
            out.push(json!({"step":n,"op":op,"calls":calls,"timers":timers,"outbound":outbound,"listening":w.listener.lock().unwrap().is_some()}));
        }
        Value::Array(out)
    }

    fn same(got: &Value, want: &Value, name: &str) {
        let (got, want) = (got.as_array().unwrap(), want.as_array().unwrap());
        for (g, w) in got.iter().zip(want) {
            assert_eq!(g, w, "{name} step {} ({})", w["step"], w["op"]);
        }
        assert_eq!(got.len(), want.len(), "{name} step count");
    }

    macro_rules! scenario {
        ($test:ident, $file:literal) => {
            #[test]
            fn $test() {
                let got = replay(include_str!(concat!("../../../tests/contracts/card-outbound-traces/", $file, ".json")));
                let want: Value = serde_json::from_str(include_str!(concat!("../../../tests/contracts/card-outbound-traces/", $file, ".golden.json"))).unwrap();
                same(&got, &want, $file);
            }
        };
    }
    /// One reminder per card (ppm/343): the first overdue mark (round 0, 3 minutes) does not ring the phone, the
    /// 20-minute reminder (round 1) does; an urgent card and a card the phone answers ring at the first mark too; a row
    /// with no round written rings as it always did.
    #[test]
    fn the_first_overdue_mark_is_silent_and_the_reminder_rings() {
        let got = replay(
            r#"{"start": 1000000, "steps": [
                {"op": "attach"},
                {"op": "card", "label": "a", "kind": "approval"},
                {"op": "event", "card": "a", "change": "created"},
                {"op": "event", "card": "a", "change": "overdue", "fields": {"payload": {"waitingSince": 1000000, "overdueRound": 0}}},
                {"op": "event", "card": "a", "change": "overdue", "fields": {"payload": {"waitingSince": 1000000, "overdueRound": 1}}},
                {"op": "card", "label": "u", "kind": "urgent"},
                {"op": "event", "card": "u", "change": "created"},
                {"op": "event", "card": "u", "change": "overdue", "fields": {"payload": {"waitingSince": 1000000, "overdueRound": 0}}},
                {"op": "card", "label": "p", "kind": "approval"},
                {"op": "event", "card": "p", "change": "created"},
                {"op": "phone", "labels": ["p"]},
                {"op": "event", "card": "p", "change": "overdue", "fields": {"payload": {"waitingSince": 1000000, "overdueRound": 0}}},
                {"op": "card", "label": "o", "kind": "approval"},
                {"op": "event", "card": "o", "change": "created"},
                {"op": "event", "card": "o", "change": "overdue"}
            ]}"#,
        );
        let rang = |step: usize| got[step]["calls"].as_array().unwrap().iter().any(|c| !c["overdue"].is_null());
        assert!(got[2]["calls"].as_array().unwrap().iter().any(|c| c["send"] == json!(["a"])), "the card itself went out: {got}");
        assert!(!rang(3), "the 3-minute mark is silent: {}", got[3]);
        assert!(rang(4), "the 20-minute reminder rings: {}", got[4]);
        assert!(rang(7), "an urgent card rings at the first mark: {}", got[7]);
        assert!(rang(11), "a card the phone answers rings at the first mark: {}", got[11]);
        assert!(rang(14), "a row with no round written rings as before: {}", got[14]);
    }

    scenario!(card_outbound_trace_gate, "gate");
    scenario!(card_outbound_trace_no_catch_up, "no-catch-up");
    scenario!(card_outbound_trace_held_desk, "held-desk");

    // ── Snooze (written before the implementation) ──────────────────────────────────────────────────────────────
    // `snoozed` rewrites the copies already on the phone (no buttons to answer, "Snoozed until …", Show now): the sink
    // records it as `{"snoozed": id}` once `Sink` has that method. `resurfaced` rings a new message, under quiet hours
    // like a new card. `unsnoozed` (the user's own Show now) sends nothing new.

    fn sends(step: &Value) -> Vec<Value> {
        step["calls"].as_array().unwrap().iter().filter_map(|c| c.get("send").cloned()).collect()
    }

    #[test]
    fn a_snoozed_card_loses_its_buttons_on_the_phone_and_rings_anew_when_it_comes_back() {
        let got = replay(
            r#"{"start":1000,"steps":[
                {"op":"card","label":"A","kind":"needs_decision","outbound":"sent"},
                {"op":"attach"},
                {"op":"event","card":"A","change":"snoozed","fields":{"snoozedUntil":5000}},
                {"op":"event","card":"A","change":"resurfaced","fields":{"snoozedUntil":null,"resurfacedAt":5000,"outbound":"pending"}}
            ]}"#,
        );
        assert_eq!(got[2]["calls"], json!([{"snoozed":"A"}]), "the copies say it is snoozed; nothing new is sent");
        assert_eq!(sends(&got[3]), vec![json!(["A"])], "back: a new message rings");
        assert!(got[3]["calls"].as_array().unwrap().iter().any(|c| c["header"] == REMINDER_HEADER), "under its reminder line");
        assert_eq!(got[3]["outbound"]["A"], "sent");
    }

    #[test]
    fn a_card_answered_before_its_reminder_went_out_rings_for_nothing() {
        let got = replay(
            r#"{"start":1000,"steps":[
                {"op":"card","label":"A","kind":"needs_decision","outbound":"sent"},
                {"op":"attach"},
                {"op":"event","card":"A","change":"resurfaced","fields":{"status":"answered","resurfacedAt":5000,"outbound":"pending"}}
            ]}"#,
        );
        assert!(sends(&got[2]).is_empty());
    }

    #[test]
    fn a_card_back_in_quiet_hours_waits_for_them_to_end_unless_it_is_urgent() {
        let got = replay(
            r#"{"start":1000,"steps":[
                {"op":"card","label":"A","kind":"done","outbound":"sent"},
                {"op":"card","label":"U","kind":"urgent","outbound":"sent"},
                {"op":"attach"},
                {"op":"quiet","end":90000},
                {"op":"event","card":"A","change":"resurfaced","fields":{"resurfacedAt":5000,"outbound":"pending"}},
                {"op":"event","card":"U","change":"resurfaced","fields":{"resurfacedAt":5000,"outbound":"pending"}},
                {"op":"quiet","end":null},
                {"op":"advance","ms":100000}
            ]}"#,
        );
        assert!(sends(&got[4]).is_empty(), "held for the end of quiet hours");
        assert_eq!(got[4]["outbound"]["A"], "held");
        assert_eq!(sends(&got[5]), vec![json!(["U"])], "an urgent card rings at once");
        assert!(sends(&got[7]).iter().any(|s| s.as_array().unwrap().contains(&json!("A"))), "sent once quiet hours end");
    }

    #[test]
    fn show_now_sends_nothing_new() {
        let got = replay(
            r#"{"start":1000,"steps":[
                {"op":"card","label":"A","kind":"needs_decision","outbound":"sent"},
                {"op":"attach"},
                {"op":"event","card":"A","change":"unsnoozed","fields":{"snoozedUntil":null,"resurfacedAt":2000}}
            ]}"#,
        );
        assert_eq!(got[2]["calls"], json!([{"unsnoozed":"A"}]), "the copies get their buttons back, silently; nothing new");
        assert_eq!(got[2]["outbound"]["A"], "sent");
    }

    #[test]
    fn a_reminder_owed_while_nothing_could_reach_the_phone_goes_out_once_it_can() {
        // The card came back while the bridge was down: `outbound='pending'` keeps the reminder owed, done reports included.
        // `FakeDeps::unsent_waiting` mirrors the live query (`LiveDeps::unsent_waiting` in `telegram/card_relay.rs`): widen both.
        let got = replay(
            r#"{"start":1000,"steps":[
                {"op":"card","label":"R","kind":"done","outbound":"pending"},
                {"op":"set","card":"R","fields":{"resurfacedAt":900}},
                {"op":"attach"}
            ]}"#,
        );
        assert!(sends(&got[2]).iter().any(|s| s.as_array().unwrap().contains(&json!("R"))));
    }
}
