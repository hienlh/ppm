//! Compare-and-set changes to a card's status, and telling every screen about them (TS `assistant-cards.service.ts` +
//! `assistant-cards-db.ts` + `assistant-cards-announce.ts`). Every change is compare-and-set on the status the caller
//! read, so of two surfaces answering one card only the first changes it and the second is told who won.
//!
//! The functions take a `Connection`, so a test runs them on an in-memory database and the routes on the server's.
use super::{cards::render, managers, waiting_counts};
use crate::Server;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::sync::OnceLock;
use tokio::sync::broadcast;

/// Kinds that wait on the user while open: the waiting counts are made of these.
pub const WAITING_CARD_KINDS: [&str; 6] = ["needs_decision", "urgent", "approval", "question", "rules_change", "budget"];

/// Reports a manager filed (done, failed): open until the user dismisses them, so an open one is a report the user
/// has not seen yet. They count in "Waiting on you" beside the decisions, and are told apart in every count.
pub const REPORT_CARD_KINDS: [&str; 2] = ["done", "failed"];

/// Retention window for settled, non-pending cards pruned on startup (`assistant-cards-db.ts::CARD_RETENTION_MS`).
pub const CARD_RETENTION_MS: i64 = 90 * 24 * 60 * 60 * 1000;

const SELECT: &str = "SELECT c.*,p.name AS project_name FROM assistant_cards c LEFT JOIN projects p ON p.path=c.project_key";

/// One change of a card, as the card listeners (the wake queue, the Telegram relay) hear it: `created`, `changed`,
/// `shown` (a queued approval reached the front), `overdue`, or `restored` (the user brought back a withdrawn card).
#[derive(Clone, Debug)]
pub struct CardChange {
    pub card: Value,
    pub change: &'static str,
}

pub fn changes() -> &'static broadcast::Sender<CardChange> {
    static CHANGES: OnceLock<broadcast::Sender<CardChange>> = OnceLock::new();
    CHANGES.get_or_init(|| broadcast::channel(256).0)
}

/// What a compare-and-set did: whether this caller changed the card, the card as it is now, and whether the waiting
/// counts moved (the card waited before).
pub struct Moved {
    pub ok: bool,
    pub card: Option<Value>,
    pub waiting_moved: bool,
}

/// JavaScript truthiness of a stored value: the pinned service tests `answer.withdrawn` that way, so a hand-written `true`
/// counts as a withdrawal just as the real object does.
pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// A card waits on the user while it is open and of a waiting kind.
pub fn is_waiting(card: &Value) -> bool {
    card["status"] == "open" && card["kind"].as_str().is_some_and(|k| WAITING_CARD_KINDS.contains(&k))
}

/// Cards in any state whose id starts with `prefix` (hex digits and dashes only), newest first. A read that fails is an
/// error, never an empty list: the reference lets it throw.
pub fn list_with_id_prefix(db: &Connection, prefix: &str, limit: usize) -> rusqlite::Result<Vec<Value>> {
    if prefix.is_empty() || !prefix.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-') {
        return Ok(Vec::new());
    }
    cards_where(db, "c.id LIKE ?1 ORDER BY c.created_at DESC LIMIT ?2", params![format!("{prefix}%"), limit as i64])
}

/// Cards the user answered or dismissed themselves, the latest answer first. `resolved` is in: Allow or Deny pressed on
/// Telegram ends a tool card that way.
pub fn list_user_answered(db: &Connection, limit: usize) -> rusqlite::Result<Vec<Value>> {
    cards_where(
        db,
        "c.status IN ('answered','dismissed','resolved') AND json_extract(c.answer_json,'$.by')='user' ORDER BY json_extract(c.answer_json,'$.at') DESC, c.rowid DESC LIMIT ?1",
        params![limit as i64],
    )
}

/// Cards one chat filed after `after` (ms), oldest first: what it did once a card was answered.
pub fn list_session_after(db: &Connection, session: &str, after: i64, limit: usize) -> rusqlite::Result<Vec<Value>> {
    cards_where(db, "c.session_id=?1 AND c.created_at>?2 ORDER BY c.created_at LIMIT ?3", params![session, after, limit as i64])
}

fn cards_where(db: &Connection, clause: &str, args: impl rusqlite::Params) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = db.prepare(&format!("{} WHERE {clause}", crate::chat::remembered_approvals::key_join(SELECT)))?;
    let rows = stmt.query_map(args, render)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Every kind a card can be (TS `ASSISTANT_CARD_KINDS`).
pub const ASSISTANT_CARD_KINDS: [&str; 11] =
    ["needs_decision", "urgent", "approval", "question", "done", "failed", "digest", "rules_note", "rules_change", "budget", "lesson"];

/// A card to store (TS `NewCardRow`, less the status [`insert`] derives from the kind).
pub struct NewCardRow<'a> {
    pub kind: &'a str,
    pub project_key: Option<&'a str>,
    pub session_id: Option<&'a str>,
    pub title: &'a str,
    pub body: &'a str,
    pub payload: &'a Value,
    /// `pending` when the PPM Assistant should be woken for it, else `none`.
    pub wake: &'a str,
    pub at: i64,
}

/// Stores a new card and returns its id (TS `insertCardRow`, with `create`'s status: a `rules_note` is `info`, every
/// other kind `open`). An unknown kind is refused, as TS throws.
pub fn insert(db: &Connection, card: &NewCardRow<'_>) -> rusqlite::Result<String> {
    if !ASSISTANT_CARD_KINDS.contains(&card.kind) {
        return Err(rusqlite::Error::ToSqlConversionFailure(format!("Unknown card kind \"{}\"", card.kind).into()));
    }
    let status = if card.kind == "rules_note" { "info" } else { "open" };
    let id = uuid::Uuid::new_v4().to_string();
    db.execute(
        "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,wake,created_at,updated_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?10)",
        params![id, card.kind, card.project_key, card.session_id, card.title, card.body, card.payload.to_string(), status, card.wake, card.at],
    )?;
    Ok(id)
}

pub fn read(db: &Connection, id: &str) -> rusqlite::Result<Option<Value>> {
    let mut card = db.query_row(&format!("{} WHERE c.id=?", crate::chat::remembered_approvals::key_join(SELECT)), [id], render).optional()?;
    if let Some(c) = &mut card { super::card_reply_requests::attach(db,c)?; }
    Ok(card)
}

/// Moves a card from `from` to `to`, storing `answer` (null clears it).
pub fn cas(db: &mut Connection, id: &str, from: &str, to: &str, answer: Option<&Value>, now: i64) -> rusqlite::Result<Moved> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let moved = cas_in(&tx, id, from, to, answer, now)?;
    tx.commit()?;
    Ok(moved)
}

pub(crate) fn cas_in(tx: &rusqlite::Transaction<'_>, id: &str, from: &str, to: &str, answer: Option<&Value>, now: i64) -> rusqlite::Result<Moved> {
    let Some(before) = read(&tx, id)? else { return Ok(Moved { ok: false, card: None, waiting_moved: false }) };
    // The rounds of reply and answer under the card outlive a change of status (a card opened again because one reply's
    // words never arrived still shows the others): carried into the new answer.
    let old: Value = tx
        .query_row("SELECT answer_json FROM assistant_cards WHERE id=? AND status=?", params![id, from], |r| r.get::<_, Option<String>>(0))
        .optional()?
        .flatten()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    let mut stored = answer.cloned().unwrap_or(Value::Null);
    for key in ["followUps", "followUp"] {
        if let Some(kept) = old.get(key).filter(|v| !v.is_null()) {
            if !stored.is_object() {
                stored = json!({});
            }
            stored[key] = kept.clone();
        }
    }
    // A change of status ends any snooze: a card answered, withdrawn or replaced while snoozed never comes back, and one
    // restored waits now rather than at the old time (`card_snooze.rs`).
    let changed = tx.execute(
        "UPDATE assistant_cards SET status=?,answer_json=?,updated_at=?,snoozed_until=NULL,resurfaced_at=NULL WHERE id=? AND status=?",
        params![to, (!stored.is_null()).then(|| stored.to_string()), now, id, from],
    )?;
    if changed == 0 {
        return Ok(Moved { ok: false, card: read(&tx, id)?, waiting_moved: false });
    }
    if to == "dismissed" && stored["by"] == "user"
        && matches!(stored["channel"].as_str(), Some("ppm" | "telegram"))
        && stored.get("bulk").is_none() && stored.get("withdrawn").is_none() {
        super::card_reply_requests::close_all(tx, id, now)?;
    }
    if to == "open" && truthy(&old["withdrawn"]) {
        tx.execute("UPDATE assistant_reply_outbox SET dispatched=1 WHERE kind='overdue' AND reply_id IN (SELECT id FROM assistant_card_replies WHERE card_id=?)", [id])?;
        tx.execute("UPDATE assistant_card_replies SET manager_reminded=0,user_notified=0,due_at=?2,revision=revision+1 WHERE card_id=?1 AND state IN ('pending','blocked')", params![id,now])?;
    }
    let after = read(&tx, id)?;
    Ok(Moved { ok: true, card: after, waiting_moved: is_waiting(&before) })
}

/// A user's Dismiss also clears a closed card's requests, preserving its real answer/withdrawal.
pub fn dismiss_closed(db: &mut Connection, id: &str, now: i64) -> rusqlite::Result<(Moved, bool)> {
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(card)=read(&tx,id)? else { return Ok((Moved {ok:false,card:None,waiting_moved:false},false)) };
    if card["status"]=="open" { return Ok((Moved {ok:false,card:Some(card),waiting_moved:false},false)); }
    // The requests it ends are its own and the reply it was filed to answer.
    let changed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM assistant_card_replies WHERE card_id=?1 AND state!='closed') OR EXISTS(SELECT 1 FROM assistant_reply_outbox o JOIN assistant_card_replies r ON r.id=o.reply_id WHERE r.card_id=?1 AND o.dispatched=0) OR EXISTS(SELECT 1 FROM assistant_card_replies r JOIN assistant_cards a ON a.id=?1 WHERE r.id=json_extract(a.payload_json,'$.replyTo.replyId') AND r.card_id=json_extract(a.payload_json,'$.replyTo.cardId') AND r.state!='closed')",[id],|r|r.get(0))?;
    super::card_reply_requests::close_all(&tx,id,now)?;
    let card=read(&tx,id)?;
    tx.commit()?;
    Ok((Moved {ok:true,card,waiting_moved:false},changed))
}

/// Puts a card this caller just answered back to open: what the answer had to do (forward the user's words) did not
/// happen, so the card still waits. Only from `answered`. An open card keeps a note only to say why it waits again.
pub fn reopen(db: &mut Connection, id: &str, note: Option<&str>, now: i64) -> rusqlite::Result<Moved> {
    let answer = note.map(|n| json!({"by":"ppm","channel":"ppm","at":now,"note":n}));
    let mut moved = cas(db, id, "answered", "open", answer.as_ref(), now)?;
    if let Some(card) = moved.card.as_ref().filter(|_| moved.ok) {
        moved.waiting_moved = is_waiting(card);
    }
    Ok(moved)
}

/// Undo an author withdrawal or a user's report dismissal (single or bulk).
/// Dismissed decision cards cannot be reopened through report Undo.
pub fn restorable(card: &Value) -> bool {
    card["status"] == "dismissed" && (truthy(&card["answer"]["withdrawn"]) || super::report_cleanup::dismissed_in_bulk(card)
        || (card["answer"]["by"] == "user" && super::cards::is_report_kind(card["kind"].as_str().unwrap_or(""))))
}

/// Brings back a card its author withdrew or a bulk dismissal took: only from `dismissed` ([`restorable`]), and
/// compare-and-set, so two presses bring it back once. The answer is cleared: nobody answered it.
pub fn restore(db: &mut Connection, id: &str, now: i64) -> rusqlite::Result<Moved> {
    let Some(before) = read(db, id)? else { return Ok(Moved { ok: false, card: None, waiting_moved: false }) };
    if !restorable(&before) {
        return Ok(Moved { ok: false, card: Some(before), waiting_moved: false });
    }
    let mut moved = cas(db, id, "dismissed", "open", None, now)?;
    if let Some(card) = moved.card.as_ref().filter(|_| moved.ok) {
        moved.waiting_moved = is_waiting(card);
    }
    Ok(moved)
}

/// Adds to the answer of a card still answered (how its words were delivered); false otherwise. Nobody is told: nothing
/// about whether the card waits changed.
pub fn amend_answer(db: &Connection, id: &str, patch: &Value, now: i64) -> rusqlite::Result<bool> {
    // Read and write in one write transaction: a grant mark (`card_grant::claim`) landing in between is never overwritten
    // by an older copy of the answer.
    let tx = rusqlite::Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let stored: Option<Option<String>> = tx.query_row("SELECT answer_json FROM assistant_cards WHERE id=? AND status='answered'", [id], |r| r.get(0)).optional()?;
    let Some(Some(text)) = stored else { return Ok(false) };
    let Some(mut answer) = serde_json::from_str::<Value>(&text).ok().filter(|a| a["by"].is_string()) else { return Ok(false) };
    if let (Some(into), Some(from)) = (answer.as_object_mut(), patch.as_object()) {
        into.extend(from.iter().filter(|(k, _)| k.as_str() != "grant").map(|(k, v)| (k.clone(), v.clone())));
    }
    let changed = tx.execute("UPDATE assistant_cards SET answer_json=?,updated_at=? WHERE id=? AND status='answered'", params![answer.to_string(), now, id])? > 0;
    // Only a successfully forwarded button press ends its follow-up obligations. A failed forward
    // reopens the decision and must retain its requests.
    if changed && patch["delivery"] == "delivered" && (answer["ok"] == true || answer["choice"].is_object()) {
        super::card_reply_requests::close_all(&tx, id, now)?;
    }
    tx.commit()?;
    Ok(changed)
}

/// Tells every PPM screen about a card: `assistant:card` with the card as it is now, then `assistant:waiting_changed`
/// with the counts, and — when the waiting counts moved — the manager list again, whose rows carry each project's count.
/// The card listeners hear it as `change`.
pub async fn announce(s: &Server, card: &Value, waiting_moved: bool, change: &'static str) {
    // Persist next-user-turn news before the lossy broadcast; a lagged listener must not lose a decision.
    if let Some(note) = super::card_notes::listener::note_from_card_change(card, change) {
        if let Ok(Some(main)) = crate::api::db(s.clone(), |db| Ok(super::sessions::main_id(db)?)).await {
            super::card_notes::note_card_answered(&main, note);
        }
    }
    announce_screens(s, card, waiting_moved).await;
    let _ = changes().send(CardChange { card: card.clone(), change });
}

/// The rounds of reply and answer a card keeps, newest last; older ones are only in the chat (TS `CARD_FOLLOWUP_ROUNDS_MAX`).
pub const CARD_FOLLOWUP_ROUNDS_MAX: usize = 10;

/// Keeps a round of reply and answer under a card that no longer waits — answered by that reply, or closed before it and
/// replied to anyway. A round with an `id` already kept is replaced in place (its answer came, or it ended without one), so
/// rounds stay in the order the replies were sent; any other is added after them, and only the newest
/// `CARD_FOLLOWUP_ROUNDS_MAX` are kept. An answered round (no `state`) is also the card's `followUp`. A card with no answer
/// (a done report) gets the rounds alone: no answer is made up for it. False for an open card or one that is gone.
pub fn set_follow_up(db: &Connection, id: &str, follow_up: &Value, now: i64) -> rusqlite::Result<bool> {
    edit_rounds(db, id, now, |mut rounds| {
        let round_id = follow_up["id"].as_str().filter(|s| !s.is_empty());
        match round_id.and_then(|rid| rounds.iter().position(|r| r["id"] == rid)) {
            Some(i) => rounds[i] = follow_up.clone(),
            None => rounds.push(follow_up.clone()),
        }
        Some((rounds, follow_up["state"].is_null().then(|| follow_up.clone())))
    })
}

/// Takes a round off a card (its words never reached the manager chat); false when there was none.
pub fn drop_follow_up_round(db: &Connection, id: &str, round_id: &str, now: i64) -> rusqlite::Result<bool> {
    edit_rounds(db, id, now, |rounds| {
        let before = rounds.len();
        let left: Vec<Value> = rounds.into_iter().filter(|r| r["id"] != round_id).collect();
        (left.len() != before).then_some((left, None))
    })
}

/// Rounds still `waiting` on any card: nothing follows them once the process that sent them is gone (the tracker is in
/// memory), so at start they are said to have had no answer back. Returns how many cards changed.
pub fn settle_orphan_waiting_rounds(db: &Connection, now: i64) -> rusqlite::Result<usize> {
    let ids: Vec<String> = db
        .prepare("SELECT id FROM assistant_cards WHERE status!='open' AND answer_json LIKE '%\"state\":\"waiting\"%'")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut settled = 0;
    for id in ids {
        let changed = edit_rounds(db, &id, now, |rounds| {
            if !rounds.iter().any(|r| r["state"] == "waiting") {
                return None;
            }
            let rounds = rounds
                .into_iter()
                .map(|mut r| {
                    if r["state"] == "waiting" {
                        r["state"] = json!("unanswered");
                    }
                    r
                })
                .collect();
            Some((rounds, None))
        })?;
        settled += usize::from(changed);
    }
    Ok(settled)
}

/// The newest `CARD_FOLLOWUP_ROUNDS_MAX` rounds. A round still waiting is the last to go: its answer is on its way, and
/// dropped it would come back at the end, out of order, pushing out another.
fn cap_rounds(mut rounds: Vec<Value>) -> Vec<Value> {
    while rounds.len() > CARD_FOLLOWUP_ROUNDS_MAX {
        let at = rounds.iter().position(|r| r["state"] != "waiting").unwrap_or(0);
        rounds.remove(at);
    }
    rounds
}

/// Reads a card's rounds, lets `edit` change them (and name the latest answered one), and writes them back in one
/// transaction, so two rounds landing together are both kept. `edit` returns None to change nothing.
fn edit_rounds(
    db: &Connection,
    id: &str,
    now: i64,
    edit: impl FnOnce(Vec<Value>) -> Option<(Vec<Value>, Option<Value>)>,
) -> rusqlite::Result<bool> {
    let tx = db.unchecked_transaction()?;
    let stored: Option<Option<String>> =
        tx.query_row("SELECT answer_json FROM assistant_cards WHERE id=? AND status!='open'", [id], |r| r.get(0)).optional()?;
    let Some(stored) = stored else { return Ok(false) };
    let answer: Value = stored.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
    let rounds = super::cards::rounds_of(answer.get("followUps"), answer.get("followUp"));
    let Some((rounds, latest)) = edit(rounds) else { return Ok(false) };
    let rounds = Value::Array(cap_rounds(rounds)).to_string();
    let changed = match latest {
        Some(latest) => tx.execute(
            "UPDATE assistant_cards SET answer_json=json_set(COALESCE(answer_json,'{}'),'$.followUps',json(?),'$.followUp',json(?)),updated_at=? WHERE id=? AND status!='open'",
            params![rounds, latest.to_string(), now, id],
        )?,
        None => tx.execute(
            "UPDATE assistant_cards SET answer_json=json_set(COALESCE(answer_json,'{}'),'$.followUps',json(?)),updated_at=? WHERE id=? AND status!='open'",
            params![rounds, now, id],
        )?,
    };
    tx.commit()?;
    Ok(changed > 0)
}

/// What `announce` tells every PPM screen, without the card listeners: a follow-up changes nothing about whether the card
/// waits, and its Telegram copies were answered in place by the follow-up itself.
pub async fn announce_screens(s: &Server, card: &Value, waiting_moved: bool) {
    let counts = crate::api::db(s.clone(), {
        let s = s.clone();
        let mut shown = card.clone();
        move |db| {
            // A screen shows the card's "Open chat" as PPM works it out now.
            super::card_open_chat::attach(db, &mut shown);
            let counts = waiting_counts(db)?;
            let managers = if waiting_moved { Some(managers::summaries(db, &s)?) } else { None };
            Ok((shown, counts, managers))
        }
    })
    .await;
    let events = &s.events;
    let shown = counts.as_ref().map_or(card, |(shown, _, _)| shown);
    let _ = events.send(json!({"type":"assistant:card","card":shown}).to_string());
    if let Ok((_, mut counts, managers)) = counts {
        counts["type"] = json!("assistant:waiting_changed");
        let _ = events.send(counts.to_string());
        if let Some(list) = managers {
            let _ = events.send(json!({"type":"assistant:managers_changed","managers":list}).to_string());
        }
    }
}

const EXPIRED_REASON: &str = "expired";
const EXPIRED_NOTE: &str = "Expired: nobody answered in time, so nothing was done";

/// Collects every non-empty session identifier for `session_ids`, expanding `codex_sessions`
/// row/thread aliases when the table is present.
pub fn session_aliases(db: &Connection, session_ids: &[&str]) -> rusqlite::Result<Vec<String>> {
    let mut out = Vec::new();
    for &id in session_ids {
        if !id.is_empty() && !out.iter().any(|existing| existing == id) {
            out.push(id.to_owned());
        }
    }
    let has_codex_sessions: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='codex_sessions')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);
    if has_codex_sessions {
        let seed = out.clone();
        for id in &seed {
            let mut stmt = db.prepare_cached(
                "SELECT id FROM codex_sessions WHERE thread_id = ?1 \
                 UNION SELECT thread_id FROM codex_sessions WHERE id = ?1",
            )?;
            let rows = stmt.query_map([id], |r| r.get::<_, Option<String>>(0))?;
            for row in rows {
                if let Some(alias) = row? {
                    if !alias.is_empty() && !out.contains(&alias) {
                        out.push(alias);
                    }
                }
            }
        }
    }
    Ok(out)
}

/// Mirrors TS `manager-signals.ts:onApprovalResolved`, tightened to scope by the owning session
/// (including canonical/row aliases) as well as `requestId` so coinciding provider-local IDs on
/// two distinct chats never resolve the wrong chat's card.
pub fn resolve_open_request_card_in_db(
    db: &mut Connection,
    session_ids: &[&str],
    request_id: &str,
    approved: bool,
    reason: &str,
    by: Option<&str>,
    now: i64,
) -> rusqlite::Result<Option<Moved>> {
    if by == Some("assistant_card") || request_id.is_empty() {
        return Ok(None);
    }
    let aliases = session_aliases(db, session_ids)?;
    if aliases.is_empty() {
        return Ok(None);
    }
    let placeholders = vec!["?"; aliases.len()].join(", ");
    let sql = format!(
        "SELECT id, payload_json FROM assistant_cards \
         WHERE status = 'open' AND kind IN ('approval', 'question') \
         AND session_id IN ({placeholders}) \
         AND json_extract(payload_json, '$.requestId') = ? \
         ORDER BY created_at DESC LIMIT 1"
    );
    let mut bind: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(aliases.len() + 1);
    for a in &aliases {
        bind.push(a);
    }
    bind.push(&request_id);
    let found: Option<(String, Option<String>)> = db
        .query_row(&sql, bind.as_slice(), |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((card_id, payload_json)) = found else {
        return Ok(None);
    };
    let payload: Value = payload_json
        .as_deref()
        .and_then(|t| serde_json::from_str(t).ok())
        .unwrap_or(Value::Null);
    let answered = reason == "answered";
    let chat = if payload.get("chat").is_some_and(|v| !v.is_null()) {
        "in the chat"
    } else {
        "in the manager chat"
    };
    let where_str = if by == Some("telegram") {
        Some("on Telegram")
    } else if answered && by == Some("waiting") {
        Some("in Waiting on you")
    } else if answered {
        Some(chat)
    } else {
        None
    };
    let note = match where_str {
        Some(w) => format!("Answered {w}"),
        None if reason == EXPIRED_REASON => EXPIRED_NOTE.to_owned(),
        None if reason == super::waiting_cards::WITHDRAWN_REASON => super::waiting_cards::WITHDRAWN_NOTE.to_owned(),
        None => "No longer waiting".to_owned(),
    };
    let mut answer = json!({
        "by": if answered { "user" } else { "ppm" },
        "channel": if by == Some("telegram") { "telegram" } else { "chat" },
        "at": now,
        "note": note,
    });
    if answered {
        answer["approved"] = json!(approved);
    }
    cas(db, &card_id, "open", "resolved", Some(&answer), now).map(Some)
}

pub async fn resolve_open_request_card(
    s: &Server,
    session_ids: &[String],
    request_id: &str,
    approved: bool,
    reason: &str,
    by: Option<&str>,
) -> Result<bool, String> {
    if by == Some("assistant_card") || request_id.is_empty() || session_ids.is_empty() {
        return Ok(false);
    }
    let sids = session_ids.to_vec();
    let req = request_id.to_owned();
    let rsn = reason.to_owned();
    let actor = by.map(str::to_owned);
    let now = jiff::Timestamp::now().as_millisecond();
    let moved = crate::api::db(s.clone(), move |db| {
        let refs: Vec<&str> = sids.iter().map(String::as_str).collect();
        Ok(resolve_open_request_card_in_db(db, &refs, &req, approved, &rsn, actor.as_deref(), now)?)
    })
    .await
    .map_err(|e| e.1)?;
    announce_moved(s, moved).await
}

/// Announces a mirror the write moved; `Ok(false)` when no open mirror was there to move.
async fn announce_moved(s: &Server, moved: Option<Moved>) -> Result<bool, String> {
    match moved {
        Some(Moved { ok: true, card: Some(card), waiting_moved }) => {
            announce(s, &card, waiting_moved, "changed").await;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Persists an `open -> answered` transition for a mirrored HTTP `assistant_card` whose caller
/// timed out or disconnected after the actor had already started writing to the provider.
pub(crate) fn answer_open_request_card_in_db(
    db: &mut Connection,
    session_ids: &[&str],
    request_id: &str,
    approved: bool,
    now: i64,
) -> rusqlite::Result<Option<Moved>> {
    if request_id.is_empty() || session_ids.is_empty() {
        return Ok(None);
    }
    let aliases = session_aliases(db, session_ids)?;
    if aliases.is_empty() {
        return Ok(None);
    }
    let placeholders = std::iter::repeat_n("?", aliases.len())
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT id FROM assistant_cards \
         WHERE status='open' AND session_id IN ({placeholders}) \
           AND json_extract(payload_json, '$.requestId')=? \
         ORDER BY created_at DESC LIMIT 1"
    );
    let mut bind: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(aliases.len() + 1);
    for a in &aliases {
        bind.push(a);
    }
    bind.push(&request_id);
    let found: Option<String> = db.query_row(&sql, bind.as_slice(), |r| r.get(0)).optional()?;
    let Some(card_id) = found else {
        return Ok(None);
    };
    let answer = json!({
        "by": "user",
        "channel": "ppm",
        "at": now,
        "approved": approved,
    });
    cas(db, &card_id, "open", "answered", Some(&answer), now).map(Some)
}

pub async fn answer_open_request_card(
    s: &Server,
    session_ids: &[String],
    request_id: &str,
    approved: bool,
) -> Result<bool, String> {
    if request_id.is_empty() || session_ids.is_empty() {
        return Ok(false);
    }
    let sids = session_ids.to_vec();
    let req = request_id.to_owned();
    let now = jiff::Timestamp::now().as_millisecond();
    let moved = crate::api::db(s.clone(), move |db| {
        let refs: Vec<&str> = sids.iter().map(String::as_str).collect();
        #[cfg(test)]
        if tests::fail_request_card_write(&req) {
            return Err(rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY), Some("database is locked".into())).into());
        }
        Ok(answer_open_request_card_in_db(db, &refs, &req, approved, now)?)
    })
    .await
    .map_err(|e| e.1)?;
    announce_moved(s, moved).await
}

/// Deletes closed, non-pending cards older than `before` (TS `assistant-cards-db.ts::pruneOldCardRows`).
pub fn prune_old_card_rows(db: &Connection, before: i64) -> rusqlite::Result<usize> {
    db.execute(
        "DELETE FROM assistant_cards WHERE created_at < ?1 AND status <> 'open' AND wake <> 'pending' AND NOT EXISTS(SELECT 1 FROM assistant_card_replies rr WHERE rr.card_id=assistant_cards.id AND rr.state!='closed')",
        [before],
    )
}

/// Settles open `approval` or `question` cards whose request is no longer live after a restart
/// (TS `assistant-card-actions.ts:144-154::sweepGoneRequestCards`).
///
/// `live_state(session_id)` returns `Some((showing_request_id, queued_cards))` when the chat is
/// live, or `None` otherwise. Matches TS's predicate: a card is preserved when its session is live
/// and either shows the same `requestId` OR has any queued card (`queued_cards > 0`), since queued
/// request IDs are not visible through `liveState`.
pub fn sweep_gone_request_cards<F>(
    db: &mut Connection,
    now: i64,
    mut live_state: F,
) -> rusqlite::Result<Vec<Value>>
where
    F: FnMut(&str) -> Option<(Option<String>, usize)>,
{
    let rows: Vec<(String, Option<String>, Option<String>)> = {
        let mut stmt = db.prepare(
            "SELECT id, session_id, payload_json FROM assistant_cards \
             WHERE status = 'open' AND kind IN ('approval', 'question') \
             ORDER BY created_at, kind, rowid",
        )?;
        let collected = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        collected
    };
    let answer = json!({
        "by": "ppm",
        "channel": "ppm",
        "at": now,
        "note": "No longer waiting",
    });
    let mut swept = Vec::new();
    for (id, session_id, payload_json) in rows {
        let payload = payload_json.as_deref().and_then(|raw| serde_json::from_str::<Value>(raw).ok());
        // A deferred card (a script schedule) is never in a chat's slot and outlives a restart: its own store closes
        // its mirror when it ends.
        if payload.as_ref().is_some_and(|p| p["answerInPpm"] == "review_in_ppm") {
            continue;
        }
        let request_id = payload.and_then(|v| v.get("requestId").and_then(Value::as_str).map(str::to_owned));
        let keep = session_id.as_deref().and_then(&mut live_state).is_some_and(
            |(showing, queued)| {
                queued > 0 || (showing.is_some() && showing == request_id)
            },
        );
        if keep {
            continue;
        }
        let moved = cas(db, &id, "open", "gone", Some(&answer), now)?;
        if moved.ok {
            if let Some(card) = moved.card {
                swept.push(card);
            }
        }
    }
    Ok(swept)
}

#[cfg(test)]
pub(crate) fn memory_db() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE projects(name TEXT, path TEXT);").unwrap();
    db.execute_batch(include_str!("schema.sql")).unwrap();
    db
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    #[test]
    fn undo_single_report_never_reopens_a_user_dismissed_decision() {
        for kind in ["done", "failed", "needs_decision", "approval", "rules_change"] {
            let card = serde_json::json!({"kind":kind,"status":"dismissed","answer":{"by":"user"}});
            assert_eq!(restorable(&card), matches!(kind, "done" | "failed"));
            let mut answered = card.clone(); answered["status"] = serde_json::json!("answered");
            assert!(!restorable(&answered));
        }
    }

    /// TS `insertCardRow` + `create`'s status: every column as given, `open` (a `rules_note` is `info`), and an unknown
    /// kind refused with nothing stored.
    #[test]
    fn insert_stores_a_card_as_given_and_refuses_an_unknown_kind() {
        let db = memory_db();
        let payload = json!({"detected":true,"tasks":[],"projectName":"demo"});
        let card = |kind| NewCardRow {
            kind,
            project_key: Some("/work/demo"),
            session_id: Some("mgr-1"),
            title: "Handed-off work stalled",
            body: "Body",
            payload: &payload,
            wake: "none",
            at: 42,
        };
        let id = insert(&db, &card("needs_decision")).unwrap();
        let row: (String, String, String, String, String, String, String, String, i64, i64) = db
            .query_row(
                "SELECT kind,project_key,session_id,title,body,payload_json,status,wake,created_at,updated_at FROM assistant_cards WHERE id=?",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?)),
            )
            .unwrap();
        assert_eq!(
            row,
            (
                "needs_decision".into(),
                "/work/demo".into(),
                "mgr-1".into(),
                "Handed-off work stalled".into(),
                "Body".into(),
                payload.to_string(),
                "open".into(),
                "none".into(),
                42,
                42
            )
        );
        let note = insert(&db, &card("rules_note")).unwrap();
        assert_eq!(db.query_row("SELECT status FROM assistant_cards WHERE id=?", [&note], |r| r.get::<_, String>(0)).unwrap(), "info");
        assert!(insert(&db, &card("bogus")).unwrap_err().to_string().contains("Unknown card kind \"bogus\""));
        assert_eq!(db.query_row("SELECT count(*) FROM assistant_cards", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
    }

    /// TS b9e6b0a36 (a): a restart settles the copies of requests that died with it, but a deferred card (a script
    /// schedule allowed only in PPM) outlives it, so its copy stays open.
    #[test]
    fn a_restart_keeps_a_deferred_cards_copy_open() {
        let mut db = memory_db();
        for (id, payload) in [
            ("deferred", json!({"requestId":"deferred-1","answerInPpm":"review_in_ppm"})),
            ("provider", json!({"requestId":"r1"})),
        ] {
            db.execute(
                "INSERT INTO assistant_cards(id,kind,session_id,title,body,payload_json,status,wake,created_at,updated_at) VALUES(?1,'approval','s1','Card','',?2,'open','none',1,1)",
                params![id, payload.to_string()],
            )
            .unwrap();
        }
        let swept = sweep_gone_request_cards(&mut db, 10, |_| None).unwrap();
        let ids: Vec<&str> = swept.iter().filter_map(|c| c["id"].as_str()).collect();
        assert_eq!(ids, vec!["provider"]);
        assert_eq!(read(&db, "deferred").unwrap().unwrap()["status"], "open");
        assert_eq!(read(&db, "provider").unwrap().unwrap()["status"], "gone");
    }

    /// Request id → how many of its next `answer_open_request_card` writes fail as SQLite `database is locked`.
    pub(crate) static FAIL_REQUEST_CARD_WRITES: std::sync::Mutex<Option<std::collections::HashMap<String, u32>>> =
        std::sync::Mutex::new(None);

    pub(crate) fn fail_request_card_writes(request_id: &str, times: u32) {
        FAIL_REQUEST_CARD_WRITES.lock().unwrap().get_or_insert_with(Default::default).insert(request_id.to_owned(), times);
    }

    /// Request id → how many of its writes `fail_request_card_write` has refused so far.
    static REFUSED_REQUEST_CARD_WRITES: std::sync::Mutex<Option<std::collections::HashMap<String, u32>>> = std::sync::Mutex::new(None);

    pub(crate) fn fail_request_card_write(request_id: &str) -> bool {
        let mut map = FAIL_REQUEST_CARD_WRITES.lock().unwrap();
        let Some(left) = map.as_mut().and_then(|m| m.get_mut(request_id)).filter(|n| **n > 0) else { return false };
        *left -= 1;
        *REFUSED_REQUEST_CARD_WRITES.lock().unwrap().get_or_insert_with(Default::default).entry(request_id.to_owned()).or_default() += 1;
        true
    }

    pub(crate) fn refused_request_card_writes(request_id: &str) -> u32 {
        REFUSED_REQUEST_CARD_WRITES.lock().unwrap().as_ref().and_then(|m| m.get(request_id).copied()).unwrap_or(0)
    }

    #[test]
    fn resolve_open_request_card_scopes_by_session_and_codex_alias() {
        let mut db = memory_db();
        db.execute_batch("CREATE TABLE codex_sessions(id TEXT PRIMARY KEY, thread_id TEXT);").unwrap();
        db.execute("INSERT INTO codex_sessions(id, thread_id) VALUES('sess-a', 'thread-a')", []).unwrap();
        let insert = "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, payload_json, created_at, updated_at) \
                      VALUES(?1, 'approval', '/proj', ?2, 'Run command', 'Body', 'open', ?3, ?4, ?4)";
        // sess-a card is older (created_at=100); sess-b card shares the exact same requestId and is NEWER (created_at=200).
        db.execute(insert, params!["card-a", "sess-a", json!({"requestId":"dup-req-42"}).to_string(), 100]).unwrap();
        db.execute(insert, params!["card-b", "sess-b", json!({"requestId":"dup-req-42"}).to_string(), 200]).unwrap();

        // Empty session scope resolves nothing.
        assert!(resolve_open_request_card_in_db(&mut db, &[], "dup-req-42", false, "answered", Some("ws"), 300).unwrap().is_none());

        // Resolving via sess-a's migrated canonical thread_id resolves ONLY card-a, leaving newer card-b untouched.
        let moved_a = resolve_open_request_card_in_db(&mut db, &["thread-a"], "dup-req-42", false, "answered", Some("ws"), 500)
            .unwrap()
            .expect("card-a must resolve via thread-a alias");
        assert!(moved_a.ok);
        let card_a = read(&db, "card-a").unwrap().unwrap();
        let card_b = read(&db, "card-b").unwrap().unwrap();
        assert_eq!(card_a["status"], "resolved");
        assert_eq!(card_a["answer"]["approved"], false);
        assert_eq!(card_a["answer"]["note"], "Answered in the manager chat");
        assert_eq!(card_b["status"], "open");
        assert!(card_b["answer"].is_null());

        // Resolving via sess-b resolves card-b with its own independent decision.
        let moved_b = resolve_open_request_card_in_db(&mut db, &["sess-b"], "dup-req-42", true, "answered", Some("ws"), 600)
            .unwrap()
            .expect("card-b must resolve for sess-b");
        assert!(moved_b.ok);
        let card_b_after = read(&db, "card-b").unwrap().unwrap();
        assert_eq!(card_b_after["status"], "resolved");
        assert_eq!(card_b_after["answer"]["approved"], true);

        // A database change answered on the Waiting-on-you card says where, never "in the chat".
        db.execute(insert, params!["card-c", "sess-c", json!({"requestId":"db-req-7"}).to_string(), 700]).unwrap();
        resolve_open_request_card_in_db(&mut db, &["sess-c"], "db-req-7", true, "answered", Some("waiting"), 800).unwrap().expect("card-c resolves");
        assert_eq!(read(&db, "card-c").unwrap().unwrap()["answer"]["note"], "Answered in Waiting on you");
    }

    #[test]
    fn sweep_gone_request_cards_marks_unmatched_approval_and_question_gone_and_preserves_others() {
        let mut db = memory_db();
        let insert = "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, payload_json, answer_json, created_at, updated_at) \
                      VALUES(?1, ?2, '/proj', ?3, 'Title', 'Body', ?4, ?5, ?6, ?7, ?7)";
        // Unmatched open approval & question -> must move to gone.
        db.execute(insert, params!["c-appr-dead", "approval", "s-dead", "open", json!({"requestId":"r-dead-1"}).to_string(), None::<String>, 100]).unwrap();
        db.execute(insert, params!["c-q-dead", "question", "s-dead", "open", json!({"requestId":"r-dead-2"}).to_string(), None::<String>, 200]).unwrap();
        // Live open approval matching the shown requestId -> must stay open.
        db.execute(insert, params!["c-appr-live", "approval", "s-live", "open", json!({"requestId":"r-live"}).to_string(), None::<String>, 300]).unwrap();
        // Open question with a DIFFERENT requestId in a live session that has queuedCards > 0 -> must stay open (TS assistant-card-actions.ts:149).
        db.execute(insert, params!["c-q-queued-other", "question", "s-queued", "open", json!({"requestId":"r-different-id"}).to_string(), None::<String>, 350]).unwrap();
        // Open question with mismatched requestId in a live session with queuedCards == 0 -> must move to gone.
        db.execute(insert, params!["c-q-live-mismatch", "question", "s-live", "open", json!({"requestId":"r-stale-in-live"}).to_string(), None::<String>, 360]).unwrap();
        // Non-request open cards -> must stay open.
        db.execute(insert, params!["c-dec-open", "needs_decision", "s-dead", "open", "{}", None::<String>, 400]).unwrap();
        db.execute(insert, params!["c-urg-open", "urgent", "s-dead", "open", "{}", None::<String>, 500]).unwrap();
        // Already resolved question card -> must keep its original answer untouched.
        let orig_ans = json!({"by":"user","channel":"chat","at":550,"approved":true,"note":"Answered in the chat"}).to_string();
        db.execute(insert, params!["c-q-resolved", "question", "s-dead", "resolved", json!({"requestId":"r-done"}).to_string(), Some(&orig_ans), 600]).unwrap();

        let swept = sweep_gone_request_cards(&mut db, 9999, |sid| match sid {
            "s-live" => Some((Some("r-live".into()), 0)),
            "s-queued" => Some((Some("r-front-other".into()), 1)),
            _ => None,
        })
        .unwrap();
        let swept_ids: Vec<&str> = swept.iter().filter_map(|c| c["id"].as_str()).collect();
        assert_eq!(swept_ids, vec!["c-appr-dead", "c-q-dead", "c-q-live-mismatch"]);

        for id in ["c-appr-dead", "c-q-dead", "c-q-live-mismatch"] {
            let c = read(&db, id).unwrap().unwrap();
            assert_eq!(c["status"], "gone");
            assert_eq!(c["updatedAt"], 9999);
            assert_eq!(c["answer"], json!({"by":"ppm","channel":"ppm","at":9999,"note":"No longer waiting"}));
        }
        assert_eq!(read(&db, "c-appr-live").unwrap().unwrap()["status"], "open");
        assert_eq!(read(&db, "c-q-queued-other").unwrap().unwrap()["status"], "open");
        assert_eq!(read(&db, "c-dec-open").unwrap().unwrap()["status"], "open");
        assert_eq!(read(&db, "c-urg-open").unwrap().unwrap()["status"], "open");
        let resolved = read(&db, "c-q-resolved").unwrap().unwrap();
        assert_eq!(resolved["status"], "resolved");
        assert_eq!(resolved["answer"]["at"], 550);
    }

    #[test]
    fn prune_old_card_rows_deletes_only_expired_closed_non_pending_cards() {
        let db = memory_db();
        let insert = "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, wake, payload_json, created_at, updated_at) \
                      VALUES(?1, 'needs_decision', '/proj', 's1', 'T', 'B', ?2, ?3, '{}', ?4, ?4)";
        let now = 200 * 24 * 60 * 60 * 1000_i64;
        let old = now - CARD_RETENTION_MS - 1000;
        let fresh = now - 1000;
        db.execute(insert, params!["old-answered", "answered", "none", old]).unwrap();
        db.execute(insert, params!["old-open", "open", "none", old]).unwrap();
        db.execute(insert, params!["old-pending", "answered", "pending", old]).unwrap();
        db.execute(insert, params!["fresh-answered", "answered", "none", fresh]).unwrap();

        let pruned = prune_old_card_rows(&db, now - CARD_RETENTION_MS).unwrap();
        assert_eq!(pruned, 1);
        assert!(read(&db, "old-answered").unwrap().is_none());
        assert!(read(&db, "old-open").unwrap().is_some());
        assert!(read(&db, "old-pending").unwrap().is_some());
        assert!(read(&db, "fresh-answered").unwrap().is_some());
    }

    #[test]
    fn a_failed_read_is_an_error_not_an_empty_list() {
        let db = memory_db();
        let insert = "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, wake, payload_json, answer_json, created_at, updated_at) \
                      VALUES(?1, 'needs_decision', '/proj', 's1', 'T', 'B', 'answered', 'none', '{}', ?2, 1, 1)";
        // Nothing answered yet: a genuine empty result.
        assert!(list_user_answered(&db, 10).unwrap().is_empty());
        db.execute(insert, params!["good", r#"{"by":"user","at":5}"#]).unwrap();
        assert_eq!(list_user_answered(&db, 10).unwrap().len(), 1);
        // One legacy row with a malformed answer: SQLite's json_extract fails, and so does the read.
        db.execute(insert, params!["bad", "{bad"]).unwrap();
        assert!(list_user_answered(&db, 10).is_err());
        // A prefix that cannot be an id is still an empty result, not a failure.
        assert!(list_with_id_prefix(&db, "zz", 5).unwrap().is_empty());
    }
}

#[cfg(test)]
mod follow_up_round_tests {
    use super::*;

    fn card(db: &Connection, id: &str, status: &str, answer: Option<&str>) {
        db.execute(
            "INSERT INTO assistant_cards(id,kind,title,body,status,answer_json,outbound,wake,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?)",
            params![id, "needs_decision", "T", "B", status, answer, "sent", "none", 1, 1],
        )
        .unwrap();
    }

    fn round(id: &str, state: Option<&str>, at: i64) -> Value {
        let mut r = json!({"id": id, "text": if state.is_some() { "" } else { "answer" }, "truncated": false, "at": at, "reply": format!("reply {id}")});
        if let Some(s) = state {
            r["state"] = json!(s);
        }
        r
    }

    fn ids(db: &Connection, id: &str) -> Vec<String> {
        let c = read(db, id).unwrap().unwrap();
        c["followUps"].as_array().map(|a| a.iter().map(|r| r["id"].as_str().unwrap_or_default().to_owned()).collect()).unwrap_or_default()
    }

    #[test]
    fn a_card_keeps_its_newest_ten_rounds_and_a_waiting_one_goes_last() {
        let db = memory_db();
        card(&db, "c", "answered", Some(r#"{"by":"user","channel":"ppm","at":1}"#));
        set_follow_up(&db, "c", &round("w", Some("waiting"), 1), 2).unwrap();
        for i in 0..11 {
            set_follow_up(&db, "c", &round(&format!("r{i}"), None, 10 + i), 20).unwrap();
        }
        let kept = ids(&db, "c");
        assert_eq!(kept.len(), CARD_FOLLOWUP_ROUNDS_MAX);
        assert_eq!(kept[0], "w", "the waiting round stays, in its place");
        assert_eq!(kept[1], "r2", "the oldest answered ones went");
        assert_eq!(read(&db, "c").unwrap().unwrap()["followUp"]["id"], "r10", "the latest answer");

        // Its answer comes: replaced in place, not added at the end.
        set_follow_up(&db, "c", &round("w", None, 50), 51).unwrap();
        let c = read(&db, "c").unwrap().unwrap();
        assert_eq!(c["followUps"][0]["text"], "answer");
        assert!(c["followUps"][0].get("state").is_none());
        assert_eq!(c["followUp"]["id"], "w");

        assert!(drop_follow_up_round(&db, "c", "w", 60).unwrap());
        assert!(!drop_follow_up_round(&db, "c", "w", 61).unwrap(), "nothing left to take off");
        assert!(!ids(&db, "c").contains(&"w".to_owned()));
    }

    #[test]
    fn an_older_card_with_one_follow_up_reads_it_as_its_one_round() {
        let db = memory_db();
        let old = json!({"text": "Yes.", "truncated": false, "at": 9, "reply": "go?"});
        card(&db, "c", "answered", Some(&json!({"by": "user", "channel": "ppm", "at": 1, "followUp": old}).to_string()));
        assert_eq!(read(&db, "c").unwrap().unwrap()["followUps"], json!([old]));
        set_follow_up(&db, "c", &round("n", None, 20), 21).unwrap();
        assert_eq!(ids(&db, "c"), ["", "n"], "the old answer stays first");
    }

    #[test]
    fn the_rounds_outlive_a_change_of_status() {
        let mut db = memory_db();
        card(&db, "c", "answered", Some(r#"{"by":"user","channel":"ppm","at":1}"#));
        set_follow_up(&db, "c", &round("a", None, 5), 6).unwrap();
        // Opened again because a reply's words never arrived: the card still shows the other rounds.
        let moved = reopen(&mut db, "c", Some("send it again"), 7).unwrap();
        assert!(moved.ok);
        let c = read(&db, "c").unwrap().unwrap();
        assert_eq!(c["status"], "open");
        assert_eq!(c["followUps"][0]["id"], "a");
        assert_eq!(c["answer"]["note"], "send it again");
        // And answered again: kept beside the new answer.
        assert!(cas(&mut db, "c", "open", "answered", Some(&json!({"by": "user", "channel": "ppm", "at": 8})), 8).unwrap().ok);
        let c = read(&db, "c").unwrap().unwrap();
        assert_eq!(c["followUp"]["id"], "a");
        assert_eq!(c["answer"]["by"], "user");
        assert!(c["answer"].get("followUps").is_none(), "the rounds are shown beside the answer, not in it");
    }

    #[test]
    fn rounds_left_waiting_by_a_restart_are_said_to_have_had_no_answer() {
        let db = memory_db();
        card(&db, "c", "answered", Some(r#"{"by":"user","channel":"ppm","at":1}"#));
        card(&db, "d", "dismissed", None);
        set_follow_up(&db, "c", &round("w", Some("waiting"), 1), 2).unwrap();
        set_follow_up(&db, "c", &round("x", None, 3), 4).unwrap();
        set_follow_up(&db, "d", &round("y", Some("stopped"), 3), 4).unwrap();
        assert_eq!(settle_orphan_waiting_rounds(&db, 10).unwrap(), 1);
        let c = read(&db, "c").unwrap().unwrap();
        assert_eq!(c["followUps"][0]["state"], "unanswered");
        assert!(c["followUps"][1].get("state").is_none());
        assert_eq!(read(&db, "d").unwrap().unwrap()["followUps"][0]["state"], "stopped");
        assert_eq!(settle_orphan_waiting_rounds(&db, 11).unwrap(), 0);
    }
}
