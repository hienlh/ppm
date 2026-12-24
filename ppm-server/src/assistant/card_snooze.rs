//! Snoozing a card waiting on the user ("Snooze" in Waiting on you, "⏰ Later" on Telegram).
//!
//! A snooze never answers the card: its status stays `open`, so the chat or manager that asked keeps waiting. The card
//! only leaves the waiting list and counts until `snoozed_until`, then comes back on top (`resurfaced_at`) and rings
//! on Telegram again. Any change of status clears the snooze, so a card withdrawn, replaced or answered while snoozed
//! never comes back.
//!
//! Skeleton only: the signatures are the contract `card_snooze_tests.rs` pins. Bodies are written in the implementation step.
#![allow(dead_code, unused_variables)]

use rusqlite::Connection;
use serde_json::Value;

/// The shortest snooze accepted: anything nearer is a misclick, not a reminder.
pub const MIN_SNOOZE_MS: i64 = 60_000;

/// Why a snooze was refused.
#[derive(Debug, Clone, PartialEq)]
pub enum Refused {
    NoSuchCard,
    /// The card no longer waits (answered, dismissed, withdrawn, gone): it carries the card as it is now.
    NotOpen,
    /// A card that waits on nobody (an MCP sign-in notice) or a kind that never waits.
    NotSnoozable,
    /// `until` is less than [`MIN_SNOOZE_MS`] away.
    TooSoon,
    /// The card expires before `until` and the caller did not confirm.
    PastDeadline { expires_at: i64 },
    /// The press was made on an older version of the card (`payload.rev`).
    Stale,
}

/// One snooze request, from PPM, Telegram or the Assistant.
pub struct SnoozeReq<'a> {
    pub until: i64,
    /// `user` or `assistant`.
    pub by: &'a str,
    /// `ppm`, `telegram` or `chat`.
    pub channel: &'a str,
    /// The `payload.rev` the press was made on, when the surface sends one.
    pub rev: Option<i64>,
    pub confirm_past_deadline: bool,
}

/// Snoozes an open card until `req.until`. Compare-and-set on `status='open'`. The card as it is now on success.
pub fn snooze(db: &mut Connection, id: &str, req: &SnoozeReq<'_>, now: i64) -> rusqlite::Result<Result<Value, Refused>> {
    unimplemented!("card snooze: snooze")
}

/// "Show now" / Undo: clears the snooze and marks the card resurfaced. `None` when the card was not snoozed (or not open).
pub fn unsnooze(db: &mut Connection, id: &str, now: i64) -> rusqlite::Result<Option<Value>> {
    unimplemented!("card snooze: unsnooze")
}

/// Open snoozed cards, the soonest back first: the "Snoozed" section.
pub fn list_snoozed(db: &Connection) -> rusqlite::Result<Vec<Value>> {
    unimplemented!("card snooze: list_snoozed")
}

/// When the next open snoozed card is due, if any.
pub fn next_due(db: &Connection) -> rusqlite::Result<Option<i64>> {
    unimplemented!("card snooze: next_due")
}

/// Brings back every open card whose snooze is due at `now`: clears the snooze, sets `resurfaced_at` and
/// `outbound='pending'` (so Telegram still rings if the bridge is not up yet). Compare-and-set per card. The cards brought back.
pub fn resurface_due(db: &mut Connection, now: i64) -> rusqlite::Result<Vec<Value>> {
    unimplemented!("card snooze: resurface_due")
}
