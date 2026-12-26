//! The approvals the PPM Assistant's tool endpoint asks for before it changes anything. The tool call puts a card on the
//! Assistant session (the chat holds it as the session's pending approval and shows it on every device showing the
//! session), then waits — its HTTP call held open — for the first device to answer.
//!
//! A card waits until it is answered, however long that takes: the user may be away from every device, and a question that
//! expires on its own only makes them ask the agent again. What ends it otherwise is the turn or the call going away.
//!
//! A call ends one of five ways, and only `Approved` runs anything:
//!  - `Approved` / `Denied`: PPM's Full mode answered it (`auto`, no card shown) or a device answered the card;
//!  - `Withdrawn`: the agent's HTTP call closed, the user typed a message instead, or the turn ended;
//!  - `Unavailable`: nobody could be asked at all (a turn PPM started on its own, no such session, too many waiting);
//!  - `Timeout`: only under [`TIMEOUT_ENV`], which tests set so that a card nobody answers can end within the test.
//!
//! An answer counts only from the session the card was asked in, and the first answer wins.
use super::full_mode::{db_write_connections, FullModeAction, TurnOrigin, Verdict as FullVerdict, UNATTENDED_REFUSAL};
use crate::{api, chat::socket::Offer, Server};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::oneshot;

pub(crate) const TIMEOUT_ENV: &str = "PPM_ASSISTANT_APPROVAL_TIMEOUT_MS";
pub(crate) const MAX_IN_FLIGHT_PER_SESSION: usize = 4;
pub(crate) const MAX_PER_MINUTE: usize = 20;
pub(crate) const MAX_PENDING: usize = 64;
/// The providers' own tool timeout; a limit is held under it so the agent hears this broker's reply, not the provider's.
const TOOL_TIMEOUT_MS: u64 = 2_147_483_647;
const MINUTE_MS: i64 = 60_000;

pub(crate) const DENIED: &str = "The user declined. Nothing was done; do not try again or reach the same result another way unless the user asks.";
const NO_DEVICE: &str = "The approval card could not be shown: this Assistant session is not running in PPM. Nothing was done.";
const BUSY: &str = "Too many approvals are already waiting in this session; wait for the user to answer them. Nothing was done.";
const WITHDRAWN_CALL: &str = "The request was withdrawn before the user answered. Nothing was done.";

/// How long a shown card waits for its answer: without limit (None) unless the environment names one.
pub(crate) fn timeout_ms(raw: Option<&str>) -> Option<u64> {
    raw?.trim().parse::<u64>().ok().filter(|n| *n >= 100 && *n < TOOL_TIMEOUT_MS)
}

/// "10 minutes", or "40 seconds" under a minute.
fn minutes_or_seconds(ms: u64) -> String {
    let seconds = (ms as f64 / 1000.0).round() as u64;
    let (n, unit) = if seconds >= 60 { ((seconds as f64 / 60.0).round() as u64, "minute") } else { (seconds, "second") };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Approved { auto: bool },
    Denied(String),
    Timeout(String),
    Withdrawn(String),
    Unavailable(String),
}
impl Verdict {
    /// The outcome word the agent reads in a refusal.
    pub(crate) fn outcome(&self) -> &'static str {
        match self {
            Self::Approved { .. } => "approved",
            Self::Denied(_) => "declined",
            Self::Timeout(_) => "no-answer",
            Self::Withdrawn(_) => "withdrawn",
            Self::Unavailable(_) => "unavailable",
        }
    }
    pub(crate) fn reason(&self) -> &str {
        match self {
            Self::Approved { .. } => "",
            Self::Denied(r) | Self::Timeout(r) | Self::Withdrawn(r) | Self::Unavailable(r) => r,
        }
    }
}

/// What a tool asks the user to approve. `summary` is built from the catalog and the values PPM read, never from the agent's wording.
pub(crate) struct Ask {
    pub tool: &'static str,
    pub input: Value,
    pub summary: Value,
    /// For a database write: the connection's id, which Full mode checks against `db_write_connections`. Never shown.
    pub connection_id: Option<i64>,
    /// The action reaches a folder PPM keeps private (`private_paths.rs`). Never shown.
    pub touches_private: bool,
    /// Why this card is shown even in Full mode.
    pub always_ask: Option<String>,
}

enum End {
    /// The answer, and the channel it came by (`ws` for a device in PPM, else what `settle_from_server` was told).
    Answer(bool, String),
    Withdrawn(String),
}
struct Pending {
    session: String,
    review_in_ppm: bool,
    end: oneshot::Sender<End>,
}
#[derive(Default)]
struct Inner {
    pending: HashMap<String, Pending>,
    asked: HashMap<String, VecDeque<i64>>,
}
#[derive(Clone, Default)]
pub(crate) struct Broker(Arc<Mutex<Inner>>);

impl Broker {
    /// Registers a request, or says why it cannot wait.
    fn admit(&self, session: &str, review_in_ppm: bool, now_ms: i64) -> Result<(String, oneshot::Receiver<End>), Verdict> {
        let mut inner = self.0.lock().unwrap();
        if inner.pending.len() >= MAX_PENDING || inner.pending.values().filter(|p| p.session == session).count() >= MAX_IN_FLIGHT_PER_SESSION {
            return Err(Verdict::Unavailable(BUSY.into()));
        }
        let asked = inner.asked.entry(session.to_owned()).or_default();
        while asked.front().is_some_and(|t| now_ms - t >= MINUTE_MS) {
            asked.pop_front();
        }
        if asked.len() >= MAX_PER_MINUTE {
            return Err(Verdict::Unavailable(format!("Approval was asked {MAX_PER_MINUTE} times in the last minute; wait before asking again. Nothing was done.")));
        }
        asked.push_back(now_ms);
        let id = uuid::Uuid::new_v4().to_string();
        let (end, rx) = oneshot::channel();
        inner.pending.insert(id.clone(), Pending { session: session.to_owned(), review_in_ppm, end });
        Ok((id, rx))
    }
    fn forget(&self, id: &str) {
        self.0.lock().unwrap().pending.remove(id);
    }
    pub(crate) fn has(&self, request_id: &str) -> bool {
        self.0.lock().unwrap().pending.contains_key(request_id)
    }
    /// A browser WS device's answer in PPM; false when nothing with that id waits in that session (the first answer wins).
    pub(crate) fn settle(&self, session: &str, request_id: &str, approved: bool) -> bool {
        let mut inner = self.0.lock().unwrap();
        if inner.pending.get(request_id).is_none_or(|p| p.session != session) {
            return false;
        }
        inner.pending.remove(request_id).is_some_and(|p| p.end.send(End::Answer(approved, "ws".into())).is_ok())
    }
    /// Settles an Assistant endpoint card answered outside browser WS (Telegram, Assistant card, etc.).
    /// A card carrying `reviewInPpm` (e.g. a script schedule) can only be allowed in PPM (`by == "ws"`),
    /// never from Telegram or another channel; Deny is still accepted and leaves nothing created.
    pub(crate) fn settle_from_server(&self, session: &str, request_id: &str, approved: bool, by: &str) -> bool {
        let mut inner = self.0.lock().unwrap();
        let Some(p) = inner.pending.get(request_id) else {
            return false;
        };
        if p.session != session {
            return false;
        }
        if approved && p.review_in_ppm && by != "ws" {
            return false;
        }
        inner.pending.remove(request_id).is_some_and(|p| p.end.send(End::Answer(approved, by.to_owned())).is_ok())
    }
    /// Ends every request waiting in a session unanswered (the turn ended, or the user typed instead); how many ended.
    pub(crate) fn withdraw_session(&self, session: &str, message: &str) -> usize {
        let mut inner = self.0.lock().unwrap();
        let ids: Vec<String> = inner.pending.iter().filter(|(_, p)| p.session == session).map(|(id, _)| id.clone()).collect();
        ids.iter().filter_map(|id| inner.pending.remove(id)).filter_map(|p| p.end.send(End::Withdrawn(message.into())).ok()).count()
    }
    #[cfg(test)]
    pub(crate) fn pending_for(&self, session: &str) -> usize {
        self.0.lock().unwrap().pending.values().filter(|p| p.session == session).count()
    }
    #[cfg(test)]
    pub(crate) fn pending_ids(&self, session: &str) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .pending
            .iter()
            .filter(|(_, p)| p.session == session)
            .map(|(id, _)| id.clone())
            .collect()
    }
}

/// Takes the card away again however the request ended.
struct Card<'a> {
    server: &'a Server,
    project: &'a str,
    session: &'a str,
    id: String,
    answer: Option<&'static str>,
}
impl Drop for Card<'_> {
    fn drop(&mut self) {
        self.server.assistant_approvals.forget(&self.id);
        self.server.chats.clear_card(self.project, self.session, &self.id, self.answer);
    }
}

/// Checks whether Full mode lets `action` run without a card for Assistant session `session`,
/// and records the `assistant_auto_approved` trace event when it does (`assistant-full-mode-live.ts`).
pub(crate) async fn try_full_mode(
    s: &Server,
    session: &str,
    origin: Option<TurnOrigin>,
    action: &FullModeAction<'_>,
) -> bool {
    let canon = s.chats.assistant_canonical(session);
    let sid = session.to_owned();
    let canon_db = canon.clone();
    let (full, uncapped, db_writable, provider) = api::db(s.clone(), move |db| {
        let settings = super::settings::current(db).unwrap_or(Value::Null);
        let full = super::save_listeners::full_mode(&settings);
        let uncapped = super::full_mode_options::on(&settings, super::full_mode_options::UNCAPPED);
        let writable = db_write_connections(&settings);
        let provider: Option<String> = db
            .query_row(
                "SELECT a.provider FROM assistant_sessions a LEFT JOIN codex_sessions c ON c.id=a.id WHERE a.id IN (?1,?2) OR c.thread_id IN (?1,?2)",
                rusqlite::params![sid, canon_db],
                |r| r.get(0),
            )
            .optional()?;
        Ok((full, uncapped, writable, provider))
    })
    .await
    .unwrap_or_default();
    if s.full_mode.verdict_with(&canon, full, origin, action, &db_writable, crate::notifications::now_ms(), uncapped) == FullVerdict::Run {
        let origin_str = origin.map_or("ws", TurnOrigin::channel);
        crate::session_trace::record_server_event(
            s,
            &canon,
            None,
            "server",
            origin_str,
            provider.as_deref().or(Some("claude")),
            "assistant_auto_approved",
            &json!({"type": "assistant_auto_approved", "tool": action.tool, "input": action.input, "mode": "full"}),
        );
        return true;
    }
    false
}

/// Asks the session's user; resolves once they answer or the request ends without an answer. In a turn PPM started on
/// its own it asks nobody and refuses (checked when the tool asks, so a message the user types into that turn makes it
/// theirs again); in Full mode a card PPM may answer itself is approved without being shown, after that check.
///
/// First of all, a paper the session presented this turn (`paper_use`) that stands for exactly this call is spent and
/// the call runs: see [`request_with_paper`].
pub(crate) async fn request(s: &Server, project: &str, session: &str, ask: Ask) -> Verdict {
    request_with_paper(s, project, session, ask).await.0
}

/// [`request`], saying which signed paper answered it when one did (`Approved { auto: true }` then). A paper is
/// checked before the refusal a turn PPM opened on its own gets and before Full mode, since standing in for the user's
/// card in such a turn is what it is for; `papers::gate::spend_for` answers None for every call no paper may allow,
/// so every other tool asks exactly as before.
pub(crate) async fn request_with_paper(s: &Server, project: &str, session: &str, ask: Ask) -> (Verdict, Option<crate::papers::gate::Spent>) {
    if let Some(spent) = crate::papers::gate::spend_for(s, session, ask.tool, &ask.input).await {
        return (Verdict::Approved { auto: true }, Some(spent));
    }
    // A paper the chat held and did not use here says in its book what stopped the call (found before asking: the
    // turn may end while the card waits).
    let held = crate::papers::gate::held_for_refusal(s, session, ask.tool).map(|held| (held, ask.tool, ask.input.clone()));
    let verdict = ask_user(s, project, session, ask).await.0;
    if let (Some((held, tool, input)), Verdict::Denied(why) | Verdict::Timeout(why) | Verdict::Withdrawn(why) | Verdict::Unavailable(why)) = (held, &verdict) {
        crate::papers::gate::record_refusal(s, held, tool, &input, &format!("{}: {why}", verdict.outcome())).await;
    }
    (verdict, None)
}

/// Asks the user and never takes a paper: the verdict, and the channel the answer came by when a device answered
/// (`ws`, `telegram`, `assistant_card`…). Signing a paper uses it, so only the user's own press signs one.
pub(crate) async fn request_answered_by(s: &Server, project: &str, session: &str, ask: Ask) -> (Verdict, Option<String>) {
    ask_user(s, project, session, ask).await
}

async fn ask_user(s: &Server, project: &str, session: &str, mut ask: Ask) -> (Verdict, Option<String>) {
    let origin = s.chats.turn_origin(project, session);
    if origin.is_some_and(TurnOrigin::is_unattended) {
        return (Verdict::Unavailable(UNATTENDED_REFUSAL.into()), None);
    }
    let action = FullModeAction {
        tool: ask.tool,
        input: &ask.input,
        connection_id: ask.connection_id,
        touches_private: ask.touches_private,
        always_ask: ask.always_ask.as_deref(),
    };
    if try_full_mode(s, session, origin, &action).await {
        return (Verdict::Approved { auto: true }, None);
    }
    // A script schedule is allowed only in PPM, unless the user chose to allow them from Telegram too
    // (`full_mode_options::TELEGRAM_SCRIPTS`, off by default): then its card is an ordinary one, whole summary included.
    if ask.summary.get("reviewInPpm").is_some() && super::full_mode_options::on_now(s, super::full_mode_options::TELEGRAM_SCRIPTS).await {
        if let Some(summary) = ask.summary.as_object_mut() {
            summary.remove("reviewInPpm");
        }
    }
    let review_in_ppm = ask.summary["reviewInPpm"].as_str().is_some_and(|r| !r.is_empty());
    let (id, mut rx) = match s.assistant_approvals.admit(session, review_in_ppm, crate::notifications::now_ms()) {
        Ok(admitted) => admitted,
        Err(refusal) => return (refusal, None),
    };
    let mut card = Card { server: s, project, session, id: id.clone(), answer: None };
    let event = json!({"type":"approval_request","requestId":id,"tool":ask.tool,"input":ask.input,"summary":ask.summary,"origin":"endpoint"});
    // A card queued behind another one waits there without any limit: it is the earlier card the user has not answered yet.
    loop {
        match s.chats.try_offer_card(project, session, event.clone()) {
            Offer::Shown => break,
            Offer::NoChat => return (Verdict::Unavailable(NO_DEVICE.into()), None),
            Offer::Busy => {
                tokio::select! {
                    ended = &mut rx => return finish(&mut card, ended),
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                }
            }
        }
    }
    let window = timeout_ms(std::env::var(TIMEOUT_ENV).ok().as_deref());
    match window {
        None => {
            let ended = rx.await;
            finish(&mut card, ended)
        }
        Some(ms) => match tokio::time::timeout(Duration::from_millis(ms), &mut rx).await {
            Ok(ended) => finish(&mut card, ended),
            Err(_) => (Verdict::Timeout(format!("The user did not answer within {}. Nothing was done; do not ask again unless the user asks.", minutes_or_seconds(ms))), None),
        },
    }
}

/// The verdict, and the channel a device's answer came by.
fn finish(card: &mut Card, ended: Result<End, oneshot::error::RecvError>) -> (Verdict, Option<String>) {
    match ended {
        Ok(End::Answer(true, by)) => {
            card.answer = Some("allow_once");
            (Verdict::Approved { auto: false }, Some(by))
        }
        Ok(End::Answer(false, by)) => {
            card.answer = Some("deny");
            (Verdict::Denied(DENIED.into()), Some(by))
        }
        Ok(End::Withdrawn(message)) => (Verdict::Withdrawn(message), None),
        Err(_) => (Verdict::Withdrawn(WITHDRAWN_CALL.into()), None),
    }
}

/// The message a withdrawn request carries when the user typed in the chat instead.
pub(crate) const TYPED_INSTEAD: &str = "The user wrote in the chat instead of answering, so the request was withdrawn. Nothing was done.";
/// …and when the turn ended or was stopped.
pub(crate) const TURN_ENDED: &str = "The turn ended before the user answered, so the request was withdrawn. Nothing was done.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limit_is_taken_only_from_a_sane_environment_value() {
        assert_eq!(timeout_ms(None), None);
        assert_eq!(timeout_ms(Some("")), None);
        assert_eq!(timeout_ms(Some("99")), None);
        assert_eq!(timeout_ms(Some("100")), Some(100));
        assert_eq!(timeout_ms(Some("abc")), None);
        assert_eq!(timeout_ms(Some("2147483647")), None, "held under the provider's own timeout");
        assert_eq!(timeout_ms(Some("2147483646")), Some(2_147_483_646));
        assert_eq!((minutes_or_seconds(40_000), minutes_or_seconds(1_000), minutes_or_seconds(600_000), minutes_or_seconds(60_000)), ("40 seconds".into(), "1 second".into(), "10 minutes".into(), "1 minute".into()));
    }

    #[test]
    fn the_first_answer_from_the_asking_session_wins() {
        let b = Broker::default();
        let (id, mut rx) = b.admit("s1", false, 0).unwrap();
        assert!(!b.settle("s2", &id, true), "an answer counts only from the session the card was asked in");
        assert!(!b.settle("s1", "nope", true));
        assert_eq!(b.pending_for("s1"), 1);
        assert!(b.settle("s1", &id, false));
        assert!(matches!(rx.try_recv(), Ok(End::Answer(false, by)) if by == "ws"), "a device in PPM answered");
        assert!(!b.settle("s1", &id, true), "the second answer finds nothing waiting");
        assert_eq!(b.pending_for("s1"), 0);
    }

    #[test]
    fn review_in_ppm_card_blocks_non_ws_allow_but_accepts_deny_and_ws_allow() {
        let b = Broker::default();
        let (id, mut rx) = b.admit("s1", true, 0).unwrap();
        assert!(b.has(&id));
        assert!(!b.settle_from_server("s1", &id, true, "telegram"), "Telegram cannot allow a reviewInPpm card");
        assert!(!b.settle_from_server("s1", &id, true, "assistant_card"), "assistant_card cannot allow a reviewInPpm card");
        assert!(b.has(&id), "refused remote allow keeps the card waiting in PPM");
        assert!(b.settle_from_server("s1", &id, false, "telegram"), "Telegram can still deny a reviewInPpm card");
        assert!(matches!(rx.try_recv(), Ok(End::Answer(false, by)) if by == "telegram"), "the channel travels with the answer");

        let (id2, mut rx2) = b.admit("s1", true, 1).unwrap();
        assert!(b.settle("s1", &id2, true), "PPM WS settles allow");
        assert!(matches!(rx2.try_recv(), Ok(End::Answer(true, _))));
    }

    #[test]
    fn four_wait_per_session_twenty_ask_per_minute_sixty_four_in_all() {
        let b = Broker::default();
        let mut held = vec![];
        for _ in 0..MAX_IN_FLIGHT_PER_SESSION {
            held.push(b.admit("s", false, 0).unwrap());
        }
        assert_eq!(b.admit("s", false, 0).err().unwrap(), Verdict::Unavailable(BUSY.into()));
        assert!(b.admit("t", false, 0).is_ok(), "another session is not held up");
        drop(held);

        let b = Broker::default();
        for i in 0..MAX_PER_MINUTE {
            let (id, _rx) = b.admit("s", false, i as i64).unwrap();
            b.forget(&id);
        }
        let refused = b.admit("s", false, 1000).err().unwrap();
        assert_eq!(refused.reason(), "Approval was asked 20 times in the last minute; wait before asking again. Nothing was done.");
        assert!(b.admit("s", false, MINUTE_MS + 5).is_ok(), "the minute rolls");

        let b = Broker::default();
        let mut all = vec![];
        for i in 0..MAX_PENDING {
            all.push(b.admit(&format!("s{i}"), false, 0).unwrap());
        }
        assert_eq!(b.admit("another", false, 0).err().unwrap(), Verdict::Unavailable(BUSY.into()));
    }

    #[test]
    fn withdrawing_a_session_ends_only_its_requests() {
        let b = Broker::default();
        let (_, mut mine) = b.admit("s", false, 0).unwrap();
        let (_, mut other) = b.admit("t", false, 0).unwrap();
        assert_eq!(b.withdraw_session("s", TURN_ENDED), 1);
        assert!(matches!(mine.try_recv(), Ok(End::Withdrawn(m)) if m == TURN_ENDED));
        assert!(other.try_recv().is_err(), "still waiting");
        assert_eq!(b.withdraw_session("s", TURN_ENDED), 0);
    }

    #[test]
    fn verdicts_name_their_outcome_for_the_agent() {
        assert_eq!(Verdict::Denied(String::new()).outcome(), "declined");
        assert_eq!(Verdict::Timeout(String::new()).outcome(), "no-answer");
        assert_eq!(Verdict::Withdrawn(String::new()).outcome(), "withdrawn");
        assert_eq!(Verdict::Unavailable("x".into()).reason(), "x");
    }
}
