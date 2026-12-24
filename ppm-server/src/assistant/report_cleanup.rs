//! Cleaning up done and failed report cards: dismissing every report older than some days at once, bringing a batch
//! back, and the expiry that takes a report the user never dismissed out of the waiting counts after
//! `assistant.report_expiry_days` (default 3, 0 = never).
//!
//! Only reports are ever touched here. A decision, an approval, a question, a rules change or a budget card waits for
//! an answer, so the kinds are fixed on the server ([`REPORT_CARD_KINDS`]) and whatever a caller asks for is checked
//! against them: no request, from the pane or from the Assistant, can dismiss anything else.
//!
//! An expired report stays open: it only leaves the counts, the chips and the default "Waiting on you" list. The
//! history still shows it, `GET /cards/open?expired=1` lists it, and it can still be dismissed.
use super::card_store::{self, REPORT_CARD_KINDS};
use rusqlite::{params_from_iter, Connection, TransactionBehavior};
use serde_json::{json, Value};

/// How many days a report waits before it leaves the counts, when the setting was never saved.
pub const DEFAULT_REPORT_EXPIRY_DAYS: i64 = 3;
/// The longest expiry the setting takes.
pub const REPORT_EXPIRY_DAYS_MAX: i64 = 365;
/// The most reports one bulk dismissal changes; a call over it says how many are left.
pub const BULK_DISMISS_MAX: usize = 500;
/// The oldest a "older than" may name, in days.
pub const OLDER_THAN_DAYS_MAX: i64 = 3650;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// The project a card belongs to, as the waiting counts name it: the registered project, else the name it was filed
/// under.
pub(crate) const CARD_PROJECT_SQL: &str =
    "coalesce(p.name, json_extract(CASE WHEN json_valid(c.payload_json) THEN c.payload_json END,'$.projectName'))";

/// The expiry in days as the Assistant's settings hold it: a whole number from 0 to [`REPORT_EXPIRY_DAYS_MAX`], else
/// the default.
pub fn expiry_days_of(assistant_settings: &Value) -> i64 {
    assistant_settings["report_expiry_days"]
        .as_i64()
        .filter(|d| (0..=REPORT_EXPIRY_DAYS_MAX).contains(d))
        .unwrap_or(DEFAULT_REPORT_EXPIRY_DAYS)
}

/// The expiry as saved now. A settings row that cannot be read counts as the default: a broken row must not bring
/// every old report back into the counts.
pub fn expiry_days(db: &Connection) -> i64 {
    super::settings::current(db).map(|s| expiry_days_of(&s)).unwrap_or(DEFAULT_REPORT_EXPIRY_DAYS)
}

/// The time before which an open report has expired, or `None` when reports never expire.
pub fn cutoff_for(days: i64, now: i64) -> Option<i64> {
    (days > 0).then(|| now - days * DAY_MS)
}

pub fn cutoff(db: &Connection, now: i64) -> Option<i64> {
    cutoff_for(expiry_days(db), now)
}

/// An SQL condition (`c` is `assistant_cards`) that keeps every card except a report filed before `cutoff`; empty when
/// nothing expires. The number is ours, never a caller's, so it is written into the text.
pub fn not_expired_sql(cutoff: Option<i64>) -> String {
    match cutoff {
        // A report the user snoozed counts from when it came back, not from when it was filed: a reminder set for next
        // week must not come back already expired.
        Some(at) => format!(" AND NOT (c.kind IN ('done','failed') AND coalesce(c.resurfaced_at,c.created_at)<{at} AND coalesce(json_extract(c.payload_json,'$.wakeStatus'),'')!='exhausted')"),
        None => String::new(),
    }
}

/// Whether `card` is a report that expired at `cutoff`.
pub fn is_expired(card: &Value, cutoff: Option<i64>) -> bool {
    let Some(at) = cutoff else { return false };
    card["status"] == "open"
        && card["payload"]["wakeStatus"] != "exhausted"
        && card["kind"].as_str().is_some_and(|k| REPORT_CARD_KINDS.contains(&k))
        && card["resurfacedAt"].as_i64().or(card["createdAt"].as_i64()).is_some_and(|c| c < at)
}

/// Every card still waiting on the user, as "Waiting on you" lists them: the cards back from a snooze first (the latest
/// back first), then the rest oldest first; `include_expired` keeps the reports that expired too. A snoozed card is not
/// listed (`card_snooze::list_snoozed` lists those).
pub fn list_waiting(db: &Connection, now: i64, include_expired: bool) -> rusqlite::Result<Vec<Value>> {
    let expiry = if include_expired { String::new() } else { not_expired_sql(cutoff(db, now)) };
    // Back from a snooze within the last hours: on top, the latest back first. Older ones take their usual place.
    let back = now - super::card_snooze::REMINDER_ON_TOP_MS;
    let select = crate::chat::remembered_approvals::key_join(
        "SELECT c.*,p.name AS project_name FROM assistant_cards c LEFT JOIN projects p ON p.path=c.project_key",
    );
    let mut stmt = db.prepare(&format!(
        "{select} WHERE c.status='open' AND c.kind IN ({}) AND c.snoozed_until IS NULL{expiry} ORDER BY CASE WHEN c.resurfaced_at>={back} THEN 0 ELSE 1 END,CASE WHEN c.resurfaced_at>={back} THEN -c.resurfaced_at END,c.created_at,c.kind,c.rowid",
        super::cards::WAITING_KINDS_SQL
    ))?;
    let mut cards = stmt.query_map([], super::cards::render)?.collect::<rusqlite::Result<Vec<_>>>()?;
    for card in &mut cards { super::card_reply_requests::attach(db,card)?; }
    Ok(cards)
}

/// Who asked for a bulk change: the user from PPM, or the PPM Assistant in a turn the user spoke in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum By {
    User,
    Assistant,
}

impl By {
    fn by(self) -> &'static str {
        match self {
            By::User => "user",
            By::Assistant => "assistant",
        }
    }
    fn channel(self) -> &'static str {
        match self {
            By::User => "ppm",
            By::Assistant => "chat",
        }
    }
}

/// A bulk dismissal, checked.
#[derive(Clone, Debug, PartialEq)]
pub struct DismissRequest {
    pub older_than_days: i64,
    pub project: Option<String>,
    pub kinds: Vec<&'static str>,
    pub dry_run: bool,
}

/// Reads a bulk dismissal from a request body or tool arguments: `olderThan` (days, 0 to [`OLDER_THAN_DAYS_MAX`]),
/// `project` (a name), `kinds` (`done` and/or `failed`; both when left out) and `dryRun`. Any other kind is refused,
/// not dropped: a caller asking for decisions to go must hear that they do not.
pub fn parse_request(args: &Value) -> Result<DismissRequest, String> {
    let older_than_days = match args.get("olderThan") {
        Some(v) => v
            .as_f64()
            .filter(|n| n.fract() == 0.0 && (0.0..=OLDER_THAN_DAYS_MAX as f64).contains(n))
            .map(|n| n as i64)
            .ok_or_else(|| format!("`olderThan` is a whole number of days from 0 to {OLDER_THAN_DAYS_MAX}."))?,
        None => return Err("`olderThan` (days) is required.".into()),
    };
    let project = match args.get("project") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() && s.encode_utf16().count() <= 200 => Some(s.trim().to_owned()),
        Some(_) => return Err("`project` is a project's name.".into()),
    };
    let kinds = match args.get("kinds") {
        None | Some(Value::Null) => REPORT_CARD_KINDS.to_vec(),
        Some(Value::Array(items)) if !items.is_empty() => {
            let mut kinds = Vec::new();
            for item in items {
                let Some(kind) = item.as_str().and_then(|k| REPORT_CARD_KINDS.iter().find(|r| **r == k)) else {
                    return Err(format!(
                        "`kinds` takes only done and failed: {} is not a report, and only reports can be dismissed in bulk.",
                        item
                    ));
                };
                if !kinds.contains(kind) {
                    kinds.push(*kind);
                }
            }
            kinds
        }
        Some(_) => return Err("`kinds` is a list of done and/or failed.".into()),
    };
    let dry_run = match args.get("dryRun") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("`dryRun` is true or false.".into()),
    };
    Ok(DismissRequest { older_than_days, project, kinds, dry_run })
}

/// What a bulk dismissal did (or, as a dry run, would do).
#[derive(Debug, Default)]
pub struct Dismissed {
    /// The cards changed, as they are now (for a dry run: as they are, still open).
    pub cards: Vec<Value>,
    /// Whether each changed card waited before, for the announcements.
    pub waiting_moved: Vec<bool>,
    /// Reports that match but were left for a later call ([`BULK_DISMISS_MAX`]).
    pub left: usize,
    /// The batch the dismissed cards carry, to bring them back together.
    pub batch: Option<String>,
}

/// Dismisses every open report of `req.kinds` filed more than `req.older_than_days` days before `now` (in
/// `req.project` only, when named), oldest first, at most [`BULK_DISMISS_MAX`]. Each card keeps who did it and its
/// batch in its answer, so Restore brings it back.
pub fn dismiss_reports(db: &mut Connection, req: &DismissRequest, by: By, now: i64) -> rusqlite::Result<Dismissed> {
    let before = now - req.older_than_days * DAY_MS;
    // Only report kinds, whatever the request held: `parse_request` already refused others, and this is the line that
    // makes sure no decision can ever be named here.
    let kinds: Vec<&str> = req.kinds.iter().copied().filter(|k| REPORT_CARD_KINDS.contains(k)).collect();
    if kinds.is_empty() {
        return Ok(Dismissed::default());
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let marks = vec!["?"; kinds.len()].join(",");
    let mut args: Vec<rusqlite::types::Value> = kinds.iter().map(|k| rusqlite::types::Value::Text((*k).to_owned())).collect();
    args.push(rusqlite::types::Value::Integer(before));
    let project_clause = match &req.project {
        Some(p) => {
            args.push(rusqlite::types::Value::Text(p.clone()));
            format!(" AND {CARD_PROJECT_SQL}=?")
        }
        None => String::new(),
    };
    let ids: Vec<String> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT c.id FROM assistant_cards c LEFT JOIN projects p ON p.path=c.project_key \
             WHERE c.status='open' AND c.kind IN ({marks}) AND c.created_at<?{project_clause} ORDER BY c.created_at,c.rowid"
        ))?;
        let rows = stmt.query_map(params_from_iter(args.iter()), |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
        rows
    };
    let left = ids.len().saturating_sub(BULK_DISMISS_MAX);
    let mut out = Dismissed { left, ..Default::default() };
    if req.dry_run {
        for id in ids.iter().take(BULK_DISMISS_MAX) {
            if let Some(card) = card_store::read(&tx, id)? {
                out.cards.push(card);
            }
        }
        return Ok(out);
    }
    let batch = uuid::Uuid::new_v4().to_string();
    let days = req.older_than_days;
    let who = if by == By::Assistant { " by the PPM Assistant" } else { "" };
    let note = format!("Dismissed{who} with the other reports older than {days} day{}", if days == 1 { "" } else { "s" });
    for id in ids.iter().take(BULK_DISMISS_MAX) {
        let mut bulk = json!({"batch": batch, "olderThanDays": req.older_than_days, "by": by.by()});
        if let Some(p) = &req.project {
            bulk["project"] = json!(p);
        }
        let answer = json!({"by": by.by(), "channel": by.channel(), "at": now, "note": note, "bulk": bulk});
        let moved = card_store::cas_in(&tx, id, "open", "dismissed", Some(&answer), now)?;
        if let (true, Some(card)) = (moved.ok, moved.card) {
            out.cards.push(card);
            out.waiting_moved.push(moved.waiting_moved);
        }
    }
    tx.commit()?;
    out.batch = Some(batch);
    Ok(out)
}

/// Whether a dismissed card was dismissed in bulk (and so may be brought back).
pub fn dismissed_in_bulk(card: &Value) -> bool {
    card["status"] == "dismissed" && card["answer"]["bulk"]["batch"].is_string()
}

/// What a bulk restore did: the cards brought back, and the ids it could not (gone, answered since, or never
/// dismissed in bulk).
#[derive(Debug, Default)]
pub struct Restored {
    pub cards: Vec<Value>,
    pub waiting_moved: Vec<bool>,
    pub skipped: Vec<String>,
}

/// Brings back reports a bulk dismissal took away: every card of `batch`, or the cards named by `ids`. A card the user
/// dismissed one by one, or one that changed since, stays as it is.
pub fn restore_reports(db: &mut Connection, ids: &[String], batch: Option<&str>, now: i64) -> rusqlite::Result<Restored> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut wanted: Vec<String> = ids.to_vec();
    if let Some(batch) = batch {
        let mut stmt = tx.prepare(
            "SELECT id FROM assistant_cards WHERE status='dismissed' AND json_valid(answer_json) \
             AND json_extract(answer_json,'$.bulk.batch')=?1 ORDER BY created_at,rowid",
        )?;
        for id in stmt.query_map([batch], |r| r.get::<_, String>(0))? {
            let id = id?;
            if !wanted.contains(&id) {
                wanted.push(id);
            }
        }
    }
    let mut out = Restored::default();
    for id in wanted.iter().take(BULK_DISMISS_MAX) {
        let Some(card) = card_store::read(&tx, id)? else {
            out.skipped.push(id.clone());
            continue;
        };
        if !dismissed_in_bulk(&card) {
            out.skipped.push(id.clone());
            continue;
        }
        let moved = card_store::cas_in(&tx, id, "dismissed", "open", None, now)?;
        match (moved.ok, moved.card) {
            (true, Some(card)) => {
                // An open report is in the counts again (unless it has expired meanwhile: the counts are re-read anyway).
                out.waiting_moved.push(true);
                out.cards.push(card);
            }
            _ => out.skipped.push(id.clone()),
        }
    }
    tx.commit()?;
    Ok(out)
}

/// Card ids for a restore, from a request body or tool arguments: `cards` (ids, whole) and/or `batch`.
pub fn parse_restore(args: &Value) -> Result<(Vec<String>, Option<String>), String> {
    let mut ids = Vec::new();
    match args.get("cards") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) if items.len() <= BULK_DISMISS_MAX => {
            for item in items {
                let Some(id) = item.as_str().filter(|s| s.len() == 36 && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')) else {
                    return Err("`cards` holds whole card ids, as a dismissal returned them.".into());
                };
                if !ids.iter().any(|i| i == id) {
                    ids.push(id.to_owned());
                }
            }
        }
        Some(_) => return Err(format!("`cards` is a list of at most {BULK_DISMISS_MAX} card ids.")),
    }
    let batch = match args.get("batch") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.len() == 36 && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') => Some(s.clone()),
        Some(_) => return Err("`batch` is the batch id a dismissal returned.".into()),
    };
    if ids.is_empty() && batch.is_none() {
        return Err("Name the cards to bring back (`cards`) or the batch (`batch`).".into());
    }
    Ok((ids, batch))
}

/// The answer a bulk dismissal gives, to the pane and to the Assistant: how many, their ids, and the batch.
pub fn dismissed_json(d: &Dismissed, dry_run: bool) -> Value {
    let ids: Vec<&Value> = d.cards.iter().map(|c| &c["id"]).collect();
    let mut out = json!({"count": d.cards.len(), "ids": ids, "left": d.left, "dryRun": dry_run});
    if let Some(b) = &d.batch {
        out["batch"] = json!(b);
    }
    out
}

// ── The PPM Assistant's tools ─────────────────────────────────────────────────────────────────────────────────────

/// `card_dismiss_reports` on `/api/assistant-mcp`.
pub(crate) const DISMISS_TOOL: &str = "card_dismiss_reports";
/// `card_restore_reports` on `/api/assistant-mcp`.
pub(crate) const RESTORE_TOOL: &str = "card_restore_reports";

pub(crate) const NOT_USER_TURN: &str = "Only in a turn the user spoke in: PPM started this turn and the user has not written in it. Tell the user how many old reports wait and let them say so.";

/// Protection: direct. Dismissing a report decides nothing and every card can be brought back, so no card asks; but
/// only in a turn the user spoke in, so a turn PPM started on its own never clears the user's reports.
pub(crate) async fn call_dismiss(s: &crate::Server, caller: &str, args: &Value) -> Result<Value, String> {
    let self_id = s.chats.assistant_canonical(caller);
    if !s.assistant_provenance.user_spoke_in_turn(&self_id) {
        return Err(NOT_USER_TURN.into());
    }
    let mut req = parse_request(args)?;
    let dry_run = req.dry_run;
    let args = args.clone();
    let out: Result<Dismissed, String> = crate::api::db(s.clone(), move |db| {
        if let Some(raw) = args.get("project").filter(|v| !v.is_null()) {
            let mut st = db.prepare("SELECT name,path FROM projects WHERE name!='__assistant__' ORDER BY sort_order,rowid")?;
            let list: Vec<super::project_scope::Listed> = st
                .query_map([], |r| Ok(super::project_scope::Listed { name: r.get(0)?, path: r.get(1)? }))?
                .collect::<rusqlite::Result<_>>()?;
            match super::project_scope::resolve_in(raw, &list) {
                Ok(p) => req.project = Some(p.name.clone()),
                Err(e) => return Ok(Err(e)),
            }
        }
        let now = jiff::Timestamp::now().as_millisecond();
        Ok(Ok(dismiss_reports(db, &req, By::Assistant, now)?))
    })
    .await
    .map_err(|e| e.1)?;
    let done = out?;
    if !dry_run {
        super::cards::announce_cleanup(s, &done.cards, "changed").await;
    }
    let mut answer = dismissed_json(&done, dry_run);
    answer["note"] = json!(if dry_run {
        "Nothing was dismissed: this was a dry run. Only done and failed reports are ever dismissed; decisions, approvals, questions, rules changes and budget cards always stay."
    } else if done.cards.is_empty() {
        "No report matched, so nothing was dismissed."
    } else {
        "Dismissed. Only done and failed reports are ever dismissed. The user can bring any back with Restore on the card, and card_restore_reports with this batch brings them all back."
    });
    Ok(answer)
}

/// Protection: direct, in any turn. It only undoes a bulk dismissal: a card the user dismissed one by one stays.
pub(crate) async fn call_restore(s: &crate::Server, args: &Value) -> Result<Value, String> {
    let (ids, batch) = parse_restore(args)?;
    let out = crate::api::db(s.clone(), move |db| {
        Ok(restore_reports(db, &ids, batch.as_deref(), jiff::Timestamp::now().as_millisecond())?)
    })
    .await
    .map_err(|e| e.1)?;
    super::cards::announce_cleanup(s, &out.cards, "changed").await;
    let ids: Vec<&Value> = out.cards.iter().map(|c| &c["id"]).collect();
    Ok(json!({
        "count": out.cards.len(),
        "ids": ids,
        "skipped": out.skipped,
        "note": "Brought back cards wait in Waiting on you again (unless older than the report expiry). A skipped card was not dismissed in bulk, or changed since.",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    const DAY: i64 = DAY_MS;
    const NOW: i64 = 100 * DAY;

    fn id(n: u32) -> String {
        format!("00000000-0000-4000-8000-{n:012}")
    }

    fn card(db: &Connection, n: u32, kind: &str, status: &str, age_days: i64, project: Option<&str>) -> String {
        let id = id(n);
        let payload = project.map(|p| json!({"projectName": p}).to_string());
        db.execute(
            "INSERT INTO assistant_cards(id,kind,title,body,payload_json,status,outbound,wake,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?)",
            params![id, kind, "T", "B", payload, status, "sent", "none", NOW - age_days * DAY, NOW - age_days * DAY],
        )
        .unwrap();
        id
    }

    fn status(db: &Connection, id: &str) -> String {
        card_store::read(db, id).unwrap().unwrap()["status"].as_str().unwrap().to_owned()
    }

    fn req(days: i64, project: Option<&str>) -> DismissRequest {
        DismissRequest { older_than_days: days, project: project.map(str::to_owned), kinds: REPORT_CARD_KINDS.to_vec(), dry_run: false }
    }

    #[test]
    fn a_bulk_dismissal_never_touches_a_card_that_waits_for_an_answer() {
        let mut db = card_store::memory_db();
        let waiting: Vec<String> = ["needs_decision", "urgent", "approval", "question", "rules_change", "budget"]
            .iter()
            .enumerate()
            .map(|(i, k)| card(&db, i as u32 + 1, k, "open", 30, None))
            .collect();
        let done = card(&db, 20, "done", "open", 30, None);
        let failed = card(&db, 21, "failed", "open", 30, None);
        let out = dismiss_reports(&mut db, &req(0, None), By::User, NOW).unwrap();
        assert_eq!(out.cards.len(), 2);
        assert_eq!(status(&db, &done), "dismissed");
        assert_eq!(status(&db, &failed), "dismissed");
        for id in &waiting {
            assert_eq!(status(&db, id), "open", "{id} waits for an answer and stays");
        }
        // Even a request that names a decision kind directly is held to reports.
        let forged = DismissRequest { kinds: vec!["needs_decision", "approval"], ..req(0, None) };
        assert!(dismiss_reports(&mut db, &forged, By::Assistant, NOW).unwrap().cards.is_empty());
        for id in &waiting {
            assert_eq!(status(&db, id), "open");
        }
    }

    #[test]
    fn parse_refuses_a_kind_that_is_not_a_report() {
        for kind in ["needs_decision", "urgent", "approval", "question", "rules_change", "budget", "digest"] {
            let e = parse_request(&json!({"olderThan": 1, "kinds": ["done", kind]})).unwrap_err();
            assert!(e.contains("only done and failed"), "{kind}: {e}");
        }
        let r = parse_request(&json!({"olderThan": 7})).unwrap();
        assert_eq!(r.kinds, vec!["done", "failed"]);
        assert_eq!(parse_request(&json!({"olderThan": 7, "kinds": ["failed", "failed"]})).unwrap().kinds, vec!["failed"]);
        assert!(parse_request(&json!({})).is_err());
        assert!(parse_request(&json!({"olderThan": 1.5})).is_err());
        assert!(parse_request(&json!({"olderThan": -1})).is_err());
        assert!(parse_request(&json!({"olderThan": 1, "kinds": []})).is_err());
        assert!(parse_request(&json!({"olderThan": 1, "project": ""})).is_err());
    }

    #[test]
    fn it_keeps_to_the_age_the_kinds_and_the_project() {
        let mut db = card_store::memory_db();
        let old_a = card(&db, 1, "done", "open", 10, Some("a"));
        let new_a = card(&db, 2, "done", "open", 1, Some("a"));
        let old_b = card(&db, 3, "done", "open", 10, Some("b"));
        let failed_a = card(&db, 4, "failed", "open", 10, Some("a"));
        let answered = card(&db, 5, "done", "answered", 10, Some("a"));
        let mut r = req(7, Some("a"));
        r.kinds = vec!["done"];
        let out = dismiss_reports(&mut db, &r, By::User, NOW).unwrap();
        assert_eq!(out.cards.len(), 1);
        assert_eq!(status(&db, &old_a), "dismissed");
        for id in [&new_a, &old_b, &failed_a] {
            assert_eq!(status(&db, id), "open");
        }
        assert_eq!(status(&db, &answered), "answered");
        let c = card_store::read(&db, &old_a).unwrap().unwrap();
        assert_eq!(c["answer"]["by"], "user");
        assert_eq!(c["answer"]["bulk"]["project"], "a");
        assert_eq!(c["answer"]["bulk"]["olderThanDays"], 7);
    }

    #[test]
    fn a_dry_run_counts_and_changes_nothing() {
        let mut db = card_store::memory_db();
        let a = card(&db, 1, "done", "open", 10, None);
        let mut r = req(3, None);
        r.dry_run = true;
        let out = dismiss_reports(&mut db, &r, By::User, NOW).unwrap();
        assert_eq!(out.cards.len(), 1);
        assert!(out.batch.is_none());
        assert_eq!(status(&db, &a), "open");
        assert_eq!(dismissed_json(&out, true)["count"], 1);
    }

    #[test]
    fn a_batch_comes_back_whole_and_a_card_dismissed_by_hand_does_not() {
        let mut db = card_store::memory_db();
        let a = card(&db, 1, "done", "open", 10, None);
        let b = card(&db, 2, "failed", "open", 10, None);
        let by_hand = card(&db, 3, "done", "dismissed", 10, None);
        let out = dismiss_reports(&mut db, &req(1, None), By::Assistant, NOW).unwrap();
        let batch = out.batch.clone().unwrap();
        assert_eq!(card_store::read(&db, &a).unwrap().unwrap()["answer"]["by"], "assistant");
        let back = restore_reports(&mut db, &[by_hand.clone()], Some(&batch), NOW + 1).unwrap();
        assert_eq!(back.cards.len(), 2);
        assert_eq!(back.skipped, vec![by_hand.clone()]);
        assert_eq!(status(&db, &a), "open");
        assert_eq!(status(&db, &b), "open");
        assert_eq!(status(&db, &by_hand), "dismissed");
        assert!(card_store::read(&db, &a).unwrap().unwrap()["answer"].is_null(), "nobody answered it");
        // A second restore finds nothing to bring back.
        assert!(restore_reports(&mut db, &[a.clone()], None, NOW + 2).unwrap().cards.is_empty());
    }

    #[test]
    fn expiry_takes_old_reports_out_of_the_waiting_list_and_zero_never_expires() {
        let db = card_store::memory_db();
        db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);").unwrap();
        let old = card(&db, 1, "done", "open", 5, Some("a"));
        let fresh = card(&db, 2, "failed", "open", 1, Some("a"));
        let old_decision = card(&db, 3, "needs_decision", "open", 30, Some("a"));
        let ids = |cards: Vec<Value>| cards.into_iter().map(|c| c["id"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        // The default of 3 days.
        assert_eq!(expiry_days(&db), DEFAULT_REPORT_EXPIRY_DAYS);
        let counts = super::super::waiting_summary::summarize(&list_waiting(&db, NOW, false).unwrap());
        assert_eq!(counts["total"], 2);
        assert_eq!(counts["decisions"], 1);
        assert_eq!(counts["reports"], 1);
        for part in ["decisions", "reports"] {
            let sum: u64 = counts["byProjectSplit"].as_object().unwrap().values()
                .map(|v| v[part].as_u64().unwrap()).sum();
            assert_eq!(sum, counts[part].as_u64().unwrap());
        }
        let shown = ids(list_waiting(&db, NOW, false).unwrap());
        assert!(!shown.contains(&old), "an old report expired");
        assert!(shown.contains(&fresh) && shown.contains(&old_decision), "a decision never expires");
        assert!(ids(list_waiting(&db, NOW, true).unwrap()).contains(&old), "but it is still there to see");
        assert!(is_expired(&card_store::read(&db, &old).unwrap().unwrap(), cutoff(&db, NOW)));
        assert!(!is_expired(&card_store::read(&db, &old_decision).unwrap().unwrap(), cutoff(&db, NOW)));
        // 0: never.
        db.execute("INSERT INTO settings(key,value) VALUES('assistant',?1)", [json!({"report_expiry_days": 0}).to_string()]).unwrap();
        assert_eq!(expiry_days(&db), 0);
        assert!(ids(list_waiting(&db, NOW, false).unwrap()).contains(&old));
        assert!(not_expired_sql(cutoff(&db, NOW)).is_empty());
        // 7 days keeps a 5-day-old report.
        db.execute("UPDATE settings SET value=?1 WHERE key='assistant'", [json!({"report_expiry_days": 7}).to_string()]).unwrap();
        assert!(ids(list_waiting(&db, NOW, false).unwrap()).contains(&old));
    }

    #[test]
    fn the_expiry_setting_reads_back_its_default_for_anything_out_of_range() {
        assert_eq!(expiry_days_of(&json!({})), 3);
        assert_eq!(expiry_days_of(&json!({"report_expiry_days": 0})), 0);
        assert_eq!(expiry_days_of(&json!({"report_expiry_days": 30})), 30);
        assert_eq!(expiry_days_of(&json!({"report_expiry_days": -1})), 3);
        assert_eq!(expiry_days_of(&json!({"report_expiry_days": 999})), 3);
        assert_eq!(expiry_days_of(&json!({"report_expiry_days": "5"})), 3);
    }

    #[test]
    fn restore_ids_are_whole_ids() {
        assert!(parse_restore(&json!({})).is_err());
        assert!(parse_restore(&json!({"cards": ["abc"]})).is_err());
        let (ids, batch) = parse_restore(&json!({"cards": [id(1), id(1)], "batch": id(9)})).unwrap();
        assert_eq!(ids, vec![id(1)]);
        assert_eq!(batch, Some(id(9)));
    }

    // ── The routes and the Assistant's tools, on a real server ──────────────────────────────────────────────────────

    use axum::{body::{to_bytes, Body}, http::Request};
    use tower::ServiceExt;

    fn seed(s: &crate::Server) -> (String, String, String, String) {
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('alpha','/p/alpha',0),('beta','/p/beta',1)", []).unwrap();
        let now = jiff::Timestamp::now().as_millisecond();
        let insert = |n: u32, kind: &str, project: &str, age_days: i64| {
            let id = id(n);
            db.execute(
                "INSERT INTO assistant_cards(id,kind,project_key,title,body,status,outbound,wake,created_at,updated_at) VALUES(?,?,?,?,?,'open','sent','none',?,?)",
                params![id, kind, format!("/p/{project}"), "T", "B", now - age_days * DAY, now - age_days * DAY],
            )
            .unwrap();
            id
        };
        (insert(1, "done", "alpha", 10), insert(2, "failed", "beta", 10), insert(3, "needs_decision", "alpha", 10), insert(4, "done", "alpha", 0))
    }

    async fn call(app: &axum::Router, method: &str, uri: &str, body: Option<Value>) -> Value {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(body.map(|b| Body::from(b.to_string())).unwrap_or_else(Body::empty))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn live_status(s: &crate::Server, id: &str) -> String {
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        status(&db, id)
    }

    #[tokio::test]
    async fn the_routes_dismiss_old_reports_say_the_count_first_and_bring_them_back() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let (old_a, old_b, decision, fresh) = seed(&s);
        let app = crate::assistant::routes().with_state(s.clone());

        // Expiry (3 days by default): the two 10-day-old reports are out of the counts and the default list already.
        let waiting = call(&app, "GET", "/api/assistant/waiting", None).await;
        assert_eq!(waiting["data"]["total"], 2, "{waiting}");
        assert_eq!(waiting["data"]["reports"], 1);
        assert_eq!(waiting["data"]["byProject"]["alpha"], 2);
        assert!(waiting["data"]["byProject"].get("beta").is_none());
        assert_eq!(waiting["data"]["byProjectSplit"]["alpha"], json!({"decisions": 1, "reports": 1}));
        let attention = super::super::hub_tools::call_attention(&s, &json!({})).await.unwrap();
        for part in ["total", "decisions", "reports", "byProject", "byProjectSplit"] {
            assert_eq!(attention["waitingCounts"][part], waiting["data"][part], "same snapshot for {part}");
        }
        let open = call(&app, "GET", "/api/assistant/cards/open", None).await;
        assert_eq!(open["data"]["cards"].as_array().unwrap().len(), 2);
        let all = call(&app, "GET", "/api/assistant/cards/open?expired=1", None).await;
        assert_eq!(all["data"]["cards"].as_array().unwrap().len(), 4, "still there to see");

        // A dry run counts and changes nothing.
        let dry = call(&app, "POST", "/api/assistant/cards/dismiss-reports", Some(json!({"olderThan": 7, "dryRun": true}))).await;
        assert_eq!(dry["data"]["count"], 2, "{dry}");
        assert_eq!(live_status(&s, &old_a), "open");

        // A decision kind is refused outright.
        let bad = call(&app, "POST", "/api/assistant/cards/dismiss-reports", Some(json!({"olderThan": 0, "kinds": ["needs_decision"]}))).await;
        assert_ne!(bad["ok"], true, "{bad}");
        assert_eq!(live_status(&s, &decision), "open");

        // One project only, then every remaining report whatever its age.
        let one = call(&app, "POST", "/api/assistant/cards/dismiss-reports", Some(json!({"olderThan": 7, "project": "beta"}))).await;
        assert_eq!(one["data"]["ids"], json!([old_b]));
        let rest = call(&app, "POST", "/api/assistant/cards/dismiss-reports", Some(json!({"olderThan": 0}))).await;
        assert_eq!(rest["data"]["count"], 2, "{rest}");
        for id in [&old_a, &old_b, &fresh] {
            assert_eq!(live_status(&s, id), "dismissed");
        }
        assert_eq!(live_status(&s, &decision), "open", "a decision never goes");

        // Undo: the batch comes back, the other batch stays.
        let batch = rest["data"]["batch"].as_str().unwrap().to_owned();
        let back = call(&app, "POST", "/api/assistant/cards/restore-reports", Some(json!({"batch": batch}))).await;
        assert_eq!(back["data"]["count"], 2, "{back}");
        assert_eq!(live_status(&s, &old_a), "open");
        assert_eq!(live_status(&s, &old_b), "dismissed");
        // One card by its own Restore.
        let one_back = call(&app, "POST", &format!("/api/assistant/cards/{old_b}/restore"), None).await;
        assert_eq!(one_back["ok"], true, "{one_back}");
        assert_eq!(live_status(&s, &old_b), "open");
    }

    #[tokio::test]
    async fn the_assistant_dismisses_only_in_a_turn_the_user_spoke_in_and_only_reports() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let (old_a, old_b, decision, _fresh) = seed(&s);
        let sid = "asst-cleanup-1";

        let refused = call_dismiss(&s, sid, &json!({"olderThan": 7})).await.unwrap_err();
        assert_eq!(refused, NOT_USER_TURN);
        assert_eq!(live_status(&s, &old_a), "open");

        s.assistant_provenance.note_message_known_assistant(sid, "clean up the old reports", "telegram", None);
        assert!(call_dismiss(&s, sid, &json!({"olderThan": 7, "kinds": ["urgent"]})).await.unwrap_err().contains("only done and failed"));
        assert!(call_dismiss(&s, sid, &json!({"olderThan": 7, "project": "nope"})).await.is_err());

        let dry = call_dismiss(&s, sid, &json!({"olderThan": 7, "project": "alpha", "dryRun": true})).await.unwrap();
        assert_eq!(dry["count"], 1, "{dry}");
        assert_eq!(dry["dryRun"], true);
        assert_eq!(live_status(&s, &old_a), "open");

        let done = call_dismiss(&s, sid, &json!({"olderThan": 7})).await.unwrap();
        assert_eq!(done["count"], 2, "{done}");
        assert_eq!(live_status(&s, &decision), "open");
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        let card = card_store::read(&db, &old_a).unwrap().unwrap();
        assert_eq!(card["answer"]["by"], "assistant");
        assert_eq!(card["answer"]["channel"], "chat");

        // card_restore_reports needs no user turn: it only undoes.
        s.assistant_provenance.turn_ended(sid);
        let back = call_restore(&s, &json!({"batch": done["batch"]})).await.unwrap();
        assert_eq!(back["count"], 2, "{back}");
        assert_eq!(live_status(&s, &old_b), "open");
    }
}
