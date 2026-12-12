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
use std::sync::Arc;

pub const UNUSED_STREAK: u64 = 20;
pub const BACKOFF_EVERY: u64 = 4;

#[derive(Clone, Debug, PartialEq)]
pub struct BudgetState {
    /// Local calendar day the spend belongs to, YYYY-MM-DD.
    pub day: String,
    pub spent_usd: f64,
    pub unused_streak: u64,
    /// Eligible turns skipped by the back-off since the last suggestion.
    pub skipped_since_offer: u64,
}

/// The server's local calendar day of a moment (ms since epoch), as JavaScript's `Date` reads it.
pub fn local_day(at_ms: i64) -> String {
    jiff::Timestamp::from_millisecond(at_ms)
        .map(|t| t.to_zoned(jiff::tz::TimeZone::system()).date().to_string())
        .unwrap_or_default()
}

pub trait BudgetStore: Send + Sync {
    fn load(&self) -> Option<BudgetState>;
    fn save(&self, state: &BudgetState);
}

/// A JSON file under the PPM folder, written whole through a rename so a crash leaves the old one.
pub struct FileStore(pub PathBuf);

impl BudgetStore for FileStore {
    fn load(&self) -> Option<BudgetState> {
        let raw: Value = serde_json::from_slice(&std::fs::read(&self.0).ok()?).ok()?;
        let day = raw["day"].as_str()?.to_owned();
        let count = |v: &Value| v.as_f64().filter(|n| n.is_finite()).map_or(0, |n| n.max(0.0).floor() as u64);
        Some(BudgetState {
            day,
            spent_usd: raw["spentUsd"].as_f64().filter(|n| n.is_finite()).map_or(0.0, |n| n.max(0.0)),
            unused_streak: count(&raw["unusedStreak"]),
            skipped_since_offer: count(&raw["skippedSinceOffer"]),
        })
    }
    fn save(&self, s: &BudgetState) {
        let body = json!({"day": s.day, "spentUsd": s.spent_usd, "unusedStreak": s.unused_streak, "skippedSinceOffer": s.skipped_since_offer});
        let write = || -> std::io::Result<()> {
            if let Some(dir) = self.0.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = self.0.with_extension("json.tmp");
            std::fs::write(&tmp, body.to_string())?;
            std::fs::rename(&tmp, &self.0)
        };
        if let Err(e) = write() {
            log_warn!("suggestions", "could not save the suggestion budget: {e}");
        }
    }
}

/// Kept in memory (tests).
#[cfg(test)]
#[derive(Default)]
pub struct MemoryStore(pub std::sync::Mutex<Option<BudgetState>>);

#[cfg(test)]
impl BudgetStore for MemoryStore {
    fn load(&self) -> Option<BudgetState> {
        self.0.lock().unwrap().clone()
    }
    fn save(&self, state: &BudgetState) {
        *self.0.lock().unwrap() = Some(state.clone());
    }
}

pub struct Budget {
    store: Arc<dyn BudgetStore>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    state: BudgetState,
}

impl Budget {
    pub fn new(store: Arc<dyn BudgetStore>, now: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        let today = local_day(now());
        let state = store.load().unwrap_or(BudgetState { day: today, spent_usd: 0.0, unused_streak: 0, skipped_since_offer: 0 });
        Self { store, now, state }
    }

    fn rollover(&mut self) {
        let today = local_day((self.now)());
        if self.state.day != today {
            self.state.day = today;
            self.state.spent_usd = 0.0;
        }
    }

    #[cfg(test)]
    pub fn spent_today(&mut self) -> f64 {
        self.rollover();
        self.state.spent_usd
    }

    /// Whether one more call fits under `cap_usd` (0 means none fit).
    pub fn can_spend(&mut self, cap_usd: f64) -> bool {
        self.rollover();
        cap_usd > 0.0 && self.state.spent_usd < cap_usd
    }

    pub fn charge(&mut self, usd: f64) {
        if !(usd > 0.0) {
            return;
        }
        self.rollover();
        self.state.spent_usd += usd;
        self.store.save(&self.state);
    }

    /// Whether the back-off lets this eligible turn have a suggestion. Counts the turns it holds back, so the next one
    /// through is every `BACKOFF_EVERY`th.
    pub fn admit(&mut self) -> bool {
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

    pub fn used(&mut self) {
        self.state.unused_streak = 0;
        self.state.skipped_since_offer = 0;
        self.store.save(&self.state);
    }

    pub fn unused(&mut self) {
        self.state.unused_streak += 1;
        self.store.save(&self.state);
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(day: &str, hour: i8) -> i64 {
        let date: jiff::civil::Date = day.parse().unwrap();
        date.at(hour, 0, 0, 0).to_zoned(jiff::tz::TimeZone::system()).unwrap().timestamp().as_millisecond()
    }

    #[test]
    fn after_20_unused_in_a_row_only_every_4th_eligible_turn_gets_one() {
        let store = Arc::new(MemoryStore::default());
        let now = at("2026-12-08", 10);
        store.save(&BudgetState { day: local_day(now), spent_usd: 0.0, unused_streak: UNUSED_STREAK, skipped_since_offer: 0 });
        let mut fresh = Budget::new(store, Arc::new(move || now));
        let allowed: Vec<bool> = (0..8).map(|_| fresh.admit()).collect();
        assert_eq!(allowed, [false, false, false, true, false, false, false, true]);
    }

    #[test]
    fn the_cap_is_per_local_day_and_a_used_suggestion_ends_the_back_off() {
        let store = Arc::new(MemoryStore::default());
        let clock = Arc::new(std::sync::atomic::AtomicI64::new(at("2026-12-08", 23)));
        let c = clock.clone();
        let mut b = Budget::new(store.clone(), Arc::new(move || c.load(std::sync::atomic::Ordering::Relaxed)));
        assert!(!b.can_spend(0.0), "a cap of 0 means none");
        b.charge(0.4);
        assert!(b.can_spend(0.5));
        b.charge(0.2);
        assert!(!b.can_spend(0.5));
        clock.store(at("2026-12-09", 1), std::sync::atomic::Ordering::Relaxed);
        assert!(b.can_spend(0.5), "a new local day starts from nothing");
        assert_eq!(b.spent_today(), 0.0);
        for _ in 0..UNUSED_STREAK {
            b.unused();
        }
        assert!(!b.admit());
        b.used();
        assert!(b.admit());
        assert_eq!(store.load().unwrap().unused_streak, 0);
    }

    #[test]
    fn the_file_store_round_trips_and_reads_junk_as_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore(dir.path().join("next-message-suggestions").join("budget.json"));
        assert_eq!(store.load(), None);
        let state = BudgetState { day: "2026-12-08".into(), spent_usd: 0.25, unused_streak: 3, skipped_since_offer: 1 };
        store.save(&state);
        assert_eq!(store.load(), Some(state));
        std::fs::write(&store.0, "{\"day\":1}").unwrap();
        assert_eq!(store.load(), None);
    }
}
