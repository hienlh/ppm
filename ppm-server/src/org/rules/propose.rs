//! `org_rules_propose`: an agent or manager proposes lines for one layer of its own rules
//! (`src/services/org-rules/org-rules-propose.ts` + `assistant-event-cards.ts`).
use super::*;
use crate::assistant::card_store;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub(crate) const ORG_PROPOSE_REASON_MAX: usize = 400;
pub(crate) const ORG_PROPOSE_TEXT_MAX_BYTES: usize = 8 * 1024;

const CHANGED_MEANWHILE: &str =
    "The layer was changed while your lines were being checked. Read your rules again and propose again.";

#[derive(Clone, Debug)]
pub(crate) struct ProposeCaller {
    pub session_id: String,
    pub is_assistant: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProposeOutcome {
    Applied {
        layer: String,
        lines: Vec<String>,
    },
    Held {
        layer: String,
        reason: &'static str,
        hash: String,
    },
    AlreadyHeld {
        layer: String,
    },
    Unchanged {
        layer: String,
    },
}

#[derive(Clone, Debug)]
pub(crate) enum ProposeError {
    Refusal(String),
    Internal(String),
}

impl From<Failure> for ProposeError {
    fn from(f: Failure) -> Self {
        if f.0.is_client_error() {
            Self::Refusal(f.1)
        } else {
            Self::Internal(f.1)
        }
    }
}

struct ParsedText {
    text: String,
    reason: String,
    mode: &'static str,
}

/// Exact ECMAScript `WhiteSpace` + `LineTerminator` set (`String.prototype.trim` and RegExp `\s`).
/// Differs from Rust `char::is_whitespace()`: includes U+FEFF (BOM) and excludes U+0085 (NEL).
pub(crate) fn is_es_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

pub(crate) fn es_trim(s: &str) -> &str {
    s.trim_matches(is_es_whitespace)
}

fn es_trim_end(s: &str) -> &str {
    s.trim_end_matches(is_es_whitespace)
}

pub(super) fn es_collapse_whitespace(s: &str) -> String {
    s.split(is_es_whitespace)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_text(args: &Value) -> Result<ParsedText, ProposeError> {
    let text = args
        .get("text")
        .and_then(Value::as_str)
        .filter(|s| !es_trim(s).is_empty())
        .ok_or_else(|| {
            ProposeError::Refusal(
                "`text` is required: the lines to add, one rule per line.".into(),
            )
        })?;
    if text.len() > ORG_PROPOSE_TEXT_MAX_BYTES {
        return Err(ProposeError::Refusal(format!(
            "`text` is over {} KB; a layer of rules holds at most 4 KB, so send fewer, shorter lines.",
            ORG_PROPOSE_TEXT_MAX_BYTES / 1024
        )));
    }
    let reason = es_collapse_whitespace(args.get("reason").and_then(Value::as_str).unwrap_or(""));
    if reason.is_empty() {
        return Err(ProposeError::Refusal(
            "`reason` is required: one sentence on why the rule is needed. The user reads it."
                .into(),
        ));
    }
    if reason.chars().count() > ORG_PROPOSE_REASON_MAX {
        return Err(ProposeError::Refusal(format!(
            "`reason` is at most {ORG_PROPOSE_REASON_MAX} characters."
        )));
    }
    let mode = match args.get("mode") {
        None => "append",
        Some(Value::String(s)) if s == "append" => "append",
        Some(Value::String(s)) if s == "replace" => "replace",
        _ => return Err(ProposeError::Refusal("`mode` must be append or replace.".into())),
    };
    Ok(ParsedText {
        text: text.to_owned(),
        reason,
        mode,
    })
}

/// `accepted` with lines of `text` it does not hold yet appended, one per line.
/// Returns `None` when nothing is left to add.
fn appended(accepted: &str, text: &str) -> Option<String> {
    let held: HashSet<String> = accepted
        .split('\n')
        .map(|l| diff::normalize_line(l.strip_suffix('\r').unwrap_or(l)))
        .collect();
    let fresh: Vec<&str> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .filter(|line| {
            let key = diff::normalize_line(line);
            !key.is_empty() && !held.contains(&key)
        })
        .collect();
    if fresh.is_empty() {
        return None;
    }
    let head = es_trim_end(accepted);
    if head.is_empty() {
        Some(format!("{}\n", fresh.join("\n")))
    } else {
        Some(format!("{head}\n{}\n", fresh.join("\n")))
    }
}

fn base_of(stored: Option<&guard::StoredRules>) -> &str {
    stored
        .and_then(|s| s.accepted.as_deref().or(s.approved.as_deref()))
        .unwrap_or("")
}

fn proposal_hash(kind: &str, id: &str, base: &str, next: &str) -> String {
    let digest = Sha256::digest(format!("{kind}/{id}\0{base}\0{next}").as_bytes());
    format!("b:{digest:x}")
}

fn unchanged_stored(cur: &guard::StoredRules, before: Option<&guard::StoredRules>) -> bool {
    cur.approved == before.and_then(|b| b.approved.clone())
        && cur.accepted == before.and_then(|b| b.accepted.clone())
}

fn read_org_rules_row(
    db: &Connection,
    kind: &str,
    id: &str,
) -> Result<Option<guard::StoredRules>, Failure> {
    Ok(db
        .query_row(
            "SELECT approved,accepted,proposed,pending_hash,approved_at FROM org_rules
              WHERE scope_kind=?1 AND scope_id=?2",
            params![kind, id],
            |r| {
                Ok(guard::StoredRules {
                    approved: r.get(0)?,
                    accepted: r.get(1)?,
                    proposed: r.get(2)?,
                    pending_hash: r.get(3)?,
                    approved_at: r.get(4)?,
                })
            },
        )
        .optional()?)
}

fn read_stored(
    db: &Connection,
    kind: &str,
    id: &str,
) -> Result<Option<guard::StoredRules>, Failure> {
    if kind == "project" {
        if let Some(row) = guard::read_project_rules(db, id)? {
            return Ok(Some(row));
        }
    }
    read_org_rules_row(db, kind, id)
}

fn write_layer_tx(
    tx: &rusqlite::Transaction<'_>,
    kind: &str,
    id: &str,
    next: &guard::StoredRules,
    change: &str,
    actor: &str,
    history_text: &str,
    now: i64,
) -> Result<(), Failure> {
    if kind == "project" {
        return guard::write_project_rules_tx(tx, id, next, change, actor, history_text, now);
    }
    tx.execute(
        "INSERT INTO org_rules(scope_kind,scope_id,approved,accepted,proposed,pending_hash,approved_at,updated_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
         ON CONFLICT(scope_kind,scope_id) DO UPDATE SET
           approved=excluded.approved,accepted=excluded.accepted,proposed=excluded.proposed,
           pending_hash=excluded.pending_hash,approved_at=excluded.approved_at,updated_at=excluded.updated_at",
        params![
            kind,
            id,
            next.approved,
            next.accepted,
            next.proposed,
            next.pending_hash,
            next.approved_at,
            now
        ],
    )?;
    tx.execute(
        "INSERT INTO org_rules_history(scope_kind,scope_id,text,change,actor,at)
         VALUES(?1,?2,?3,?4,?5,?6)",
        params![kind, id, history_text, change, actor, now],
    )?;
    tx.execute(
        "DELETE FROM org_rules_history WHERE scope_kind=?1 AND scope_id=?2
           AND id NOT IN (SELECT id FROM org_rules_history WHERE scope_kind=?1 AND scope_id=?2 ORDER BY at DESC,id DESC LIMIT 200)",
        params![kind, id],
    )?;
    Ok(())
}

struct ResolvedScope {
    kind: &'static str,
    id: String,
    project_key: Option<String>,
    actor: &'static str,
}

#[derive(Clone)]
struct ManagedInfo {
    project_key: String,
    project_path: String,
    project_name: String,
    session_id: String,
}

fn resolve_scope(
    db: &Connection,
    caller: &ProposeCaller,
    args: &Value,
) -> Result<ResolvedScope, ProposeError> {
    let raw_scope = args.get("scope").and_then(Value::as_str);
    if raw_scope == Some("global") {
        return Err(ProposeError::Refusal(
            "The global rules are the user's alone: no AI may propose a change to them. If a rule belongs there, tell the user in your reply and they edit it on the Rules screen."
                .into(),
        ));
    }
    let kind: &'static str = match raw_scope {
        Some("project") => "project",
        Some("dept") => "dept",
        Some("reports") => "reports",
        Some("self") => "self",
        _ => {
            return Err(ProposeError::Refusal(
                "`scope` must be project, dept, reports or self.".into(),
            ));
        }
    };
    if caller.is_assistant {
        return Err(ProposeError::Refusal(
            "The PPM Assistant does not write agent rules: the user does, on the Rules screen."
                .into(),
        ));
    }
    let id = members::canonical(db, &caller.session_id)?;
    let subject = subjects::subject_of(db, &id)?;
    match kind {
        "project" => {
            let mut stmt = db
                .prepare("SELECT project_key, session_id FROM manager_chats")
                .map_err(Failure::from)?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(Failure::from)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Failure::from)?;
            for (pkey, msid) in rows {
                if members::canonical(db, &msid)? == id {
                    return Ok(ResolvedScope {
                        kind: "project",
                        id: pkey.clone(),
                        project_key: Some(pkey),
                        actor: "manager",
                    });
                }
            }
            Err(ProposeError::Refusal(
                "Only a project's manager chat may propose lines for the project's rules. Ask your manager, or tell the user."
                    .into(),
            ))
        }
        "dept" => {
            let asked = args
                .get("department")
                .and_then(Value::as_str)
                .map(es_trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ProposeError::Refusal(
                        "`department` is required for the dept scope: its name.".into(),
                    )
                })?;
            let key = subject.as_ref().map(|s| s.project_key.as_str());
            let mut found: Option<(String, String, String, Option<String>, Option<i64>)> = None;
            if let Some(k) = key {
                found = db
                    .query_row(
                        "SELECT id, project_key, name, head_session_id, archived_at
                           FROM org_departments
                          WHERE project_key=?1 AND name=?2 COLLATE NOCASE AND archived_at IS NULL",
                        params![k, asked],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                    )
                    .optional()
                    .map_err(Failure::from)?;
            }
            if found.is_none() {
                found = db
                    .query_row(
                        "SELECT id, project_key, name, head_session_id, archived_at
                           FROM org_departments WHERE id=?1",
                        [asked],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                    )
                    .optional()
                    .map_err(Failure::from)?;
            }
            let Some((dept_id, dept_key, dept_name, head_sid, archived_at)) = found else {
                return Err(ProposeError::Refusal(format!(
                    "No department \"{}\" in your project.",
                    asked.chars().take(60).collect::<String>()
                )));
            };
            if archived_at.is_some() || key.is_some_and(|k| k != dept_key) {
                return Err(ProposeError::Refusal(format!(
                    "No department \"{}\" in your project.",
                    asked.chars().take(60).collect::<String>()
                )));
            }
            let head_canon = match head_sid {
                Some(h) => Some(members::canonical(db, &h)?),
                None => None,
            };
            if head_canon.as_deref() != Some(id.as_str()) {
                return Err(ProposeError::Refusal(format!(
                    "Only the head of {dept_name} may propose lines for its rules. Ask its head, or tell the user."
                )));
            }
            let actor = if matches!(
                subject.as_ref().map(|s| &s.kind),
                Some(subjects::SubjectKind::Manager)
            ) {
                "manager"
            } else {
                "agent"
            };
            Ok(ResolvedScope {
                kind: "dept",
                id: dept_id,
                project_key: Some(dept_key),
                actor,
            })
        }
        _ => {
            let Some(subj) = subject.filter(|s| s.kind != subjects::SubjectKind::Child) else {
                return Err(ProposeError::Refusal(
                    "Only an agent or a manager chat has rules layers of its own.".into(),
                ));
            };
            let actor = if subj.kind == subjects::SubjectKind::Manager {
                "manager"
            } else {
                "agent"
            };
            Ok(ResolvedScope {
                kind,
                id,
                project_key: Some(subj.project_key),
                actor,
            })
        }
    }
}

fn by_words(actor: &str) -> &'static str {
    if actor == "manager" {
        "A manager"
    } else {
        "An agent"
    }
}

fn with_note(body: &str, note: Option<&str>) -> String {
    match note.filter(|n| !n.is_empty()) {
        Some(n) => format!("{body} Its reason: \u{201c}{}\u{201d}", guard::clean_card_body(n, 400)),
        None => body.to_owned(),
    }
}

fn held_text_for_actor(reason: &str, detail: Option<&str>, actor: &str) -> String {
    let base = guard::held_text(reason, detail);
    if (reason == "over_org_limit" && detail.is_some_and(|d| !d.is_empty()))
        || (reason == "check_failed"
            && detail.is_some_and(|d| d.to_ascii_lowercase().contains("no claude")))
    {
        return base;
    }
    if let Some(rest) = base.strip_prefix("The manager") {
        let boundary = rest
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
        if boundary {
            return format!("{}{rest}", by_words(actor));
        }
    }
    base
}

enum Snapshot {
    Unchanged(String),
    Ready {
        label: String,
        project_name: Option<String>,
        before: Option<guard::StoredRules>,
        approved: String,
        accepted: String,
        next: String,
        org_enabled: bool,
    },
}

enum Judged {
    Accept {
        lines: Vec<String>,
    },
    Hold {
        reason: &'static str,
        detail: Option<String>,
    },
}

enum HoldTx {
    Moved,
    AlreadyHeld,
    Stored {
        withdrawn: Vec<(Value, bool)>,
        created: Option<Value>,
    },
}

/// Validates, judges, persists, and announces an `org_rules_propose` call.
pub(crate) async fn propose(
    s: &Server,
    caller: ProposeCaller,
    args: Value,
) -> Result<ProposeOutcome, ProposeError> {
    let (resolved, parsed, managed) = api::db(s.clone(), move |db| {
        if !enabled(db)? {
            return Ok(Err(ProposeError::Refusal(
                "The agent org chart is turned off".into(),
            )));
        }
        let resolved = match resolve_scope(db, &caller, &args) {
            Ok(r) => r,
            Err(e) => return Ok(Err(e)),
        };
        if let Err(Failure(_, msg)) = checked_id(db, resolved.kind, &resolved.id) {
            return Ok(Err(ProposeError::Refusal(msg)));
        }
        let parsed = match parse_text(&args) {
            Ok(p) => p,
            Err(e) => return Ok(Err(e)),
        };
        let managed = if resolved.kind == "project" {
            let row: Option<(String, String, String)> = db
                .query_row(
                    "SELECT project_key, project_path, session_id FROM manager_chats WHERE project_key=?1",
                    [&resolved.id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            match row {
                Some((project_key, project_path, session_id)) => Some(ManagedInfo {
                    project_name: project_name(db, &project_key)?,
                    project_key,
                    project_path,
                    session_id,
                }),
                None => None,
            }
        } else {
            None
        };
        Ok(Ok((resolved, parsed, managed)))
    })
    .await
    .map_err(ProposeError::from)??;

    let _lock = match &managed {
        Some(m) => Some(s.rules_guard.lock(&m.project_key).await),
        None => None,
    };

    decide(s, resolved, parsed, managed).await
}

async fn decide(
    s: &Server,
    resolved: ResolvedScope,
    parsed: ParsedText,
    managed: Option<ManagedInfo>,
) -> Result<ProposeOutcome, ProposeError> {
    let kind = resolved.kind;
    let id = resolved.id;
    let project_key = resolved.project_key;
    let actor = resolved.actor;
    let is_managed = managed.is_some();

    let snapshot = {
        let id = id.clone();
        let project_key = project_key.clone();
        let text = parsed.text.clone();
        let mode = parsed.mode;
        api::db(s.clone(), move |db| {
            let label = layer::label(db, kind, &id)?;
            let org_enabled = enabled(db)?;
            let before = read_stored(db, kind, &id)?;
            let mut approved = before
                .as_ref()
                .and_then(|r| r.approved.clone())
                .unwrap_or_default();
            let mut accepted = before
                .as_ref()
                .and_then(|r| r.accepted.clone())
                .unwrap_or_else(|| approved.clone());
            if kind == "project"
                && before.as_ref().and_then(|r| r.approved.as_ref()).is_none()
                && is_managed
            {
                approved = guard::template(db);
                accepted = before
                    .as_ref()
                    .and_then(|r| r.accepted.clone())
                    .unwrap_or_else(|| approved.clone());
            }
            let next = if mode == "replace" {
                if text.ends_with('\n') {
                    text
                } else {
                    format!("{text}\n")
                }
            } else {
                match appended(&accepted, &text) {
                    Some(n) => n,
                    None => return Ok(Ok(Snapshot::Unchanged(label))),
                }
            };
            if es_trim(&next) == es_trim(&accepted) {
                return Ok(Ok(Snapshot::Unchanged(label)));
            }
            if let Err(Failure(status, msg)) = write::check_limits(db, kind, &id, &next, &accepted) {
                if status.is_client_error() {
                    return Ok(Err(ProposeError::Refusal(format!(
                        "{msg} Nothing was changed."
                    ))));
                }
                return Err(Failure(status, msg));
            }
            let pname = match &project_key {
                Some(pk) => Some(project_name(db, pk)?),
                None => None,
            };
            Ok(Ok(Snapshot::Ready {
                label,
                project_name: pname,
                before,
                approved,
                accepted,
                next,
                org_enabled,
            }))
        })
        .await
        .map_err(ProposeError::from)??
    };

    let Snapshot::Ready {
        label,
        project_name: pname,
        before,
        approved,
        accepted,
        next,
        org_enabled,
    } = snapshot
    else {
        let Snapshot::Unchanged(layer) = snapshot else {
            unreachable!()
        };
        return Ok(ProposeOutcome::Unchanged { layer });
    };

    let judged = match diff::classify_rules_change(&accepted, &next) {
        diff::RulesChange::Same => return Ok(ProposeOutcome::Unchanged { layer: label }),
        diff::RulesChange::Hold { reason, .. } => Judged::Hold {
            reason,
            detail: None,
        },
        diff::RulesChange::Additions(lines) => {
            let reaches_others = org_enabled && kind != "self";
            match guard::check_added_lines(s, &approved, &accepted, &next, reaches_others).await {
                guard::CheckVerdict::Accept => Judged::Accept { lines },
                guard::CheckVerdict::Hold { reason, detail } => Judged::Hold { reason, detail },
            }
        }
    };

    match judged {
        Judged::Accept { lines } => {
            // Pre-check before writing `.ppm/manager.md` so an already-moved layer never touches disk.
            let still_same = {
                let id = id.clone();
                let before = before.clone();
                api::db(s.clone(), move |db| {
                    let cur = read_stored(db, kind, &id)?.unwrap_or_default();
                    Ok(unchanged_stored(&cur, before.as_ref()))
                })
                .await
                .map_err(ProposeError::from)?
            };
            if !still_same {
                return Err(ProposeError::Refusal(CHANGED_MEANWHILE.into()));
            }
            if let Some(ref m) = managed {
                if managed_file::tracked_status(&m.project_path).await != "untracked" {
                    return Err(ProposeError::Refusal(format!(
                        "The rules could not be saved: {}",
                        guard::UNTRACK_MESSAGE
                    )));
                }
                let path = std::path::PathBuf::from(&m.project_path);
                let next_file = next.clone();
                let wrote = tokio::task::spawn_blocking(move || {
                    managed_file::write_rules_file(&path, &next_file)
                })
                .await
                .map_err(|e| ProposeError::Internal(e.to_string()))?;
                if wrote.is_err() {
                    return Err(ProposeError::Refusal(
                        "The rules could not be saved: Could not write .ppm/manager.md".into(),
                    ));
                }
            }
            let stored_card = {
                let id = id.clone();
                let before = before.clone();
                let next_db = next.clone();
                let lines_db = lines.clone();
                let label_db = label.clone();
                let pname_db = pname.clone();
                let pkey_db = project_key.clone();
                let managed_db = managed.clone();
                api::db(s.clone(), move |db| {
                    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                    let cur = read_stored(&tx, kind, &id)?.unwrap_or_default();
                    if !unchanged_stored(&cur, before.as_ref()) {
                        return Ok(None);
                    }
                    let mut updated = cur;
                    updated.accepted = Some(next_db.clone());
                    let now = jiff::Timestamp::now().as_millisecond();
                    write_layer_tx(&tx, kind, &id, &updated, "ai_added", actor, &next_db, now)?;
                    let plural = if lines_db.len() == 1 { "" } else { "s" };
                    let mut payload = json!({"added": guard::clean_lines(&lines_db)});
                    let (card_pkey, card_sid, title) = if let Some(ref m) = managed_db {
                        payload["projectName"] = json!(m.project_name);
                        (
                            Some(m.project_key.as_str()),
                            Some(m.session_id.as_str()),
                            format!("The manager added {} rule line{plural}", lines_db.len()),
                        )
                    } else {
                        if let Some(ref pn) = pname_db {
                            payload["projectName"] = json!(pn);
                        }
                        (
                            pkey_db.as_deref(),
                            None,
                            format!(
                                "{} added {} rule line{plural} to its rules ({})",
                                by_words(actor),
                                lines_db.len(),
                                guard::clean_card_body(&label_db, 80)
                            ),
                        )
                    };
                    let card = guard::insert_card_in(
                        &tx,
                        "rules_note",
                        "info",
                        card_pkey,
                        card_sid,
                        &title,
                        "",
                        &payload,
                        now,
                    )?;
                    tx.commit()?;
                    Ok(Some(card))
                })
                .await
                .map_err(ProposeError::from)?
            };
            let Some(card) = stored_card else {
                if let Some(ref m) = managed {
                    let path = std::path::PathBuf::from(&m.project_path);
                    let prev_file = accepted.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        managed_file::write_rules_file(&path, &prev_file)
                    })
                    .await;
                }
                return Err(ProposeError::Refusal(CHANGED_MEANWHILE.into()));
            };
            if let Some(card) = card {
                card_store::announce(s, &card, false, "created").await;
            }
            if let Some(ref m) = managed {
                crate::assistant::announce_managers_for(s, &[m.project_name.clone()]).await;
            }
            Ok(ProposeOutcome::Applied {
                layer: label,
                lines,
            })
        }
        Judged::Hold { reason, detail } => {
            let hash = proposal_hash(kind, &id, base_of(before.as_ref()), &next);
            let diff_lines = diff::held_change_lines(&accepted, &next);
            let outcome = {
                let id = id.clone();
                let before = before.clone();
                let next_db = next.clone();
                let hash_db = hash.clone();
                let label_db = label.clone();
                let pname_db = pname.clone();
                let pkey_db = project_key.clone();
                let managed_db = managed.clone();
                let note_db = parsed.reason.clone();
                api::db(s.clone(), move |db| {
                    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                    let cur = read_stored(&tx, kind, &id)?.unwrap_or_default();
                    if !unchanged_stored(&cur, before.as_ref()) {
                        return Ok(HoldTx::Moved);
                    }
                    if cur.pending_hash.as_deref() == Some(hash_db.as_str()) {
                        return Ok(HoldTx::AlreadyHeld);
                    }
                    let replaced = cur.pending_hash.clone();
                    let mut updated = cur;
                    updated.proposed = Some(next_db.clone());
                    updated.pending_hash = Some(hash_db.clone());
                    let now = jiff::Timestamp::now().as_millisecond();
                    write_layer_tx(&tx, kind, &id, &updated, "ai_proposed", actor, &next_db, now)?;

                    let mut withdrawn = Vec::new();
                    if let Some(old_hash) = replaced.filter(|h| !h.is_empty()) {
                        let answer = json!({
                            "by": "ppm",
                            "channel": "ppm",
                            "at": now,
                            "note": "Replaced by a newer proposal",
                        });
                        let ids = {
                            let mut q = tx.prepare(
                                "SELECT id FROM assistant_cards
                                  WHERE status='open' AND kind='rules_change'
                                    AND json_extract(payload_json,'$.rulesHash')=?",
                            )?;
                            let rows = q
                                .query_map([&old_hash], |r| r.get::<_, String>(0))?
                                .collect::<rusqlite::Result<Vec<_>>>()?;
                            rows
                        };
                        for cid in ids {
                            let moved = card_store::cas_in(
                                &tx,
                                &cid,
                                "open",
                                "resolved",
                                Some(&answer),
                                now,
                            )?;
                            if let Some(card) = moved.card.filter(|_| moved.ok) {
                                withdrawn.push((card, moved.waiting_moved));
                            }
                        }
                    }

                    let exists: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM assistant_cards
                          WHERE status='open' AND kind='rules_change'
                            AND json_extract(payload_json,'$.rulesHash')=?)",
                        [&hash_db],
                        |r| r.get(0),
                    )?;
                    let created = if exists {
                        None
                    } else {
                        let mut payload = guard::held_change_payload(diff_lines.as_deref());
                        if let Some(obj) = payload.as_object_mut() {
                            obj.insert("rulesHash".into(), json!(hash_db));
                            obj.insert("rulesReason".into(), json!(reason));
                            if let Some(ref m) = managed_db {
                                obj.insert("projectName".into(), json!(m.project_name));
                            } else {
                                obj.insert(
                                    "rulesScope".into(),
                                    json!({"kind": kind, "id": id}),
                                );
                                if let Some(ref pn) = pname_db {
                                    obj.insert("projectName".into(), json!(pn));
                                }
                            }
                        }
                        let (card_pkey, card_sid, title, body) = if let Some(ref m) = managed_db {
                            (
                                Some(m.project_key.as_str()),
                                Some(m.session_id.as_str()),
                                "The manager changed its rules".to_owned(),
                                with_note(
                                    &guard::held_text(reason, detail.as_deref()),
                                    Some(&note_db),
                                ),
                            )
                        } else {
                            (
                                pkey_db.as_deref(),
                                None,
                                format!(
                                    "{} proposed a change to its rules ({})",
                                    by_words(actor),
                                    guard::clean_card_body(&label_db, 80)
                                ),
                                with_note(
                                    &held_text_for_actor(reason, detail.as_deref(), actor),
                                    Some(&note_db),
                                ),
                            )
                        };
                        guard::insert_card_in(
                            &tx,
                            "rules_change",
                            "open",
                            card_pkey,
                            card_sid,
                            &title,
                            &body,
                            &payload,
                            now,
                        )?
                    };
                    tx.commit()?;
                    Ok(HoldTx::Stored { withdrawn, created })
                })
                .await
                .map_err(ProposeError::from)?
            };
            match outcome {
                HoldTx::Moved => Err(ProposeError::Refusal(CHANGED_MEANWHILE.into())),
                HoldTx::AlreadyHeld => Ok(ProposeOutcome::AlreadyHeld { layer: label }),
                HoldTx::Stored { withdrawn, created } => {
                    for (card, waiting_moved) in withdrawn {
                        card_store::announce(s, &card, waiting_moved, "changed").await;
                    }
                    if let Some(card) = created {
                        card_store::announce(s, &card, true, "created").await;
                    }
                    if let Some(ref m) = managed {
                        crate::assistant::announce_managers_for(s, &[m.project_name.clone()]).await;
                    }
                    Ok(ProposeOutcome::Held {
                        layer: label,
                        reason,
                        hash,
                    })
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appended_dedups_normalized_lines_and_handles_empty() {
        assert_eq!(
            appended("", "- Ask before force pushing.\n"),
            Some("- Ask before force pushing.\n".to_owned())
        );
        assert_eq!(
            appended("- Don’t edit prod.\n", "- Don't   edit prod."),
            None
        );
        assert_eq!(
            appended("- Rule A\n\n", "- Rule A\n- Rule B\n"),
            Some("- Rule A\n- Rule B\n".to_owned())
        );
    }

    #[test]
    fn proposal_hash_separates_layers_and_bases() {
        let h1 = proposal_hash("self", "s1", "", "- Rule\n");
        let h2 = proposal_hash("reports", "s1", "", "- Rule\n");
        let h3 = proposal_hash("self", "s1", "- Old\n", "- Rule\n");
        assert!(h1.starts_with("b:"));
        assert_ne!(h1, h2);
        assert_ne!(h1, h3);
    }

    #[test]
    fn held_text_for_actor_replaces_only_leading_manager_subject() {
        assert_eq!(
            held_text_for_actor("removed", None, "agent"),
            "An agent removed or changed lines."
        );
        assert_eq!(
            held_text_for_actor("structural", None, "manager"),
            "A manager added a heading, comment, quote or markup."
        );
        assert_eq!(
            held_text_for_actor("duty", None, "agent"),
            "An added line orders an action, and these rules are read by other chats as PPM's own."
        );
        assert_eq!(
            with_note("Body.", Some("Need safety")),
            "Body. Its reason: \u{201c}Need safety\u{201d}"
        );
    }

    #[test]
    fn parse_text_enforces_limits_and_mode() {
        assert!(parse_text(&json!({"text": "   ", "reason": "ok"})).is_err());
        assert!(parse_text(&json!({"text": "a".repeat(8 * 1024 + 1), "reason": "ok"})).is_err());
        assert!(parse_text(&json!({"text": "- A", "reason": "   "})).is_err());
        assert!(parse_text(&json!({"text": "- A", "reason": "x".repeat(401)})).is_err());
        assert!(parse_text(&json!({"text": "- A", "reason": "ok", "mode": null})).is_err());
        assert!(parse_text(&json!({"text": "- A", "reason": "ok", "mode": "overwrite"})).is_err());
        let ok = parse_text(&json!({"text": "- A", "reason": "  keep\n safe  "})).unwrap();
        assert_eq!(ok.reason, "keep safe");
        assert_eq!(ok.mode, "append");
        let rep = parse_text(&json!({"text": "- A", "reason": "ok", "mode": "replace"})).unwrap();
        assert_eq!(rep.mode, "replace");
        // ECMAScript whitespace semantics: U+FEFF is whitespace (refused when sole content, collapsed inside);
        // U+0085 (NEL) is NOT ECMAScript whitespace.
        assert!(parse_text(&json!({"text": "- A", "reason": "\u{FEFF}"})).is_err());
        assert!(parse_text(&json!({"text": "- A", "reason": " \u{FEFF}\n\t "})).is_err());
        assert!(parse_text(&json!({"text": "\u{FEFF}", "reason": "ok"})).is_err());
        assert!(parse_text(&json!({"text": " \u{FEFF}\r\n ", "reason": "ok"})).is_err());
        let bom_collapsed =
            parse_text(&json!({"text": "- A", "reason": "\u{FEFF}keep\u{FEFF}safe\u{FEFF}"}))
                .unwrap();
        assert_eq!(bom_collapsed.reason, "keep safe");
        assert!(!is_es_whitespace('\u{0085}'));
        assert!(is_es_whitespace('\u{FEFF}'));
    }

    #[test]
    fn resolve_scope_enforces_authority_for_manager_head_agent_child_and_assistant() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        db.execute("INSERT INTO projects(path,name,sort_order) VALUES('/p/a','a',0)", [])
            .unwrap();
        db.execute(
            "INSERT INTO chat_sessions(id,project,title,created) VALUES
              ('mgr-1','a','Mgr','2026-01-01T00:00:00Z'),
              ('lead-1','a','Lead','2026-01-01T00:00:00Z'),
              ('worker-1','a','Worker','2026-01-01T00:00:00Z'),
              ('child-1','a','Child','2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at)
             VALUES('/p/a','/p/a','mgr-1','claude','user',1)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO org_departments(id,project_key,name,head_session_id,created_at,archived_at)
             VALUES('dept-1','/p/a','Engineering','lead-1',1,NULL)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO org_members(session_id,provider_id,project_key,title,icon,superior_session_id,department_id,created_by_kind,created_by_session,created_at,updated_at,archived_at)
             VALUES
              ('lead-1','claude','/p/a','Lead','brain','mgr-1','dept-1','user',NULL,1,1,NULL),
              ('worker-1','claude','/p/a','Worker','code','lead-1','dept-1','user',NULL,1,1,NULL)",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO chat_spawns(child,parent) VALUES('child-1','lead-1')", [])
            .unwrap();

        let caller = |id: &str, is_assistant: bool| ProposeCaller {
            session_id: id.into(),
            is_assistant,
        };

        // global is refused by name.
        assert!(resolve_scope(&db, &caller("mgr-1", false), &json!({"scope": "global"})).is_err());
        // Assistant is refused on every valid scope.
        assert!(resolve_scope(&db, &caller("asst-1", true), &json!({"scope": "self"})).is_err());
        // project: manager ok, non-manager refused.
        let proj = resolve_scope(&db, &caller("mgr-1", false), &json!({"scope": "project"})).unwrap();
        assert_eq!((proj.kind, proj.id.as_str(), proj.actor), ("project", "/p/a", "manager"));
        assert!(resolve_scope(&db, &caller("lead-1", false), &json!({"scope": "project"})).is_err());
        // dept: head ok (case-insensitive name), non-head refused.
        let dept = resolve_scope(
            &db,
            &caller("lead-1", false),
            &json!({"scope": "dept", "department": "engineering"}),
        )
        .unwrap();
        assert_eq!((dept.kind, dept.id.as_str(), dept.actor), ("dept", "dept-1", "agent"));
        assert!(resolve_scope(
            &db,
            &caller("worker-1", false),
            &json!({"scope": "dept", "department": "Engineering"})
        )
        .is_err());
        // child chat has no self/reports layers of its own.
        assert!(resolve_scope(&db, &caller("child-1", false), &json!({"scope": "self"})).is_err());
        assert!(resolve_scope(&db, &caller("child-1", false), &json!({"scope": "reports"})).is_err());
        // agent & manager own self/reports.
        let own = resolve_scope(&db, &caller("worker-1", false), &json!({"scope": "self"})).unwrap();
        assert_eq!((own.kind, own.id.as_str(), own.actor), ("self", "worker-1", "agent"));
    }
}
