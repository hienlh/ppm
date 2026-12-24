//! The times a card can be snoozed to, in the user's time zone (`assistant.timezone`): worked out here once for the web
//! menu, the phone sheet and the Telegram keyboard, so every surface offers the same times.
//!
//! Skeleton only: the signatures are the contract `card_snooze_choices_tests.rs` pins.
#![allow(dead_code, unused_variables)]

/// A choice nearer than this is not offered: it would be back before the user looked away.
pub const MIN_AHEAD_MS: i64 = 30 * 60_000;

/// How long before a card's deadline the "before it expires" choice rings.
pub const BEFORE_DEADLINE_MS: i64 = 10 * 60_000;

#[derive(Debug, Clone, PartialEq)]
pub struct SnoozeChoice {
    /// `before_deadline`, `1h`, `3h`, `evening`, `tomorrow`, `monday`.
    pub id: &'static str,
    /// When the card comes back, ms.
    pub at: i64,
    /// "In 1 hour", "This evening"…
    pub label: String,
    /// The time as the user reads it: "16:30", "Fri 09:00", "Mon 28 Dec 09:00".
    pub detail: String,
    /// The card expires before `at`.
    pub after_deadline: bool,
}

/// The choices offered at `now` in `zone`, in menu order. `expires_at` is the card's deadline (`payload.expiresAt`).
pub fn choices(now: i64, zone: &str, expires_at: Option<i64>) -> Vec<SnoozeChoice> {
    unimplemented!("card snooze: choices")
}

/// The time a choice id names at `now`, when that choice is offered now.
pub fn resolve(id: &str, now: i64, zone: &str, expires_at: Option<i64>) -> Option<i64> {
    unimplemented!("card snooze: resolve")
}
