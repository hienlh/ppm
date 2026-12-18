//! Guards for PPM Assistant → manager chat messages (`assistant-send-guards.ts`,
//! `assistant-send-guards-live.ts`, and `budgetEventCard` in `assistant-event-cards.ts`):
//!
//! - Duplicate-body drop (1 hour per Assistant/manager pair, attended or unattended).
//! - Secret check (`secret_guard`, by the shape of a value, never by the words that name one): attended shows a
//!   card; unattended is refused outright, naming what was suspected, where, and a masked excerpt.
//! - Unattended quiet hours, rolling hourly (6) / daily (20) budgets, per-pair limit, and a
//!   persisted pause (`assistant_budget_state` settings row) lifted only when the user writes.
//!   The budgets apply unless the Assistant setting `unattended_budget` is switched off (`budget_enforced`): off,
//!   nothing below the quiet-hours check counts, refuses or pauses a send, and a pause left in the row is ignored.
//!   A send in a turn that carries news from the very manager it writes to (restart news resuming that
//!   project's cut-off chats, or that manager's own report or late reply) answers that manager, so it is
//!   neither counted nor refused nor paused by the budgets (`budget_exempt`). Quiet hours are a separate check that
//!   is unchanged: an urgent restart send for the matching project already passes them (`quiet_now`), anything else
//!   they hold is still held, exempt or not.
//! - RAII claims (`BodyClaim` and `BudgetClaim`) release automatically on any refusal or failed
//!   delivery unless `.keep()` is called after delivery succeeds.
use super::secret_guard::{find_secrets, SecretFinding};
use crate::{
    api,
    assistant::{
        card_store,
        quiet_hours::{in_quiet, Quiet},
        manager_signals::LATE_REPLY_SOURCE_NAME,
        restart_news::RESTART_SOURCE_NAME,
        startup::CARD_WAKE_SOURCE_NAME,
        wake::WakeItem,
    },
    notifications, Server,
};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

pub(crate) const BUDGET_STATE_ROW: &str = "assistant_budget_state";
pub(crate) const UNATTENDED_SENDS_PER_HOUR: usize = 6;
pub(crate) const UNATTENDED_SENDS_PER_DAY: usize = 20;
/// Whether the unattended-send budget (hour, day and per-pair counts, and the pause they cause) applies when the
/// Assistant setting `unattended_budget` says nothing: it does. Switching the setting off lets every send past the
/// budget (`reserve_unattended`), whether or not the Assistant was paused before, and no budget card is filed any
/// more; quiet hours, the duplicate check and the secret check are separate guards.
pub(crate) const UNATTENDED_BUDGET_DEFAULT_ON: bool = true;

/// The Assistant settings' `unattended_budget` switch, [`UNATTENDED_BUDGET_DEFAULT_ON`] when it is absent or not a
/// boolean.
pub(crate) fn budget_enforced(assistant_settings: &Value) -> bool {
    assistant_settings["unattended_budget"].as_bool().unwrap_or(UNATTENDED_BUDGET_DEFAULT_ON)
}
pub(crate) const DUPLICATE_WINDOW_MS: i64 = 60 * 60_000;
const HOUR_MS: i64 = 60 * 60_000;
const DAY_MS: i64 = 24 * HOUR_MS;

pub(crate) const QUIET_HOURS_REFUSAL: &str = "Quiet hours: nothing PPM started on its own may reach a manager chat now, so nothing was sent. Report to the user instead; they read it when quiet hours end.";
pub(crate) const PAUSED_REFUSAL: &str = "Refused: PPM Assistant has paused messaging manager chats on its own until the user replies. Tell the user what you wanted to ask.";
pub(crate) const DUPLICATE_REFUSAL: &str = "Already sent: the same message went to this manager chat within the last hour, so it was not sent again.";
pub(crate) const UNATTENDED_MANAGERS_ONLY: &str = "Refused without asking the user: PPM started this turn on its own to report news, so nothing that changes data or needs approval runs in it. Tell the user what you would do and let them ask for it. In such a turn you may only ask a project's manager chat for status.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BudgetHit {
    Hour,
    Day,
    Pair,
}

impl BudgetHit {
    fn refusal_phrase(self) -> &'static str {
        match self {
            Self::Hour => "its 6 messages an hour",
            Self::Day => "its 20 messages a day",
            Self::Pair => "the limit of messages to one manager chat",
        }
    }
    fn card_reason(self) -> &'static str {
        match self {
            Self::Hour => "it used its hourly allowance of messages it sends on its own",
            Self::Day => "it used its daily allowance of messages it sends on its own",
            Self::Pair => "it sent one manager chat as many messages on its own as allowed",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ReserveError {
    pub(crate) reason: Option<BudgetHit>,
    pub(crate) message: String,
    pub(crate) paused_now: bool,
}

/// The values in `raw` that look like secrets (`secret_guard`). `ppm_wrote` is text PPM itself put in front of the
/// Assistant (restart news): a name-and-value stretch quoted from it is not a finding, but a value shaped like a
/// key or token is one wherever it came from, and so is anything that hides behind a quoted stretch.
pub(crate) fn secret_findings(raw: &str, ppm_wrote: &[String]) -> Vec<SecretFinding> {
    let text: String = raw.chars().filter(|c| !matches!(c, '\u{1}'..='\u{3}')).collect();
    let found = find_secrets(&text);
    if found.is_empty() || ppm_wrote.is_empty() {
        return found;
    }
    let quoted = |f: &SecretFinding| f.named && ppm_wrote.iter().any(|p| p.contains(&f.raw));
    if found.iter().any(|f| !quoted(f)) {
        return found.into_iter().filter(|f| !quoted(f)).collect();
    }
    let mut rest = text;
    for f in &found {
        rest = rest.replace(&f.raw, " ");
    }
    find_secrets(&rest)
}

pub(crate) fn looks_like_secret(raw: &str, ppm_wrote: &[String]) -> bool {
    !secret_findings(raw, ppm_wrote).is_empty()
}

fn pair_key(assistant: &str, manager: &str) -> String {
    format!("{assistant} {manager}")
}

fn hash_body(text: &str) -> [u8; 32] {
    Sha256::digest(text.trim().as_bytes()).into()
}

fn system_now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;
type PersistFn = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Default)]
struct State {
    loaded: bool,
    sends: HashMap<String, Vec<i64>>,
    paused: HashSet<String>,
    pairs: HashMap<String, usize>,
    recent: HashMap<String, Vec<([u8; 32], i64)>>,
}

impl State {
    fn load_json(&mut self, raw: Option<&str>) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        let Some(raw) = raw else { return };
        let Ok(v) = serde_json::from_str::<Value>(raw) else { return };
        if v["version"].as_i64() != Some(1) {
            return;
        }
        if let Some(obj) = v["sends"].as_object() {
            for (id, list) in obj {
                if let Some(arr) = list.as_array() {
                    let times: Vec<i64> = arr.iter().filter_map(Value::as_i64).collect();
                    if !times.is_empty() {
                        self.sends.insert(id.clone(), times);
                    }
                }
            }
        }
        if let Some(arr) = v["paused"].as_array() {
            for id in arr.iter().filter_map(Value::as_str) {
                self.paused.insert(id.to_owned());
            }
        }
        if let Some(obj) = v["pairs"].as_object() {
            for (key, n) in obj {
                if let Some(n) = n.as_u64().filter(|&n| n > 0) {
                    self.pairs.insert(key.clone(), n as usize);
                }
            }
        }
    }

    fn serialize(&self, now: i64) -> String {
        let mut sends = serde_json::Map::new();
        for (id, list) in &self.sends {
            let kept: Vec<Value> = list
                .iter()
                .copied()
                .filter(|&t| now - t < DAY_MS)
                .map(Value::from)
                .collect();
            if !kept.is_empty() {
                sends.insert(id.clone(), Value::Array(kept));
            }
        }
        let mut pairs = serde_json::Map::new();
        for (key, &n) in &self.pairs {
            if n > 0 {
                pairs.insert(key.clone(), Value::from(n as u64));
            }
        }
        let mut paused: Vec<&String> = self.paused.iter().collect();
        paused.sort();
        json!({
            "version": 1,
            "sends": sends,
            "paused": paused,
            "pairs": pairs,
        })
        .to_string()
    }
}

/// What one unattended send is checked against: quiet hours, whether it answers the manager's own news (exempt), and
/// whether the budget is enforced at all (the `unattended_budget` setting; a field so tests can run both settings).
#[derive(Clone, Copy)]
struct Gate {
    quiet: bool,
    exempt: bool,
    enforced: bool,
}

#[cfg(test)]
impl Gate {
    /// A send under the enforced budget.
    fn new(quiet: bool, exempt: bool) -> Self {
        Self { quiet, exempt, enforced: true }
    }
}

#[derive(Clone)]
pub(crate) struct AssistantSendGuards {
    state: Arc<Mutex<State>>,
    clock: Clock,
}

impl Default for AssistantSendGuards {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(State::default())),
            clock: Arc::new(system_now_ms),
        }
    }
}

pub(crate) struct BodyClaim {
    state: Arc<Mutex<State>>,
    key: String,
    hash: [u8; 32],
    at: i64,
    kept: bool,
}

impl BodyClaim {
    pub(crate) fn keep(mut self) {
        self.kept = true;
    }
}

impl Drop for BodyClaim {
    fn drop(&mut self) {
        if self.kept {
            return;
        }
        let mut st = self.state.lock().unwrap();
        if let Some(list) = st.recent.get_mut(&self.key) {
            if let Some(pos) = list.iter().rposition(|(h, t)| *h == self.hash && *t == self.at) {
                list.remove(pos);
            }
            if list.is_empty() {
                st.recent.remove(&self.key);
            }
        }
    }
}

pub(crate) struct BudgetClaim {
    state: Arc<Mutex<State>>,
    clock: Clock,
    assistant: String,
    pair: String,
    at: i64,
    persist: PersistFn,
    kept: bool,
}

impl BudgetClaim {
    pub(crate) fn keep(mut self) {
        self.kept = true;
    }
}

impl Drop for BudgetClaim {
    fn drop(&mut self) {
        if self.kept {
            return;
        }
        // Hold the state lock across durable persistence so rollback never overwrites a newer mutation.
        let mut st = self.state.lock().unwrap();
        if let Some(list) = st.sends.get_mut(&self.assistant) {
            if let Some(pos) = list.iter().rposition(|&t| t == self.at) {
                list.remove(pos);
            }
        }
        if let Some(n) = st.pairs.get_mut(&self.pair) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                st.pairs.remove(&self.pair);
            }
        }
        let serialized = st.serialize((self.clock)());
        (self.persist)(&serialized);
    }
}

fn read_budget_row(s: &Server) -> Option<String> {
    let db = crate::storage::open_known(&s.home, Some(s.db_id)).ok()?;
    db.query_row("SELECT value FROM settings WHERE key=?1", [BUDGET_STATE_ROW], |r| r.get(0))
        .optional()
        .ok()
        .flatten()
}

fn write_budget_row(s: &Server, json_text: &str) {
    if let Ok(db) = crate::storage::open_known(&s.home, Some(s.db_id)) {
        let _ = db.execute(
            "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [BUDGET_STATE_ROW, json_text],
        );
    }
}

fn persist_for(s: &Server) -> PersistFn {
    let server = s.clone();
    Arc::new(move |json_text: &str| write_budget_row(&server, json_text))
}

fn carrying_urgent_restart_in_items(
    items: &[crate::assistant::wake::WakeItem],
    manager_project: &str,
) -> bool {
    items.iter().any(|item| item.urgent)
        && !crate::assistant::restart_news::restart_chats_carried(items, manager_project).is_empty()
}

fn carrying_urgent_restart_for_project(assistant: &str, manager_project: &str) -> bool {
    let Some(started) = crate::assistant::startup::started() else { return false };
    let items = started.queue.carried_items(assistant, RESTART_SOURCE_NAME);
    carrying_urgent_restart_in_items(&items, manager_project)
}

/// Whether the unattended turn that carries `restart`, `manager_news` is answering the manager of `manager_project`:
/// it carries restart news that lists chats of that project (the provenance reason `restart`), or a report card or
/// late reply that came from the very chat being written to (`is_recipient` says whether a session id, whatever alias
/// it went by, is that chat). Such a send is the manager's own conversation continuing, not the Assistant starting
/// one, so the budget does not meter it. News from an earlier manager of the same project does not count: relaying
/// it to the current one is metered like any other message.
///
/// The restart branch and the project check match by project *name* (what the news itself carries). That is
/// acceptable because project names are unique, so one name never stands for two projects at once.
pub(crate) fn budget_exempt_in_items(
    restart: &[WakeItem],
    manager_news: &[WakeItem],
    manager_project: &str,
    is_recipient: &dyn Fn(&str) -> bool,
) -> bool {
    if manager_project.is_empty() {
        return false;
    }
    !crate::assistant::restart_news::restart_chats_carried(restart, manager_project).is_empty()
        || manager_news.iter().filter_map(|item| item.news.as_ref()).any(|n| {
            n["project"] == manager_project && n["sessionId"].as_str().is_some_and(|sid| !sid.is_empty() && is_recipient(sid))
        })
}

/// [`budget_exempt_in_items`] for the wake turn `assistant` is running now, writing to the manager chat `recipient`;
/// false outside such a turn. Migrated ids are resolved through the chats (`canonical_of`), after the queue's lock is
/// released.
fn budget_exempt(s: &Server, assistant: &str, manager_project: &str, recipient: &str) -> bool {
    let Some(started) = crate::assistant::startup::started() else { return false };
    let restart = started.queue.carried_items(assistant, RESTART_SOURCE_NAME);
    let mut news = started.queue.carried_items(assistant, CARD_WAKE_SOURCE_NAME);
    news.extend(started.queue.carried_items(assistant, LATE_REPLY_SOURCE_NAME));
    // A message the manager wrote to the Assistant (`message_assistant`) is answered the same way as its report.
    news.extend(started.queue.carried_items(assistant, crate::ai_messages::wake_source::SOURCE_NAME));
    let target = s.chats.canonical_of(recipient);
    budget_exempt_in_items(&restart, &news, manager_project, &|id| s.chats.canonical_of(id) == target)
}

/// Whether quiet hours currently hold an unattended message from `assistant` to a manager of `manager_project`.
/// Fails closed (`true`) if settings cannot be read, matching TS `assistant-send-guards.ts`.
pub(crate) fn quiet_now(s: &Server, assistant: &str, manager_project: &str, now_ms: i64) -> bool {
    if carrying_urgent_restart_for_project(assistant, manager_project) {
        return false;
    }
    let Ok(db) = crate::storage::open_known(&s.home, Some(s.db_id)) else {
        return true;
    };
    let settings = notifications::read(&db, "assistant").unwrap_or(Value::Null);
    let quiet = Quiet::from_settings(&settings);
    in_quiet(now_ms, &quiet, settings["timezone"].as_str())
}

/// The budget switch as stored now. A database that cannot be opened counts as on: a limit is not lifted by a failure.
fn budget_setting_on(s: &Server) -> bool {
    let Ok(db) = crate::storage::open_known(&s.home, Some(s.db_id)) else {
        return UNATTENDED_BUDGET_DEFAULT_ON;
    };
    budget_enforced(&notifications::read(&db, "assistant").unwrap_or(Value::Null))
}

impl AssistantSendGuards {
    #[cfg(test)]
    pub(crate) fn with_clock(clock: Clock) -> Self {
        Self {
            state: Arc::new(Mutex::new(State::default())),
            clock,
        }
    }

    pub(crate) fn claim_body(&self, assistant: &str, manager: &str, body: &str) -> Option<BodyClaim> {
        let now = (self.clock)();
        let key = pair_key(assistant, manager);
        let hash = hash_body(body);
        let mut st = self.state.lock().unwrap();
        let list = st.recent.entry(key.clone()).or_default();
        list.retain(|&(_, at)| now - at < DUPLICATE_WINDOW_MS);
        if list.iter().any(|&(h, _)| h == hash) {
            return None;
        }
        list.push((hash, now));
        Some(BodyClaim {
            state: self.state.clone(),
            key,
            hash,
            at: now,
            kept: false,
        })
    }

    /// The budget gate of one unattended send: quiet hours first (always), then nothing for an `exempt` send or
    /// when the budget is not `enforced` (`Ok(None)`: no claim, nothing counted or written, no pause consulted), else
    /// the counted reservation.
    fn reserve_gated(
        &self,
        assistant: &str,
        manager: &str,
        pair_limit: usize,
        gate: Gate,
        load: impl FnOnce() -> Option<String>,
        persist: PersistFn,
    ) -> Result<Option<BudgetClaim>, ReserveError> {
        if gate.quiet {
            return Err(ReserveError {
                reason: None,
                message: QUIET_HOURS_REFUSAL.into(),
                paused_now: false,
            });
        }
        if gate.exempt || !gate.enforced {
            return Ok(None);
        }
        self.reserve_with(assistant, manager, pair_limit, false, load, persist).map(Some)
    }

    fn reserve_with(
        &self,
        assistant: &str,
        manager: &str,
        pair_limit: usize,
        quiet: bool,
        load: impl FnOnce() -> Option<String>,
        persist: PersistFn,
    ) -> Result<BudgetClaim, ReserveError> {
        if quiet {
            return Err(ReserveError {
                reason: None,
                message: QUIET_HOURS_REFUSAL.into(),
                paused_now: false,
            });
        }
        let now = (self.clock)();
        let key = pair_key(assistant, manager);
        // Keep the state lock held across `persist` so durable writes strictly follow mutation order.
        let mut st = self.state.lock().unwrap();
        if !st.loaded {
            let raw = load();
            st.load_json(raw.as_deref());
        }
        let (in_hour, in_day) = {
            let list = st.sends.entry(assistant.to_owned()).or_default();
            list.retain(|&t| now - t < DAY_MS);
            (list.iter().filter(|&&t| now - t < HOUR_MS).count(), list.len())
        };
        if st.paused.contains(assistant) {
            return Err(ReserveError {
                reason: None,
                message: PAUSED_REFUSAL.into(),
                paused_now: false,
            });
        }
        let in_pair = st.pairs.get(&key).copied().unwrap_or(0);
        let hit = if in_hour >= UNATTENDED_SENDS_PER_HOUR {
            Some(BudgetHit::Hour)
        } else if in_day >= UNATTENDED_SENDS_PER_DAY {
            Some(BudgetHit::Day)
        } else if in_pair >= pair_limit {
            Some(BudgetHit::Pair)
        } else {
            None
        };
        let (result, serialized) = if let Some(reason) = hit {
            st.paused.insert(assistant.to_owned());
            let serialized = st.serialize(now);
            (
                Err(ReserveError {
                    reason: Some(reason),
                    message: format!(
                        "Refused: PPM Assistant has used {} on its own and is paused until the user replies. Tell the user what you wanted to ask.",
                        reason.refusal_phrase()
                    ),
                    paused_now: true,
                }),
                serialized,
            )
        } else {
            st.sends.entry(assistant.to_owned()).or_default().push(now);
            *st.pairs.entry(key.clone()).or_insert(0) += 1;
            let serialized = st.serialize(now);
            (
                Ok(BudgetClaim {
                    state: self.state.clone(),
                    clock: self.clock.clone(),
                    assistant: assistant.to_owned(),
                    pair: key,
                    at: now,
                    persist: persist.clone(),
                    kept: false,
                }),
                serialized,
            )
        };
        persist(&serialized);
        result
    }

    pub(crate) fn reserve_unattended(
        &self,
        s: &Server,
        assistant: &str,
        manager: &str,
        manager_project: &str,
        pair_limit: usize,
    ) -> Result<Option<BudgetClaim>, ReserveError> {
        let now = (self.clock)();
        let quiet = quiet_now(s, assistant, manager_project, now);
        self.reserve_gated(
            assistant,
            manager,
            pair_limit,
            Gate {
                quiet,
                exempt: budget_exempt(s, assistant, manager_project, manager),
                enforced: budget_setting_on(s),
            },
            || read_budget_row(s),
            persist_for(s),
        )
    }

    fn user_wrote_with(
        &self,
        session_ids: &[&str],
        load: impl FnOnce() -> Option<String>,
        persist: PersistFn,
    ) -> Vec<String> {
        let now = (self.clock)();
        // Keep the state lock held across `persist` so a resume cannot be overwritten by an older snapshot.
        let mut st = self.state.lock().unwrap();
        if !st.loaded {
            let raw = load();
            st.load_json(raw.as_deref());
        }
        let mut changed = false;
        let before_pairs = st.pairs.len();
        st.pairs.retain(|k, _| !k.split(' ').any(|part| session_ids.contains(&part)));
        if st.pairs.len() != before_pairs {
            changed = true;
        }
        let mut resumed = Vec::new();
        for &id in session_ids {
            if st.paused.remove(id) {
                resumed.push(id.to_owned());
                changed = true;
            }
        }
        if changed {
            let json_text = st.serialize(now);
            persist(&json_text);
        }
        resumed
    }

    /// Called synchronously when the user sends a WS or Telegram message in an Assistant chat:
    /// resets pair counts and lifts any pause immediately in memory & DB, and resolves open budget cards.
    pub(crate) fn user_wrote(&self, s: &Server, session_ids: &[&str]) {
        let resumed = self.user_wrote_with(session_ids, || read_budget_row(s), persist_for(s));
        if resumed.is_empty() {
            return;
        }
        let server = s.clone();
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                resolve_budget_cards(&server, &resumed).await;
            });
        }
    }
}

/// Creates and announces an open `budget` card when an unattended send hits a budget limit
/// (matching TS `budgetEventCard` in `assistant-event-cards.ts`).
pub(crate) async fn record_budget_card(s: &Server, session_id: &str, reason: BudgetHit) {
    let sid = session_id.to_owned();
    let now = system_now_ms();
    let body = format!(
        "It stopped because {}. It will message them again after you next write to it.",
        reason.card_reason()
    );
    let created = api::db(s.clone(), move |db| {
        let existing: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM assistant_cards WHERE kind='budget' AND status='open' AND json_extract(payload_json,'$.assistantSessionId')=?1)",
            [&sid],
            |r| r.get(0),
        )?;
        if existing {
            return Ok(None);
        }
        let id = uuid::Uuid::new_v4().to_string();
        let payload = json!({"assistantSessionId": sid}).to_string();
        db.execute(
            "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,outbound,created_at,updated_at) VALUES(?1,'budget',NULL,NULL,'PPM Assistant paused messaging manager chats',?2,?3,'open','pending',?4,?4)",
            params![id, body, payload, now],
        )?;
        Ok(card_store::read(db, &id)?)
    })
    .await;
    if let Ok(Some(card)) = created {
        card_store::announce(s, &card, true, "created").await;
    }
}

async fn resolve_budget_cards(s: &Server, session_ids: &[String]) {
    let ids = session_ids.to_vec();
    let now = system_now_ms();
    let answer = json!({"by":"user","channel":"ppm","at":now,"note":"Resumed when you wrote"});
    let resolved = api::db(s.clone(), move |db| {
        let mut out = Vec::new();
        for sid in &ids {
            let mut stmt = db.prepare(
                "SELECT id FROM assistant_cards WHERE kind='budget' AND status='open' AND json_extract(payload_json,'$.assistantSessionId')=?1",
            )?;
            let card_ids: Vec<String> = stmt
                .query_map([sid], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            drop(stmt);
            for cid in card_ids {
                let moved = card_store::cas(db, &cid, "open", "resolved", Some(&answer), now)?;
                if moved.ok {
                    if let Some(card) = moved.card {
                        out.push((card, moved.waiting_moved));
                    }
                }
            }
        }
        Ok(out)
    })
    .await;
    if let Ok(cards) = resolved {
        for (card, waiting_moved) in cards {
            card_store::announce(s, &card, waiting_moved, "changed").await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering};

    fn fake_clock(start: i64) -> (Arc<AtomicI64>, Clock) {
        let cell = Arc::new(AtomicI64::new(start));
        let c = cell.clone();
        (cell, Arc::new(move || c.load(Ordering::SeqCst)))
    }

    fn store() -> (Arc<Mutex<Option<String>>>, PersistFn) {
        let cell: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let c = cell.clone();
        (cell, Arc::new(move |s: &str| *c.lock().unwrap() = Some(s.to_owned())))
    }

    /// The budget is on for an install that never said anything and for a value that is not a switch; the stored
    /// Assistant setting is what turns it off, and what the sends are gated on.
    #[test]
    fn the_budget_is_on_unless_the_assistant_setting_switches_it_off() {
        assert!(UNATTENDED_BUDGET_DEFAULT_ON);
        for unset in [Value::Null, json!({}), json!({"unattended_budget": null}), json!({"unattended_budget": "off"}), json!({"unattended_budget": 0})] {
            assert!(budget_enforced(&unset), "{unset}");
        }
        assert!(budget_enforced(&json!({"unattended_budget": true})));
        assert!(!budget_enforced(&json!({"unattended_budget": false})));

        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        assert!(budget_setting_on(&server), "a database with no Assistant row: on");
        let put = |value: Value| {
            let db = server._db_anchor.lock().unwrap();
            db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('assistant',?1)", [value.to_string()]).unwrap();
        };
        put(json!({"instructions": "x"}));
        assert!(budget_setting_on(&server), "a row that does not name it: on");
        put(json!({"unattended_budget": false}));
        assert!(!budget_setting_on(&server), "the user's own choice, stored: off");
        put(json!({"unattended_budget": true}));
        assert!(budget_setting_on(&server));
    }

    #[test]
    fn duplicate_body_window_and_release() {
        let (t, clk) = fake_clock(1_000_000);
        let g = AssistantSendGuards::with_clock(clk);
        {
            let claim = g.claim_body("a1", "m1", "  status check  ").expect("first claim");
            assert!(g.claim_body("a1", "m1", "status check").is_none());
            // Drop without keep releases immediately.
            drop(claim);
        }
        let kept = g.claim_body("a1", "m1", "status check").expect("reclaimed after drop");
        kept.keep();
        assert!(g.claim_body("a1", "m1", "status check").is_none());
        t.fetch_add(DUPLICATE_WINDOW_MS, Ordering::SeqCst);
        g.claim_body("a1", "m1", "status check").expect("expired after 1h").keep();
    }

    #[test]
    fn quiet_hours_holds_without_pausing_or_spending_budget() {
        let (_, clk) = fake_clock(1_000_000);
        let (saved, persist) = store();
        let g = AssistantSendGuards::with_clock(clk);
        let err = g
            .reserve_with("a1", "m1", 2, true, || None, persist.clone())
            .err()
            .unwrap();
        assert_eq!(err.message, QUIET_HOURS_REFUSAL);
        assert!(!err.paused_now);
        assert!(saved.lock().unwrap().is_none());
        // Once quiet hours end, full pair budget is still intact.
        g.reserve_with("a1", "m1", 2, false, || None, persist.clone()).unwrap().keep();
        g.reserve_with("a1", "m1", 2, false, || None, persist).unwrap().keep();
    }

    #[test]
    fn pair_limit_pauses_persists_and_user_wrote_resumes_keeping_hour_counts() {
        let (t, clk) = fake_clock(10_000_000);
        let (saved, persist) = store();
        let g = AssistantSendGuards::with_clock(clk.clone());
        // Reserve 2 (pair limit 2), rollback one, then spend both.
        let rolled = g.reserve_with("a1", "m1", 2, false, || None, persist.clone()).unwrap();
        drop(rolled);
        g.reserve_with("a1", "m1", 2, false, || None, persist.clone()).unwrap().keep();
        g.reserve_with("a1", "m1", 2, false, || None, persist.clone()).unwrap().keep();
        let hit = g.reserve_with("a1", "m1", 2, false, || None, persist.clone()).err().unwrap();
        assert_eq!(hit.reason, Some(BudgetHit::Pair));
        assert!(hit.paused_now);
        assert!(hit.message.contains("the limit of messages to one manager chat"));
        // Subsequent send gets PAUSED_REFUSAL.
        let again = g.reserve_with("a1", "m1", 2, false, || None, persist.clone()).err().unwrap();
        assert_eq!(again.message, PAUSED_REFUSAL);
        assert!(!again.paused_now);
        // Reloaded instance remembers pause & pair counts across restart.
        let reloaded = AssistantSendGuards::with_clock(clk);
        let persisted = saved.lock().unwrap().clone();
        let after_restart = reloaded
            .reserve_with("a1", "m1", 2, false, || persisted.clone(), persist.clone())
            .err()
            .unwrap();
        assert_eq!(after_restart.message, PAUSED_REFUSAL);
        // User writes: lifts pause and resets pair count, but keeps the 2 hourly sends!
        let resumed = reloaded.user_wrote_with(&["a1"], || None, persist.clone());
        assert_eq!(resumed, vec!["a1".to_owned()]);
        // Now 4 more sends reach UNATTENDED_SENDS_PER_HOUR (2 + 4 = 6); the 7th pauses on Hour!
        for _ in 0..4 {
            t.fetch_add(1_000, Ordering::SeqCst);
            reloaded.reserve_with("a1", "m1", 10, false, || None, persist.clone()).unwrap().keep();
        }
        let hour_hit = reloaded.reserve_with("a1", "m1", 10, false, || None, persist.clone()).err().unwrap();
        assert_eq!(hour_hit.reason, Some(BudgetHit::Hour));
        assert!(hour_hit.paused_now);
        assert!(hour_hit.message.contains("its 6 messages an hour"));
    }

    #[test]
    fn daily_limit_pauses_at_twenty() {
        let (t, clk) = fake_clock(100_000_000);
        let (_, persist) = store();
        let g = AssistantSendGuards::with_clock(clk);
        for i in 0..UNATTENDED_SENDS_PER_DAY {
            if i > 0 && i % UNATTENDED_SENDS_PER_HOUR == 0 {
                t.fetch_add(HOUR_MS + 1_000, Ordering::SeqCst);
            }
            g.reserve_with("a1", "m1", 50, false, || None, persist.clone()).unwrap().keep();
        }
        t.fetch_add(HOUR_MS + 1_000, Ordering::SeqCst);
        let day_hit = g.reserve_with("a1", "m1", 50, false, || None, persist).err().unwrap();
        assert_eq!(day_hit.reason, Some(BudgetHit::Day));
        assert!(day_hit.paused_now);
        assert!(day_hit.message.contains("its 20 messages a day"));
    }

    fn restart_item(project: &str) -> WakeItem {
        WakeItem {
            key: "restart:1".into(),
            at: 1,
            urgent: true,
            cap_exempt: true,
            watch: None,
            news: Some(json!({"kind":"restart","restart":{"restarts":[],"chats":[
                {"sessionId":"cut-1","projectName":project,"title":"Cut"}
            ],"backgroundChats":[]}})),
        }
    }

    fn news_item(kind: &str, project: &str, session: &str) -> WakeItem {
        WakeItem {
            key: format!("{kind}-{project}-{session}"),
            at: 1,
            urgent: false,
            cap_exempt: false,
            watch: None,
            news: Some(json!({"kind":kind,"project":project,"sessionId":session,"at":1})),
        }
    }

    fn spend_daily_limit(g: &AssistantSendGuards, t: &Arc<AtomicI64>, persist: &PersistFn) {
        for i in 0..UNATTENDED_SENDS_PER_DAY {
            if i > 0 && i % UNATTENDED_SENDS_PER_HOUR == 0 {
                t.fetch_add(HOUR_MS + 1_000, Ordering::SeqCst);
            }
            g.reserve_gated("a1", "m1", 50, Gate::new(false, false), || None, persist.clone()).unwrap().unwrap().keep();
        }
    }

    #[test]
    fn exempt_send_after_twenty_others_is_not_refused_counted_or_paused() {
        let (t, clk) = fake_clock(100_000_000);
        let (saved, persist) = store();
        let g = AssistantSendGuards::with_clock(clk);
        spend_daily_limit(&g, &t, &persist);
        t.fetch_add(HOUR_MS + 1_000, Ordering::SeqCst);
        let before = saved.lock().unwrap().clone();
        for _ in 0..5 {
            let claim = g.reserve_gated("a1", "m1", 50, Gate::new(false, true), || None, persist.clone());
            assert!(matches!(claim, Ok(None)), "exempt send must pass without a claim");
        }
        assert_eq!(*saved.lock().unwrap(), before, "an exempt send writes nothing to the budget row");
        // It was not paused by them, and the 21st ordinary send still hits the daily limit and pauses.
        let hit = g.reserve_gated("a1", "m1", 50, Gate::new(false, false), || None, persist.clone()).err().unwrap();
        assert_eq!(hit.reason, Some(BudgetHit::Day));
        assert!(hit.paused_now);
    }

    #[test]
    fn exempt_send_goes_through_while_paused_but_ordinary_one_is_still_refused_until_the_user_writes() {
        let (_, clk) = fake_clock(10_000_000);
        let (_, persist) = store();
        let g = AssistantSendGuards::with_clock(clk);
        g.reserve_gated("a1", "m1", 1, Gate::new(false, false), || None, persist.clone()).unwrap().unwrap().keep();
        let hit = g.reserve_gated("a1", "m1", 1, Gate::new(false, false), || None, persist.clone()).err().unwrap();
        assert!(hit.paused_now);
        assert!(matches!(g.reserve_gated("a1", "m1", 1, Gate::new(false, true), || None, persist.clone()), Ok(None)));
        let still = g.reserve_gated("a1", "m1", 1, Gate::new(false, false), || None, persist.clone()).err().unwrap();
        assert_eq!(still.message, PAUSED_REFUSAL);
        // The user's reply clears the pause as before.
        assert_eq!(g.user_wrote_with(&["a1"], || None, persist.clone()), vec!["a1".to_owned()]);
        g.reserve_gated("a1", "m1", 1, Gate::new(false, false), || None, persist).unwrap().unwrap().keep();
    }

    #[test]
    fn quiet_hours_still_hold_an_exempt_send() {
        let (_, clk) = fake_clock(1_000_000);
        let (saved, persist) = store();
        let g = AssistantSendGuards::with_clock(clk);
        let err = g.reserve_gated("a1", "m1", 2, Gate::new(true, true), || None, persist).err().unwrap();
        assert_eq!(err.message, QUIET_HOURS_REFUSAL);
        assert!(saved.lock().unwrap().is_none());
    }

    #[test]
    fn restart_news_for_the_managers_project_exempts_only_that_manager() {
        let restart = vec![restart_item("ppm")];
        let nobody = |_: &str| false;
        assert!(budget_exempt_in_items(&restart, &[], "ppm", &nobody));
        assert!(!budget_exempt_in_items(&restart, &[], "other", &nobody));
        assert!(!budget_exempt_in_items(&restart, &[], "", &nobody));
        assert!(!budget_exempt_in_items(&[], &[], "ppm", &nobody));
    }

    #[test]
    fn a_managers_own_report_or_late_reply_exempts_the_answer_to_it() {
        let m1 = |id: &str| id == "m1";
        assert!(budget_exempt_in_items(&[], &[news_item("report", "ppm", "m1")], "ppm", &m1));
        assert!(budget_exempt_in_items(&[], &[news_item("late_reply", "ppm", "m1")], "ppm", &m1));
        // News of another project's manager, or a digest (no project, no chat), does not.
        assert!(!budget_exempt_in_items(&[], &[news_item("report", "other", "m1")], "ppm", &m1));
        assert!(!budget_exempt_in_items(&[], &[news_item("report", "", "")], "", &m1));
        assert!(!budget_exempt_in_items(&[], &[news_item("report", "", "")], "ppm", &m1));
        assert!(!budget_exempt_in_items(&[], &[news_item("report", "ppm", "")], "ppm", &|_| true));
    }

    #[test]
    fn news_from_an_earlier_manager_of_the_same_project_is_metered() {
        // M1 filed the report, the project's manager is now M2: the Assistant relaying M1's news to M2 is not an answer.
        let m2 = |id: &str| id == "m2";
        assert!(!budget_exempt_in_items(&[], &[news_item("report", "ppm", "m1")], "ppm", &m2));
        assert!(!budget_exempt_in_items(&[], &[news_item("late_reply", "ppm", "m1")], "ppm", &m2));
        assert!(budget_exempt_in_items(&[], &[news_item("report", "ppm", "m2")], "ppm", &m2));
    }

    #[test]
    fn a_migrated_alias_of_the_same_manager_is_exempt() {
        // The news names the chat by the id it had (`old-id`); the recipient goes by `m1` now, and `canon` knows both.
        let canon = |id: &str| if id == "old-id" { "m1".to_owned() } else { id.to_owned() };
        let target = canon("m1");
        let is_recipient = |id: &str| canon(id) == target;
        assert!(budget_exempt_in_items(&[], &[news_item("report", "ppm", "old-id")], "ppm", &is_recipient));
        assert!(!budget_exempt_in_items(&[], &[news_item("report", "ppm", "someone-else")], "ppm", &is_recipient));
    }

    #[test]
    fn an_exempt_send_never_reads_or_writes_the_budget_row() {
        let (_, clk) = fake_clock(1_000_000);
        let g = AssistantSendGuards::with_clock(clk);
        let persist: PersistFn = Arc::new(|_: &str| panic!("an exempt send must not persist the budget"));
        let claim = g.reserve_gated("a1", "m1", 1, Gate::new(false, true), || panic!("an exempt send must not load the budget"), persist);
        assert!(matches!(claim, Ok(None)));
    }

    #[test]
    fn ordinary_sends_are_still_metered_to_the_hourly_limit() {
        let (_, clk) = fake_clock(1_000);
        let (_, persist) = store();
        let g = AssistantSendGuards::with_clock(clk);
        for _ in 0..UNATTENDED_SENDS_PER_HOUR {
            g.reserve_gated("a1", "m1", 50, Gate::new(false, false), || None, persist.clone()).unwrap().unwrap().keep();
        }
        assert_eq!(
            g.reserve_gated("a1", "m1", 50, Gate::new(false, false), || None, persist).err().unwrap().reason,
            Some(BudgetHit::Hour)
        );
    }

    #[test]
    fn with_the_switch_off_thirty_sends_in_an_hour_all_pass_and_nothing_is_written() {
        let (t, clk) = fake_clock(1_000_000);
        let g = AssistantSendGuards::with_clock(clk);
        let off = Gate { quiet: false, exempt: false, enforced: false };
        let persist: PersistFn = Arc::new(|_: &str| panic!("with the budget off nothing may be written"));
        for i in 0..30 {
            t.fetch_add(60_000, Ordering::SeqCst);
            let sent = g.reserve_gated("a1", "m1", 1, off, || panic!("with the budget off nothing may be read"), persist.clone());
            assert!(matches!(sent, Ok(None)), "send {i} must pass without a claim, a pause or a card");
        }
    }

    #[test]
    fn with_the_switch_off_a_pause_from_before_no_longer_blocks_but_quiet_hours_still_hold() {
        let (_, clk) = fake_clock(10_000_000);
        let (saved, persist) = store();
        let g = AssistantSendGuards::with_clock(clk);
        // An earlier build paused the Assistant on its pair limit.
        g.reserve_gated("a1", "m1", 1, Gate::new(false, false), || None, persist.clone()).unwrap().unwrap().keep();
        let hit = g.reserve_gated("a1", "m1", 1, Gate::new(false, false), || None, persist.clone()).err().unwrap();
        assert!(hit.paused_now);
        let paused_row = saved.lock().unwrap().clone();
        let off = Gate { quiet: false, exempt: false, enforced: false };
        for _ in 0..5 {
            assert!(matches!(g.reserve_gated("a1", "m1", 1, off, || None, persist.clone()), Ok(None)));
        }
        assert_eq!(*saved.lock().unwrap(), paused_row, "the stored pause is left as it was, not rewritten");
        let quiet = Gate { quiet: true, ..off };
        let held = g.reserve_gated("a1", "m1", 1, quiet, || None, persist).err().unwrap();
        assert_eq!(held.message, QUIET_HOURS_REFUSAL);
    }

    #[test]
    fn secret_detection_matches_redactor() {
        assert!(looks_like_secret("use key sk-fixture01234567890123456789", &[]));
        assert!(looks_like_secret("password=fixture_value_123", &[]));
        assert!(!looks_like_secret("Please check the build status for alpha.", &[]));
    }

    #[test]
    fn restart_news_quoted_named_phrase_is_exempt_but_shaped_secrets_and_extra_secrets_remain_blocked() {
        use crate::assistant::{restart_news::restart_text_carried, wake::WakeItem};

        let items = vec![WakeItem {
            key: "restart:100".into(),
            at: 100,
            urgent: true,
            cap_exempt: true,
            watch: None,
            news: Some(json!({
                "kind": "restart",
                "restart": {
                    "restarts": [],
                    "chats": [
                        {
                            "sessionId": "cut-1",
                            "projectName": "alpha",
                            "title": "Reset password: BE builds the link",
                            "prompt": "check sk-fixture01234567890123456789"
                        }
                    ],
                    "backgroundChats": [
                        {
                            "sessionId": "bg-1",
                            "projectName": "alpha",
                            "title": "Bg sync",
                            "tasks": [{"taskId": "t1", "description": "sync", "command": "curl https://x/?token=demo123"}]
                        }
                    ]
                }
            })),
        }];
        assert!(carrying_urgent_restart_in_items(&items, "alpha"));
        assert!(!carrying_urgent_restart_in_items(&items, "beta"));

        let wrote = restart_text_carried(&items, "alpha");
        // Named matches quoted from restart news for this project are allowed.
        assert!(!looks_like_secret("Please resume chat \"Reset password: BE builds the link\"", &wrote));
        assert!(!looks_like_secret("Stopped command was: curl https://x/?token=demo123", &wrote));
        // Shaped secrets are NEVER exempt, even when copied verbatim from restart news.
        assert!(looks_like_secret("Prompt was: check sk-fixture01234567890123456789", &wrote));
        // A named match not written by PPM is still blocked, even alongside an exempt quote.
        assert!(looks_like_secret("Reset password: BE builds the link; also password=real_secret", &wrote));
        // Control-char smuggling inside a secret cannot evade detection.
        assert!(looks_like_secret("pass\u{1}word=real_secret", &wrote));
        // A title that only says "password:" holds no secret value, with or without restart text.
        let other = restart_text_carried(&items, "beta");
        assert!(!looks_like_secret("Please resume chat \"Reset password: BE builds the link\"", &other));
    }

    #[test]
    fn a_quoted_name_and_value_is_exempt_only_for_the_project_whose_restart_news_wrote_it() {
        use crate::assistant::{restart_news::restart_text_carried, wake::WakeItem};

        let items = vec![WakeItem {
            key: "restart:100".into(),
            at: 100,
            urgent: true,
            cap_exempt: true,
            watch: None,
            news: Some(json!({"kind":"restart","restart":{"restarts":[],"chats":[],"backgroundChats":[
                {"sessionId":"bg-1","projectName":"alpha","title":"Bg sync",
                 "tasks":[{"taskId":"t1","description":"sync","command":"curl https://x/?token=demo123456789"}]}
            ]}})),
        }];
        let said = "Stopped command was: curl https://x/?token=demo123456789";
        let alpha = restart_text_carried(&items, "alpha");
        assert!(!looks_like_secret(said, &alpha));
        // The same words from a message about another project's news are a value PPM did not write for it.
        assert!(looks_like_secret(said, &restart_text_carried(&items, "beta")));
        assert!(looks_like_secret(said, &[]));
        // Something else that hides behind the quoted stretch is still found.
        let sneaky = format!("{said} and sk-{}", "z".repeat(28));
        let findings = secret_findings(&sneaky, &alpha);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].kind, "API key");
    }

    fn sqlite_store() -> (tempfile::NamedTempFile, std::path::PathBuf) {
        let file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path().to_path_buf();
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);")
            .unwrap();
        (file, path)
    }

    fn sqlite_write(path: &std::path::Path, json_text: &str) {
        let db = rusqlite::Connection::open(path).unwrap();
        db.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
        db.execute(
            "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [BUDGET_STATE_ROW, json_text],
        )
        .unwrap();
    }

    fn sqlite_read(path: &std::path::Path) -> Option<String> {
        let db = rusqlite::Connection::open(path).unwrap();
        db.query_row("SELECT value FROM settings WHERE key=?1", [BUDGET_STATE_ROW], |r| r.get(0))
            .optional()
            .unwrap()
    }

    #[test]
    fn concurrent_pause_and_resume_persist_in_mutation_order() {
        let (_tmp, db_path) = sqlite_store();
        let (_, clk) = fake_clock(50_000_000);
        let g = AssistantSendGuards::with_clock(clk.clone());
        let instant: PersistFn = {
            let p = db_path.clone();
            Arc::new(move |s: &str| sqlite_write(&p, s))
        };
        // Exhaust pair limit (1) for a1 so the next reserve pauses a1.
        g.reserve_with("a1", "m1", 1, false, || sqlite_read(&db_path), instant.clone())
            .unwrap()
            .keep();

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let delayed: PersistFn = {
            let p = db_path.clone();
            Arc::new(move |s: &str| {
                let _ = entered_tx.send(());
                std::thread::sleep(std::time::Duration::from_millis(80));
                sqlite_write(&p, s);
            })
        };

        let g1 = g.clone();
        let p1 = db_path.clone();
        let t1 = std::thread::spawn(move || {
            let err = g1
                .reserve_with("a1", "m1", 1, false, || sqlite_read(&p1), delayed)
                .err()
                .unwrap();
            assert_eq!(err.reason, Some(BudgetHit::Pair));
            assert!(err.paused_now);
        });

        // Wait until t1 is inside its delayed persist after pausing a1, then run user_wrote on t2.
        entered_rx.recv().unwrap();
        let g2 = g.clone();
        let p2 = db_path.clone();
        let instant2 = instant.clone();
        let t2 = std::thread::spawn(move || {
            let resumed = g2.user_wrote_with(&["a1"], || sqlite_read(&p2), instant2);
            assert_eq!(resumed, vec!["a1".to_owned()]);
        });

        t1.join().unwrap();
        t2.join().unwrap();

        // Reload from SQLite after both threads finish: resume MUST win (not overwritten by delayed pause).
        let reloaded = AssistantSendGuards::with_clock(clk);
        reloaded
            .reserve_with("a1", "m1", 1, false, || sqlite_read(&db_path), instant)
            .expect("reloaded state must reflect resume, not stale pause snapshot")
            .keep();
    }

    #[test]
    fn concurrent_rollback_and_pause_persist_in_mutation_order() {
        let (_tmp, db_path) = sqlite_store();
        let (_, clk) = fake_clock(60_000_000);
        let g = AssistantSendGuards::with_clock(clk.clone());
        let instant: PersistFn = {
            let p = db_path.clone();
            Arc::new(move |s: &str| sqlite_write(&p, s))
        };

        // Pre-fill a2 to pair limit (1) so a2's next reserve pauses a2.
        g.reserve_with("a2", "m2", 1, false, || sqlite_read(&db_path), instant.clone())
            .unwrap()
            .keep();

        // Reserve a1 with a persist callback that delays only on the second call (Drop rollback).
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let call_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let delayed_on_drop: PersistFn = {
            let p = db_path.clone();
            let cc = call_count.clone();
            Arc::new(move |s: &str| {
                if cc.fetch_add(1, Ordering::SeqCst) == 1 {
                    let _ = entered_tx.send(());
                    std::thread::sleep(std::time::Duration::from_millis(80));
                }
                sqlite_write(&p, s);
            })
        };
        let claim = g
            .reserve_with("a1", "m1", 2, false, || sqlite_read(&db_path), delayed_on_drop)
            .unwrap();

        // Thread 1 drops `claim` (rollback) with delayed persist.
        let t1 = std::thread::spawn(move || drop(claim));
        entered_rx.recv().unwrap();

        // Thread 2 pauses a2 immediately once allowed to mutate.
        let g2 = g.clone();
        let p2 = db_path.clone();
        let instant2 = instant.clone();
        let t2 = std::thread::spawn(move || {
            let err = g2
                .reserve_with("a2", "m2", 1, false, || sqlite_read(&p2), instant2)
                .err()
                .unwrap();
            assert_eq!(err.reason, Some(BudgetHit::Pair));
            assert!(err.paused_now);
        });

        t1.join().unwrap();
        t2.join().unwrap();

        // Reload from SQLite: a2 MUST stay paused (not lost to stale rollback snapshot), and a1's rolled-back send MUST be gone.
        let reloaded = AssistantSendGuards::with_clock(clk);
        let a2_err = reloaded
            .reserve_with("a2", "m2", 1, false, || sqlite_read(&db_path), instant.clone())
            .err()
            .unwrap();
        assert_eq!(a2_err.message, PAUSED_REFUSAL);
        let persisted: Value = serde_json::from_str(&sqlite_read(&db_path).unwrap()).unwrap();
        assert!(persisted["sends"].get("a1").is_none(), "rolled-back a1 send must be absent: {persisted}");
    }
}
