//! What suggestions may spend, in list-price US dollars per local day, and the back-off that stops offering them to
//! someone who never takes one (TS `suggestion-budget.ts`).
//!
//! Dollars rather than tokens: a token of Haiku and a token of a Codex model cost different amounts, and the cap is the
//! person's answer to "how much may this cost me". A call that reports its own cost (Claude) is charged that; otherwise
//! its tokens are priced from `pricing.rs`.
//!
//! Back-off (Claude Code does the same after 20 unused suggestions in a row): once `UNUSED_STREAK` suggestions in a row
//! went unused, only every `BACKOFF_EVERY`th eligible turn gets one, until one is used.
use serde_json::{json, Value};
use std::path::PathBuf;

pub(crate) const UNUSED_STREAK: u64 = 20;
pub(crate) const BACKOFF_EVERY: u64 = 4;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct State {
    /// Local calendar day the spend belongs to, YYYY-MM-DD.
    pub day: String,
    pub spent_usd: f64,
    pub unused_streak: u64,
    /// Eligible turns skipped by the back-off since the last suggestion.
    pub skipped_since_offer: u64,
}

/// TS `localDay`: the local calendar day of `at` (ms since the epoch).
pub(crate) fn local_day(at: i64) -> String {
    jiff::Timestamp::from_millisecond(at)
        .map(|t| t.to_zoned(jiff::tz::TimeZone::system()).date().strftime("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

pub(crate) trait Store: Send {
    fn load(&self) -> Option<State>;
    fn save(&mut self, state: &State);
}

/// A JSON file under the PPM folder, written whole through a rename so a crash leaves the old one.
pub(crate) struct FileStore(pub PathBuf);

fn finite_non_negative(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite()).map(|n| n.max(0.0))
}

impl Store for FileStore {
    fn load(&self) -> Option<State> {
        let raw: Value = serde_json::from_slice(&std::fs::read(&self.0).ok()?).ok()?;
        let day = raw["day"].as_str()?.to_owned();
        Some(State {
            day,
            spent_usd: finite_non_negative(&raw["spentUsd"]).unwrap_or(0.0),
            unused_streak: finite_non_negative(&raw["unusedStreak"]).map_or(0, |n| n.floor() as u64),
            skipped_since_offer: finite_non_negative(&raw["skippedSinceOffer"]).map_or(0, |n| n.floor() as u64),
        })
    }
    fn save(&mut self, state: &State) {
        let body = json!({"day":state.day,"spentUsd":state.spent_usd,"unusedStreak":state.unused_streak,"skippedSinceOffer":state.skipped_since_offer});
        if let Some(dir) = self.0.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = self.0.with_extension("json.tmp");
        if std::fs::write(&tmp, body.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &self.0);
        }
    }
}

/// A store in memory, for tests.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct MemoryStore(pub std::sync::Arc<std::sync::Mutex<Option<State>>>);

#[cfg(test)]
impl Store for MemoryStore {
    fn load(&self) -> Option<State> {
        self.0.lock().unwrap().clone()
    }
    fn save(&mut self, state: &State) {
        *self.0.lock().unwrap() = Some(state.clone());
    }
}

pub(crate) struct Budget {
    store: Box<dyn Store>,
    state: State,
}

impl Budget {
    pub(crate) fn new(store: Box<dyn Store>, now: i64) -> Self {
        let state = store.load().unwrap_or_else(|| State { day: local_day(now), spent_usd: 0.0, unused_streak: 0, skipped_since_offer: 0 });
        Budget { store, state }
    }

    fn rollover(&mut self, now: i64) {
        let today = local_day(now);
        if self.state.day != today {
            self.state.day = today;
            self.state.spent_usd = 0.0;
        }
    }

    #[cfg(test)]
    pub(crate) fn spent_today(&mut self, now: i64) -> f64 {
        self.rollover(now);
        self.state.spent_usd
    }

    /// Whether one more call fits under `cap_usd` (0 means none fit).
    pub(crate) fn can_spend(&mut self, cap_usd: f64, now: i64) -> bool {
        self.rollover(now);
        cap_usd > 0.0 && self.state.spent_usd < cap_usd
    }

    pub(crate) fn charge(&mut self, usd: f64, now: i64) {
        if usd.is_nan() || usd <= 0.0 {
            return;
        }
        self.rollover(now);
        self.state.spent_usd += usd;
        self.store.save(&self.state);
    }

    /// Whether the back-off lets this eligible turn have a suggestion. Counts the turns it holds back, so the next one
    /// through is every `BACKOFF_EVERY`th.
    pub(crate) fn admit(&mut self) -> bool {
        if self.state.unused_streak < UNUSED_STREAK {
            return true;
        }
        if self.state.skipped_since_offer + 1 >= BACKOFF_EVERY {
            self.state.skipped_since_offer = 0;
            self.store.save(&self.state);
            return true;
        }
        self.state.skipped_since_offer += 1;
        self.store.save(&self.state);
        false
    }

    pub(crate) fn used(&mut self) {
        self.state.unused_streak = 0;
        self.state.skipped_since_offer = 0;
        self.store.save(&self.state);
    }

    pub(crate) fn unused(&mut self) {
        self.state.unused_streak += 1;
        self.store.save(&self.state);
    }

    #[cfg(test)]
    pub(crate) fn snapshot(&mut self, now: i64) -> State {
        self.rollover(now);
        self.state.clone()
    }
}

/// TS `suggestionSpentToday`: what suggestions spent today, read from the store so it is right in any process.
pub(crate) fn spent_today_in(path: PathBuf, now: i64) -> f64 {
    match FileStore(path).load() {
        Some(state) if state.day == local_day(now) => state.spent_usd,
        _ => 0.0,
    }
}
