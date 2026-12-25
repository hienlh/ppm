//! The paper book: the papers the user signed in advance (`approval_papers`) and each time one was shown, refused or
//! spent (`approval_paper_uses`).
//!
//! A paper is written only by [`sign`], which `tools::propose` calls after the user's own press on an always-ask card.
//! Nothing edits a paper afterwards except spending one use ([`spend`]) and revoking it ([`revoke`]); there is no tool
//! that changes, moves or copies one. Each check re-reads the row: before a use PPM recomputes the hash of the locked
//! target, checks the signer, channel, span and uses against PPM's limits, and asks [`super::target`] again whether such
//! a call may be signed at all. So no row, however it got there, opens an on-the-spot action or more than PPM's limits.
//! The hash has no secret key: it catches a target edited on its own, not someone who can write the database (who
//! could insert a paper outright); the database itself is the boundary.
use super::target::{self, Target, MAX_SPAN_MS, MAX_USES};
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde_json::{json, Value};

const ID_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const ID_LEN: usize = 10;
/// The channels a signing press may come from: the card in the chat itself (`ws`) or on Telegram. An answer by an AI
/// (`assistant`) never signs, and neither does the card-answer route (`assistant_card`): any holder of the PPM token,
/// an AI chat's shell included, can call it.
pub(crate) const SIGNING_CHANNELS: [&str; 2] = ["ws", "telegram"];

/// One row of the paper book.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Paper {
    pub id: String,
    pub kind: String,
    pub target: Value,
    pub target_sha256: String,
    pub label: String,
    pub chat_id: String,
    pub valid_from: i64,
    pub valid_until: i64,
    pub uses_total: i64,
    pub uses_left: i64,
    pub reason: Option<String>,
    pub proposed_by: String,
    pub signed_by: String,
    pub signed_via: String,
    pub signed_at: i64,
    pub status: String,
    pub revoked_at: Option<i64>,
    pub revoked_by: Option<String>,
}

/// What the user's press signs.
pub(crate) struct NewPaper<'a> {
    pub target: &'a Target,
    pub chat_id: &'a str,
    pub valid_from: i64,
    pub valid_until: i64,
    pub uses: i64,
    pub reason: Option<&'a str>,
    pub proposed_by: &'a str,
    pub signed_via: &'a str,
    pub request_id: Option<&'a str>,
}

/// A new paper number: `P-` and ten characters (50 random bits), hard to guess. Guessing one right still opens only the
/// exact call the user signed, for the chat named on it.
pub(crate) fn new_id() -> String {
    // Bytes 9..16 of a v4 UUID are all random (byte 6 carries the version, byte 8 the variant): 56 bits, 50 used.
    let bytes = uuid::Uuid::new_v4().into_bytes();
    let mut bits: u64 = bytes[9..16].iter().fold(0, |acc, b| (acc << 8) | u64::from(*b));
    let mut out = String::from("P-");
    for _ in 0..ID_LEN {
        out.push(ID_ALPHABET[(bits & 31) as usize] as char);
        bits >>= 5;
    }
    out
}

/// A paper number as the user or an AI may write it (any case), or None when it cannot be one.
pub(crate) fn normalize_id(raw: &str) -> Option<String> {
    let up = raw.trim().to_ascii_uppercase();
    let body = up.strip_prefix("P-")?;
    (body.len() == ID_LEN && body.bytes().all(|b| ID_ALPHABET.contains(&b))).then_some(up)
}

pub(crate) fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// Why a signing request is not one PPM writes, or None. Pure: the tool checks it before the card and again after.
pub(crate) fn invalid_terms(valid_from: i64, valid_until: i64, uses: i64, now: i64) -> Option<String> {
    if !(1..=MAX_USES).contains(&uses) {
        return Some(format!("A paper allows 1 to {MAX_USES} uses."));
    }
    if valid_until <= now {
        return Some("The paper would end before it is signed.".into());
    }
    if valid_from >= valid_until {
        return Some("The paper must start before it ends.".into());
    }
    if valid_until - now > MAX_SPAN_MS {
        return Some("A paper lasts at most 7 days from when it is signed.".into());
    }
    None
}

/// Writes the paper the user's press signed. `signed_via` must be one of the user's own channels.
pub(crate) fn sign(db: &Connection, p: &NewPaper, now: i64) -> rusqlite::Result<Result<Paper, String>> {
    if !SIGNING_CHANNELS.contains(&p.signed_via) {
        return Ok(Err("Only the user's own press in PPM or on Telegram signs a paper.".into()));
    }
    if let Some(why) = invalid_terms(p.valid_from, p.valid_until, p.uses, now) {
        return Ok(Err(why));
    }
    let target_json = p.target.locked.to_string();
    let id = new_id();
    db.execute(
        "INSERT INTO approval_papers(id,kind,target_json,target_sha256,label,chat_id,valid_from,valid_until,uses_total,uses_left,
            reason,proposed_by,signed_by,signed_via,signed_at,request_id,status)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?9,?10,?11,'user',?12,?13,?14,'active')",
        params![
            id, p.target.kind, target_json, sha256_hex(&target_json), p.target.label, p.chat_id, p.valid_from, p.valid_until, p.uses,
            p.reason, p.proposed_by, p.signed_via, now, p.request_id
        ],
    )?;
    Ok(Ok(get(db, &id)?.expect("the paper just written")))
}

fn from_row(r: &Row) -> rusqlite::Result<Paper> {
    let target: String = r.get("target_json")?;
    Ok(Paper {
        id: r.get("id")?,
        kind: r.get("kind")?,
        target: serde_json::from_str(&target).unwrap_or(Value::Null),
        target_sha256: r.get("target_sha256")?,
        label: r.get("label")?,
        chat_id: r.get("chat_id")?,
        valid_from: r.get("valid_from")?,
        valid_until: r.get("valid_until")?,
        uses_total: r.get("uses_total")?,
        uses_left: r.get("uses_left")?,
        reason: r.get("reason")?,
        proposed_by: r.get("proposed_by")?,
        signed_by: r.get("signed_by")?,
        signed_via: r.get("signed_via")?,
        signed_at: r.get("signed_at")?,
        status: r.get("status")?,
        revoked_at: r.get("revoked_at")?,
        revoked_by: r.get("revoked_by")?,
    })
}

pub(crate) fn get(db: &Connection, id: &str) -> rusqlite::Result<Option<Paper>> {
    db.query_row("SELECT * FROM approval_papers WHERE id=?1", [id], from_row).optional()
}

/// Where a paper stands now: `revoked`, `used_up`, `expired`, `not_yet` (its window has not opened) or `active`.
pub(crate) fn state(p: &Paper, now: i64) -> &'static str {
    if p.status != "active" {
        "revoked"
    } else if p.uses_left <= 0 {
        "used_up"
    } else if now >= p.valid_until {
        "expired"
    } else if now < p.valid_from {
        "not_yet"
    } else {
        "active"
    }
}

/// Whether the stored row is still the paper the user signed: its target hashes to the stored hash, may still be
/// signed at all (not on the spot, a signable kind), and its uses stay within PPM's limit.
fn intact(p: &Paper) -> Result<(), String> {
    const TAMPERED: &str = "this paper's record does not match what was signed, so PPM does not honour it";
    if p.signed_by != "user" || !SIGNING_CHANNELS.contains(&p.signed_via.as_str()) {
        return Err(TAMPERED.into());
    }
    if sha256_hex(&p.target.to_string()) != p.target_sha256 || p.uses_total > MAX_USES || p.uses_left > p.uses_total {
        return Err(TAMPERED.into());
    }
    if p.valid_until - p.signed_at > MAX_SPAN_MS {
        return Err(TAMPERED.into());
    }
    let tool = p.target["tool"].as_str().unwrap_or("");
    match target::for_paper(tool, &p.target) {
        Ok(t) if t.kind == p.kind && t.locked == p.target => Ok(()),
        _ => Err("this paper names something no paper may allow".into()),
    }
}

/// Why `chats` cannot present this paper now, or Ok. `chats` are the ids the presenting chat goes by (its own and,
/// when it was renamed, its current one).
pub(crate) fn presentable(p: &Paper, chats: &[String], now: i64) -> Result<(), String> {
    intact(p)?;
    match state(p, now) {
        "active" => {}
        "revoked" => return Err("the paper was revoked".into()),
        "used_up" => return Err("the paper has no uses left".into()),
        "expired" => return Err("the paper has expired".into()),
        _ => return Err("the paper's time window has not opened yet".into()),
    }
    if !chats.iter().any(|c| *c == p.chat_id) {
        return Err("the paper names another chat; only the chat named on it may present it".into());
    }
    Ok(())
}

/// Why this paper does not stand for this call by these chats now, or Ok.
pub(crate) fn decide(p: &Paper, chats: &[String], call: &Target, now: i64) -> Result<(), String> {
    presentable(p, chats, now)?;
    if call.kind != p.kind || !target::covers(&p.target, &call.locked) {
        return Err(format!("the paper allows only {}, not this call", p.label));
    }
    Ok(())
}

/// Spends one use of the paper for this call, in one IMMEDIATE transaction: checked again inside it, so two calls
/// racing for the last use cannot both pass. The uses left afterwards and what the paper allows, or why it was not spent.
pub(crate) fn spend(db: &mut Connection, id: &str, chats: &[String], call: &Target, now: i64) -> rusqlite::Result<Result<(i64, String), String>> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(p) = get(&tx, id)? else { return Ok(Err("no paper has that number".into())) };
    if let Err(why) = decide(&p, chats, call, now) {
        record(&tx, id, chats.first().map_or("", String::as_str), "refused", Some(&call.locked), Some(&why), now)?;
        tx.commit()?;
        return Ok(Err(why));
    }
    let spent = tx.execute(
        "UPDATE approval_papers SET uses_left=uses_left-1
          WHERE id=?1 AND status='active' AND uses_left>0 AND valid_from<=?2 AND valid_until>?2",
        params![id, now],
    )?;
    if spent != 1 {
        tx.commit()?;
        return Ok(Err("the paper has no uses left".into()));
    }
    let left: i64 = tx.query_row("SELECT uses_left FROM approval_papers WHERE id=?1", [id], |r| r.get(0))?;
    record(&tx, id, &p.chat_id, "spent", Some(&call.locked), None, now)?;
    tx.commit()?;
    Ok(Ok((left, p.label)))
}

/// Revokes an active paper; false when it was not active (already revoked, or no such paper). Revoking only takes a
/// power away, so it asks nobody.
pub(crate) fn revoke(db: &Connection, id: &str, by: &str, now: i64) -> rusqlite::Result<bool> {
    let n = db.execute(
        "UPDATE approval_papers SET status='revoked',revoked_at=?2,revoked_by=?3 WHERE id=?1 AND status='active'",
        params![id, now, by],
    )?;
    if n == 1 {
        record(db, id, by, "revoked", None, None, now)?;
    }
    Ok(n == 1)
}

/// One line in the book: `presented`, `refused`, `spent`, `done`, `failed` or `revoked`.
pub(crate) fn record(db: &Connection, id: &str, chat: &str, event: &str, call: Option<&Value>, note: Option<&str>, now: i64) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO approval_paper_uses(paper_id,chat_id,at,event,call_json,note) VALUES(?1,?2,?3,?4,?5,?6)",
        params![id, chat, now, event, call.map(Value::to_string), note.map(|n| n.chars().take(500).collect::<String>())],
    )?;
    Ok(())
}

/// The last `limit` lines of a paper's book, newest first.
pub(crate) fn uses(db: &Connection, id: &str, limit: i64) -> rusqlite::Result<Vec<Value>> {
    let mut st = db.prepare("SELECT chat_id,at,event,call_json,note FROM approval_paper_uses WHERE paper_id=?1 ORDER BY at DESC,id DESC LIMIT ?2")?;
    let rows = st.query_map(params![id, limit], |r| {
        Ok(json!({"chat": r.get::<_, String>(0)?, "at": r.get::<_, i64>(1)?, "event": r.get::<_, String>(2)?, "note": r.get::<_, Option<String>>(4)?}))
    })?;
    rows.collect()
}

/// A paper as the tools and the Assistant read it.
pub(crate) fn view(p: &Paper, now: i64) -> Value {
    json!({
        "paper": p.id, "state": state(p, now), "allows": p.label, "kind": p.kind, "target": p.target, "chat": p.chat_id,
        "validFrom": iso(p.valid_from), "validUntil": iso(p.valid_until), "usesLeft": p.uses_left, "usesTotal": p.uses_total,
        "reason": p.reason, "signedBy": p.signed_by, "signedVia": p.signed_via, "signedAt": iso(p.signed_at),
        "revokedAt": p.revoked_at.map(iso), "revokedBy": p.revoked_by,
    })
}

pub(crate) fn iso(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms).map(|t| t.to_string()).unwrap_or_default()
}

/// The book, newest first: papers still usable, or (`all`) every paper.
pub(crate) fn list(db: &Connection, all: bool, now: i64) -> rusqlite::Result<Vec<Value>> {
    let mut st = db.prepare("SELECT * FROM approval_papers ORDER BY signed_at DESC LIMIT 200")?;
    let papers: Vec<Paper> = st.query_map([], from_row)?.collect::<rusqlite::Result<_>>()?;
    Ok(papers.iter().filter(|p| all || matches!(state(p, now), "active" | "not_yet")).map(|p| view(p, now)).collect())
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
