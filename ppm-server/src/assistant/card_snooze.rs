//! Snoozing a card waiting on the user ("Snooze" in Waiting on you, "⏰ Later" on Telegram).
//!
//! A snooze never answers the card: its status stays `open`, so the chat or manager that asked keeps waiting. The card
//! only leaves the waiting list and counts until `snoozed_until`, then comes back on top (`resurfaced_at`) and rings
//! on Telegram again. Any change of status clears the snooze (`card_store::cas_in`), so a card withdrawn, replaced or
//! answered while snoozed never comes back.
//!
//! The functions here take a `Connection`, so tests run them on an in-memory database; `card_snooze_service.rs` calls
//! them from the routes, the Telegram buttons, the Assistant's tool and the wake loop, and tells the screens.
use super::card_store;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};

/// The shortest snooze accepted: anything nearer is a misclick, not a reminder.
pub const MIN_SNOOZE_MS: i64 = 60_000;

/// The longest: a year. Further out is a slip of the date picker, and a card that would come back after it was pruned.
pub const MAX_SNOOZE_MS: i64 = 365 * 24 * 60 * 60_000;

/// How long a card back from a snooze stays on top of Waiting on you ("Reminders"); after that it takes its usual place.
pub const REMINDER_ON_TOP_MS: i64 = 12 * 60 * 60_000;

/// The columns a snooze keeps on `assistant_cards`, as `storage.rs` adds them to a database from before them.
pub const SNOOZE_COLUMNS: [(&str, &str); 6] = [
    ("snoozed_until", "INTEGER"),
    ("snoozed_at", "INTEGER"),
    ("snooze_by", "TEXT"),
    ("snooze_channel", "TEXT"),
    ("resurfaced_at", "INTEGER"),
    ("snooze_count", "INTEGER NOT NULL DEFAULT 0"),
];

/// The kinds a snooze takes: every kind Waiting on you lists (decisions, approvals, questions, rules changes, budgets,
/// done and failed reports).
const SNOOZABLE_KINDS: [&str; 8] = ["needs_decision", "urgent", "approval", "question", "rules_change", "budget", "done", "failed"];

const SELECT: &str = "SELECT c.*,p.name AS project_name FROM assistant_cards c LEFT JOIN projects p ON p.path=c.project_key";

/// Why a snooze was refused.
#[derive(Debug, Clone, PartialEq)]
pub enum Refused {
    NoSuchCard,
    /// The card no longer waits (answered, dismissed, withdrawn, gone).
    NotOpen,
    /// A card that waits on nobody (an MCP sign-in notice) or a kind that never waits.
    NotSnoozable,
    /// `until` is less than [`MIN_SNOOZE_MS`] away.
    TooSoon,
    /// `until` is more than [`MAX_SNOOZE_MS`] away.
    TooFar,
    /// The card expires before `until` and the caller did not confirm.
    PastDeadline { expires_at: i64 },
    /// The press was made on an older version of the card (`payload.rev`).
    Stale,
}

impl Refused {
    /// The refusal as every surface words it.
    pub fn text(&self) -> String {
        match self {
            Refused::NoSuchCard => "No such card".into(),
            Refused::NotOpen => "This card no longer waits on you, so there is nothing to snooze.".into(),
            Refused::NotSnoozable => "This card cannot be snoozed.".into(),
            Refused::TooSoon => "Pick a time at least a minute from now.".into(),
            Refused::TooFar => "Pick a time within a year.".into(),
            Refused::PastDeadline { .. } => "This card expires before that time; confirm to snooze it past its deadline.".into(),
            Refused::Stale => "This card changed meanwhile; look at it again.".into(),
        }
    }

    /// The HTTP status a route answers the refusal with.
    pub fn status(&self) -> u16 {
        match self {
            Refused::NoSuchCard => 404,
            Refused::NotOpen | Refused::Stale | Refused::PastDeadline { .. } => 409,
            Refused::NotSnoozable | Refused::TooSoon | Refused::TooFar => 400,
        }
    }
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

/// Whether a card of this kind and payload can be snoozed at all (open or not).
pub fn snoozable(card: &Value) -> bool {
    card["kind"].as_str().is_some_and(|k| SNOOZABLE_KINDS.contains(&k)) && !super::mcp_sign_in_notice::is_notice(card)
}

/// The card's deadline, when it has one (an approval or question that expires).
pub fn deadline_of(card: &Value) -> Option<i64> {
    card["payload"]["expiresAt"].as_i64().filter(|at| *at > 0)
}

/// Adds the snooze fields to a card read from a row: `snoozedUntil`, `snoozedAt`, `snoozeBy`, `snoozeChannel` while
/// snoozed, `resurfacedAt` once back. A row without the columns (a test's own table) reads as never snoozed.
pub(crate) fn render_snooze(row: &rusqlite::Row<'_>, card: &mut Value) {
    let int = |name: &str| row.get::<_, Option<i64>>(name).ok().flatten();
    let text = |name: &str| row.get::<_, Option<String>>(name).ok().flatten();
    if let Some(until) = int("snoozed_until") {
        card["snoozedUntil"] = json!(until);
        card["snoozedAt"] = json!(int("snoozed_at"));
        card["snoozeBy"] = json!(text("snooze_by"));
        card["snoozeChannel"] = json!(text("snooze_channel"));
    }
    if let Some(at) = int("resurfaced_at") {
        card["resurfacedAt"] = json!(at);
    }
}

/// Snoozes an open card until `req.until`. Compare-and-set on `status='open'`. The card as it is now on success.
pub fn snooze(db: &mut Connection, id: &str, req: &SnoozeReq<'_>, now: i64) -> rusqlite::Result<Result<Value, Refused>> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(card) = card_store::read(&tx, id)? else { return Ok(Err(Refused::NoSuchCard)) };
    if card["status"] != "open" {
        return Ok(Err(Refused::NotOpen));
    }
    if !snoozable(&card) {
        return Ok(Err(Refused::NotSnoozable));
    }
    if req.rev.is_some_and(|seen| seen != card["payload"]["rev"].as_i64().unwrap_or(0)) {
        return Ok(Err(Refused::Stale));
    }
    if req.until < now + MIN_SNOOZE_MS {
        return Ok(Err(Refused::TooSoon));
    }
    if req.until > now + MAX_SNOOZE_MS {
        return Ok(Err(Refused::TooFar));
    }
    if let Some(expires_at) = deadline_of(&card).filter(|at| *at < req.until && !req.confirm_past_deadline) {
        return Ok(Err(Refused::PastDeadline { expires_at }));
    }
    tx.execute(
        "UPDATE assistant_cards SET snoozed_until=?1,snoozed_at=?2,snooze_by=?3,snooze_channel=?4,resurfaced_at=NULL,
         snooze_count=snooze_count+1,updated_at=?2 WHERE id=?5 AND status='open'",
        params![req.until, now, req.by, req.channel, id],
    )?;
    let card = card_store::read(&tx, id)?;
    tx.commit()?;
    Ok(card.ok_or(Refused::NoSuchCard))
}

/// "Show now" / Undo: clears the snooze and marks the card resurfaced, without ringing again (the user brought it back
/// themselves). `None` when the card was not snoozed (or not open).
pub fn unsnooze(db: &mut Connection, id: &str, now: i64) -> rusqlite::Result<Option<Value>> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let changed = tx.execute(
        "UPDATE assistant_cards SET snoozed_until=NULL,resurfaced_at=?1,updated_at=?1 WHERE id=?2 AND status='open' AND snoozed_until IS NOT NULL",
        params![now, id],
    )?;
    let card = if changed > 0 { card_store::read(&tx, id)? } else { None };
    tx.commit()?;
    Ok(card)
}

/// Open snoozed cards, the soonest back first: the "Snoozed" section.
pub fn list_snoozed(db: &Connection) -> rusqlite::Result<Vec<Value>> {
    let sql = format!(
        "{} WHERE c.status='open' AND c.snoozed_until IS NOT NULL ORDER BY c.snoozed_until,c.rowid",
        crate::chat::remembered_approvals::key_join(SELECT)
    );
    let mut stmt = db.prepare(&sql)?;
    let mut cards = stmt.query_map([], super::cards::render)?.collect::<rusqlite::Result<Vec<_>>>()?;
    for card in &mut cards {
        super::card_reply_requests::attach(db, card)?;
    }
    Ok(cards)
}

/// When the next open snoozed card is due, if any.
pub fn next_due(db: &Connection) -> rusqlite::Result<Option<i64>> {
    db.query_row("SELECT MIN(snoozed_until) FROM assistant_cards WHERE status='open' AND snoozed_until IS NOT NULL", [], |r| r.get::<_, Option<i64>>(0))
        .optional()
        .map(Option::flatten)
}

/// Brings back every open card whose snooze is due at `now`: clears the snooze, sets `resurfaced_at` and
/// `outbound='pending'` (so Telegram still owes the reminder if the bridge is not up yet). Compare-and-set per card, so
/// a card answered meanwhile stays answered. The cards brought back, soonest due first.
pub fn resurface_due(db: &mut Connection, now: i64) -> rusqlite::Result<Vec<Value>> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let ids: Vec<String> = tx
        .prepare("SELECT id FROM assistant_cards WHERE status='open' AND snoozed_until IS NOT NULL AND snoozed_until<=?1 ORDER BY snoozed_until,rowid")?
        .query_map([now], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut back = Vec::new();
    for id in ids {
        if let Some(card) = resurface_in(&tx, &id, now, true)? {
            back.push(card);
        }
    }
    tx.commit()?;
    Ok(back)
}

/// Brings one snoozed card back now, ringing as if its time had come (`outbound='pending'`); `None` when it is not
/// snoozed or not open. For a card that must not stay hidden: an urgent card its manager rewrote.
pub fn resurface_now(db: &Connection, id: &str, now: i64) -> rusqlite::Result<Option<Value>> {
    resurface_in(db, id, now, false)
}

/// The compare-and-set behind both: only a card still open and still snoozed (and, for `due_only`, due) comes back.
fn resurface_in(db: &Connection, id: &str, now: i64, due_only: bool) -> rusqlite::Result<Option<Value>> {
    let changed = db.execute(
        "UPDATE assistant_cards SET snoozed_until=NULL,resurfaced_at=?1,outbound='pending',updated_at=?1
         WHERE id=?2 AND status='open' AND snoozed_until IS NOT NULL AND (?3=0 OR snoozed_until<=?1)",
        params![now, id, due_only],
    )?;
    if changed == 0 {
        return Ok(None);
    }
    card_store::read(db, id)
}

/// A manager filed the same urgent report again while the user had it snoozed: it comes back now and rings. `None` for
/// any other card (not urgent, or not snoozed).
pub fn wake_refiled_urgent(db: &Connection, card: &Value, now: i64) -> rusqlite::Result<Option<Value>> {
    if !wakes_on_update(card) {
        return Ok(None);
    }
    resurface_now(db, card["id"].as_str().unwrap_or(""), now)
}

/// Whether a manager's rewrite of this card (`report_update`) brings it back from its snooze: an urgent card never
/// stays hidden once its manager has something new to say about it. Other kinds stay snoozed, their copies updated.
pub fn wakes_on_update(card: &Value) -> bool {
    card["kind"] == "urgent" && card["snoozedUntil"].is_number()
}
