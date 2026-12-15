//! `org_rules_propose`: an agent or manager proposes lines for one layer of its own rules
//! (`src/services/org-rules/org-rules-propose.ts` + `assistant-event-cards.ts`).
use super::*;
use crate::assistant::card_store;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub(crate) const ORG_PROPOSE_REASON_MAX: usize = 400;
pub(crate) const ORG_PROPOSE_TEXT_MAX_BYTES: usize = 16 * 1024;

const RESTORE_TEXT: &str = "In force now. To undo it, restore an earlier version from the layer's History on the Rules screen.";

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
        added: Vec<String>,
        removed: Vec<String>,
        withdrew: bool,
    },
    Held {
        card_id: String,
        pending_added: usize,
        pending_removed: usize,
        pending_lines: usize,
        layer: String,
        reason: &'static str,
        hash: String,
        lines: Vec<String>,
        added: Vec<String>,
        removed: Vec<String>,
        withdrew: bool,
    },
    AlreadyHeld {
        layer: String,
        card_id: String,
        pending_added: usize,
        pending_removed: usize,
        pending_lines: usize,
    },
    Unchanged {
        layer: String,
    },
}

async fn held_card_id(s: &Server, hash: &str) -> Result<String, ProposeError> {
    let hash = hash.to_owned();
    api::db(s.clone(), move |db| {
        db.query_row("SELECT id FROM assistant_cards WHERE kind='rules_change' AND status='open'
            AND json_extract(payload_json,'$.rulesHash')=?1", [hash], |r| r.get(0)).map_err(Failure::from)
    }).await.map_err(ProposeError::from)
}

/// Read one agent-owned layer without loading any chat messages.
pub(crate) fn agent_rules(db: &Connection, agent: &str, scope: &str) -> Result<Value, Failure> {
    if !enabled(db)? { return Err(api::bad("The agent org chart is turned off")); }
    if !matches!(scope, "self" | "reports") { return Err(api::bad("scope must be self or reports")); }
    let id = checked_id(db, scope, agent)?;
    let view = layer::view(db, scope, &id)?;
    let project = subjects::subject_of(db, &members::canonical(db, &id)?)?
        .map(|subject| subject.project_key);
    let text = view["accepted"].as_str().unwrap_or("");
    Ok(json!({"agent":id,"scope":scope,"text":text,"pending":view["held"],"projectKey":project,
        "baseHash":proposal_hash(scope,&id,text,text)}))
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
    base_hash: Option<String>,
    source: Option<Value>,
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

pub(crate) fn es_collapse_whitespace(s: &str) -> String {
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
            "`text` is over {} KB; a layer of rules holds at most 4 KB (the project layer 16 KB), so send fewer, shorter lines.",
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
        base_hash: args["baseHash"].as_str().map(str::to_owned),
        source: args.get("sourceMessage").filter(|v| v.is_object()).cloned(),
    })
}

/// `accepted` with lines of `text` it does not hold yet appended, one per line.
/// Returns `None` when nothing is left to add.
fn appended(accepted: &str, text: &str) -> Option<String> {
    let held: HashSet<String> = diff::split_lines(accepted)
        .map(diff::normalize_line)
        .collect();
    let fresh: Vec<&str> = diff::split_lines(text)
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

/// `accepted` whole, with the lines of `added` that are not in `held` on the end.
fn keep_and_add(accepted: &str, added: &[String], held: &[String]) -> String {
    let waiting: HashSet<String> = held.iter().map(|l| diff::normalize_line(l)).collect();
    let keep: Vec<&str> = added
        .iter()
        .map(String::as_str)
        .filter(|line| !waiting.contains(&diff::normalize_line(line)))
        .collect();
    appended(accepted, &keep.join("\n")).unwrap_or_else(|| accepted.to_owned())
}

pub(crate) fn proposal_hash(kind: &str, id: &str, base: &str, next: &str) -> String {
    let digest = Sha256::digest(format!("{kind}/{id}\0{base}\0{next}").as_bytes());
    format!("b:{digest:x}")
}

fn unchanged_stored(cur: &guard::StoredRules, before: Option<&guard::StoredRules>) -> bool {
    cur.approved == before.and_then(|b| b.approved.clone())
        && cur.accepted == before.and_then(|b| b.accepted.clone())
        && cur.pending_hash == before.and_then(|b| b.pending_hash.clone())
}

pub(super) fn read_org_rules_row(
    db: &Connection,
    kind: &str,
    id: &str,
) -> Result<Option<guard::StoredRules>, Failure> {
    let owned = identity::layer_id(db, kind, id)?;
    let id = owned.as_str();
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

pub(super) fn read_stored(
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

pub(super) fn write_layer_tx(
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
    let owned = identity::layer_id(tx, kind, id)?;
    let id = owned.as_str();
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
    if caller.is_assistant {
        return match raw_scope {
            Some("global") => Ok(ResolvedScope {
                kind: "global", id: "*".into(), project_key: None, actor: "assistant",
            }),
            Some("project") => {
                let name = args["project"].as_str().filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| ProposeError::Refusal("`project` must name a registered project.".into()))?;
                let project = crate::basic::projects::project_json(db, name)?
                    .ok_or_else(|| ProposeError::Refusal("No registered project with that name.".into()))?;
                let key = project["path"].as_str().ok_or_else(|| ProposeError::Refusal("Project has no folder.".into()))?.to_owned();
                Ok(ResolvedScope { kind: "project", id: key.clone(), project_key: Some(key), actor: "assistant" })
            }
            Some("self" | "reports") => {
                let target = args["agent"].as_str().filter(|s| !s.is_empty())
                    .ok_or_else(|| ProposeError::Refusal("agent must name an agent or manager session.".into()))?;
                let kind = if raw_scope == Some("self") { "self" } else { "reports" };
                let id = checked_id(db, kind, target)?;
                let subject = subjects::subject_of(db, &members::canonical(db, &id)?)?
                    .ok_or_else(|| ProposeError::Refusal("No agent or manager for that session.".into()))?;
                Ok(ResolvedScope { kind, id, project_key: Some(subject.project_key), actor: "assistant" })
            }
            _ => Err(ProposeError::Refusal("The Assistant may propose global, project, self or reports rules.".into())),
        };
    }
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

pub(super) fn by_words(actor: &str) -> &'static str {
    if actor == "assistant" {
        "The PPM Assistant"
    } else if actor == "manager" {
        "A manager"
    } else {
        "An agent"
    }
}

pub(super) fn with_note(body: &str, note: Option<&str>) -> String {
    match note.filter(|n| !n.is_empty()) {
        Some(n) => format!("{body} Its reason: \u{201c}{}\u{201d}", guard::clean_card_body(n, 400)),
        None => body.to_owned(),
    }
}

pub(super) fn held_text_for_actor(reason: &str, detail: Option<&str>, actor: &str) -> String {
    if actor == "assistant" && reason == "approval_required" {
        return "The Assistant's changes to these rules always need your approval. Nothing changes until you approve.".into();
    }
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
        wait_all: bool,
    },
}

#[derive(Clone)]
struct HeldPart {
    reason: &'static str,
    lines: Vec<String>,
    detail: Option<String>,
}

enum WriteTx {
    Moved,
    Stored {
        withdrew: bool,
        withdrawn: Vec<(Value, bool)>,
        note_card: Option<Value>,
        held_card: Option<Value>,
        held_card_id: Option<String>,
    },
}

/// Validates, judges, persists, and announces an `org_rules_propose` call.
pub(crate) async fn propose(
    s: &Server,
    caller: ProposeCaller,
    args: Value,
) -> Result<ProposeOutcome, ProposeError> {
    let (resolved, parsed, by_chat, managed) = api::db(s.clone(), move |db| {
        if !enabled(db)? {
            return Ok(Err(ProposeError::Refusal(
                "The agent org chart is turned off".into(),
            )));
        }
        let mut resolved = match resolve_scope(db, &caller, &args) {
            Ok(r) => r,
            Err(e) => return Ok(Err(e)),
        };
        resolved.id = match checked_id(db, resolved.kind, &resolved.id) {
            Ok(id) => id,
            Err(Failure(_, msg)) => return Ok(Err(ProposeError::Refusal(msg))),
        };
        let parsed = match parse_text(&args) {
            Ok(p) => p,
            Err(e) => return Ok(Err(e)),
        };
        // Named by its title in the chart, never its chat title: the note reaches Telegram, where a
        // project set to "title" must not show what a chat is called.
        let self_id = members::canonical(db, &caller.session_id)?;
        let by_chat = members::row_optional(db, &self_id)?
            .and_then(|m| m["title"].as_str().map(str::to_owned))
            .unwrap_or_else(|| {
                if resolved.actor == "manager" {
                    "The project's manager chat".to_owned()
                } else {
                    "An agent".to_owned()
                }
            });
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
        Ok(Ok((resolved, parsed, by_chat, managed)))
    })
    .await
    .map_err(ProposeError::from)??;

    let _lock = match &managed {
        Some(m) => Some(s.rules_guard.lock(&m.project_key).await),
        None => None,
    };

    decide(s, resolved, parsed, by_chat, managed).await
}

async fn decide(
    s: &Server,
    resolved: ResolvedScope,
    parsed: ParsedText,
    by_chat: String,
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
        let expected_base = parsed.base_hash.clone();
        api::db(s.clone(), move |db| {
            let label = layer::label(db, kind, &id)?;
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
            if expected_base.as_deref().is_some_and(|h| h != proposal_hash(kind, &id, &accepted, &accepted)) {
                return Ok(Err(ProposeError::Refusal(CHANGED_MEANWHILE.into())));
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
            if diff::held_change_lines(&accepted, &next)
                .as_ref()
                .is_some_and(Vec::is_empty)
            {
                return Ok(Ok(Snapshot::Unchanged(label)));
            }
            // Permissions boundary: Assistant proposals never inherit the optional AI auto-apply setting.
            let wait_all = actor == "assistant" || crate::assistant::settings::ai_rule_changes_wait_for_approval(db);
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
                wait_all,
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
        wait_all,
    } = snapshot
    else {
        let Snapshot::Unchanged(layer) = snapshot else {
            unreachable!()
        };
        return Ok(ProposeOutcome::Unchanged { layer });
    };

    let (added_lines, _, added_headings) = diff::annotated(&accepted, &next);
    let added_all: Vec<(String, Option<String>)> =
        added_lines.into_iter().zip(added_headings).collect();
    let hidden: Vec<String> = added_all
        .iter()
        .filter(|(l, _)| diff::has_hidden_char(l))
        .map(|(l, _)| l.clone())
        .collect();
    let mut held: Option<HeldPart> = None;
    if wait_all {
        let lines: Vec<String> = if !added_all.is_empty() {
            added_all.iter().map(|(l, _)| l.clone()).collect()
        } else {
            diff::changes(&accepted, &next).1
        };
        held = Some(HeldPart {
            reason: "approval_required",
            lines,
            detail: None,
        });
    } else if checks_duties(kind) {
        let visible: Vec<(String, Option<String>)> = added_all
            .into_iter()
            .filter(|(l, _)| !diff::has_hidden_char(l))
            .collect();
        match guard::check_for_duties(s, &approved, &visible).await {
            guard::DutyCheckResult::Ok => {}
            guard::DutyCheckResult::Duty(mut lines) => {
                lines.extend(hidden.iter().cloned());
                held = Some(HeldPart {
                    reason: "duty",
                    lines,
                    detail: None,
                });
            }
            guard::DutyCheckResult::Failed { mut lines, detail } => {
                lines.extend(hidden.iter().cloned());
                held = Some(HeldPart {
                    reason: "check_failed",
                    lines,
                    detail: Some(detail),
                });
            }
        }
    }
    if held.is_none() && !hidden.is_empty() {
        held = Some(HeldPart {
            reason: "hidden_characters",
            lines: hidden,
            detail: None,
        });
    }

    // With part of it held, keep every line in force and only add the non-held added lines so a
    // removed/reworded line stays in force until the user approves its replacement.
    let applied = if wait_all {
        accepted.clone()
    } else if let Some(ref h) = held {
        let (added_since, _) = diff::changes(&accepted, &next);
        keep_and_add(&accepted, &added_since, &h.lines)
    } else {
        next.clone()
    };
    let (added, removed) = diff::changes(&accepted, &applied);
    let changes_now = !added.is_empty() || !removed.is_empty();
    let in_force = if changes_now { &applied } else { &accepted };
    let hash = held.as_ref().map(|_| proposal_hash(kind, &id, in_force, &next));
    if held.is_some()
        && !changes_now
        && before.as_ref().and_then(|b| b.pending_hash.as_deref()) == hash.as_deref()
    {
        let (pending_added, pending_removed) = diff::changes(in_force, &next);
        return Ok(ProposeOutcome::AlreadyHeld { layer: label,
            card_id: held_card_id(s, hash.as_deref().unwrap_or("")).await?,
            pending_added: pending_added.len(), pending_removed: pending_removed.len(),
            pending_lines: next.lines().filter(|l| !l.trim().is_empty()).count() });
    }
    // Source-linked drafts require the user's answer, including when the agent itself
    // subsequently calls its ordinary (potentially auto-applying) rules tool.
    if let Some(pending) = before.as_ref().and_then(|b| b.pending_hash.as_ref()) {
        let pending = pending.clone();
        let protected = api::db(s.clone(), move |db| Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM assistant_cards WHERE kind='rules_change' AND status='open'
             AND json_extract(payload_json,'$.rulesHash')=?1 AND json_type(payload_json,'$.sourceMessage')='object')",
            [pending], |r| r.get::<_, bool>(0))?)).await.map_err(ProposeError::from)?;
        if parsed.source.is_some() || protected {
            return Err(ProposeError::Refusal("This layer already has a pending rules card. Answer it before proposing another draft.".into()));
        }
    }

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
    if let (Some(ref m), true) = (&managed, changes_now) {
        if managed_file::tracked_status(&m.project_path).await != "untracked" {
            return Err(ProposeError::Refusal(format!(
                "The rules could not be saved: {}",
                guard::UNTRACK_MESSAGE
            )));
        }
        let path = std::path::PathBuf::from(&m.project_path);
        let next_file = applied.clone();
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

    let diff_lines = held.as_ref().and_then(|_| diff::held_change_lines(in_force, &next));
    let source_message = parsed.source.clone();
    let base_hash = proposal_hash(kind, &id, in_force, in_force);
    let outcome = {
        let id = id.clone();
        let before = before.clone();
        let applied_db = applied.clone();
        let accepted_db = accepted.clone();
        let next_db = next.clone();
        let hash_db = hash.clone();
        let held_db = held.clone();
        let added_db = added.clone();
        let removed_db = removed.clone();
        let label_db = label.clone();
        let by_chat_db = by_chat.clone();
        let pname_db = pname.clone();
        let pkey_db = project_key.clone();
        let managed_db = managed.clone();
        let note_db = parsed.reason.clone();
        api::db(s.clone(), move |db| {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let cur = read_stored(&tx, kind, &id)?.unwrap_or_default();
            if !unchanged_stored(&cur, before.as_ref()) {
                return Ok(WriteTx::Moved);
            }
            let replaced = cur
                .pending_hash
                .clone()
                .filter(|h| !h.is_empty() && Some(h.as_str()) != hash_db.as_deref());
            let withdrew = replaced.is_some();
            let mut updated = cur;
            if changes_now {
                updated.approved = updated
                    .approved
                    .as_deref()
                    .map(|a| diff::approved_lines_kept(a, &applied_db));
                updated.accepted = Some(applied_db.clone());
            } else if managed_db.is_some() && updated.accepted.is_none() && updated.approved.is_none() {
                // An unedited manager already inherits the template. Keep that effective
                // baseline with its first held proposal so approval checks the same hash.
                updated.accepted = Some(accepted_db);
            }
            updated.proposed = held_db.as_ref().map(|_| next_db.clone());
            updated.pending_hash = hash_db.clone();
            let (change_kind, history_text) = if held_db.is_some() && !changes_now {
                ("ai_proposed", next_db.as_str())
            } else {
                ("ai_added", applied_db.as_str())
            };
            let now = jiff::Timestamp::now().as_millisecond();
            write_layer_tx(&tx, kind, &id, &updated, change_kind, actor, history_text, now)?;

            let mut withdrawn = Vec::new();
            if let Some(old_hash) = replaced {
                let answer = json!({
                    "by": "ppm",
                    "channel": "ppm",
                    "at": now,
                    "note": "Replaced by a newer proposal",
                });
                let ids: Vec<String> = {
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
                    let moved = card_store::cas_in(&tx, &cid, "open", "resolved", Some(&answer), now)?;
                    if let Some(card) = moved.card.filter(|_| moved.ok) {
                        withdrawn.push((card, moved.waiting_moved));
                    }
                }
            }

            let note_card = if changes_now {
                let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
                let mut counts = Vec::new();
                if !added_db.is_empty() {
                    counts.push(format!("added {}", plural(added_db.len(), "line")));
                }
                if !removed_db.is_empty() {
                    counts.push(format!("removed {}", plural(removed_db.len(), "line")));
                }
                let title = format!(
                    "{} {} in {}",
                    guard::clean_card_body(&by_chat_db, 80),
                    counts.join(" and "),
                    guard::clean_card_body(&label_db, 80),
                );
                let body = with_note(RESTORE_TEXT, Some(&note_db));
                let mut payload = json!({
                    "added": guard::clean_lines(&added_db),
                    "removed": guard::clean_lines(&removed_db),
                });
                if let Some(ref pn) = pname_db {
                    payload["openRules"] = json!({"project": pn});
                    payload["projectName"] = json!(pn);
                }
                guard::insert_card_in(
                    &tx,
                    "rules_note",
                    "info",
                    pkey_db.as_deref(),
                    None,
                    &title,
                    &body,
                    &payload,
                    now,
                )?
            } else {
                None
            };

            let held_card = if let (Some(h), Some(hash_str)) = (&held_db, &hash_db) {
                let exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM assistant_cards
                      WHERE status='open' AND kind='rules_change'
                        AND json_extract(payload_json,'$.rulesHash')=?)",
                    [hash_str],
                    |r| r.get(0),
                )?;
                if exists {
                    None
                } else {
                    let mut payload = guard::held_change_payload(diff_lines.as_deref());
                    if let Some(obj) = payload.as_object_mut() {
                        obj.insert("baseHash".into(), json!(base_hash));
                        if let Some(source) = source_message { obj.insert("sourceMessage".into(), source); }
                        obj.insert("rulesHash".into(), json!(hash_str));
                        obj.insert("rulesReason".into(), json!(h.reason));
                        if actor == "assistant" {
                            obj.insert("rulesProposer".into(), json!("assistant"));
                        }
                        if let Some(ref m) = managed_db {
                            obj.insert("projectName".into(), json!(m.project_name));
                        } else {
                            obj.insert("rulesScope".into(), json!({"kind": kind, "id": id}));
                            if let Some(ref pn) = pname_db {
                                obj.insert("projectName".into(), json!(pn));
                            }
                        }
                    }
                    let (card_pkey, card_sid, title, body) = if let Some(ref m) = managed_db {
                        (
                            Some(m.project_key.as_str()),
                            Some(m.session_id.as_str()),
                            if actor == "assistant" { "The PPM Assistant proposed manager rules" } else { "The manager changed its rules" }.to_owned(),
                            with_note(
                                &held_text_for_actor(h.reason, h.detail.as_deref(), actor),
                                Some(&note_db),
                            ),
                        )
                    } else {
                        (
                            pkey_db.as_deref(),
                            None,
                            if actor == "assistant" { format!("The PPM Assistant proposed {} rules", guard::clean_card_body(&label_db, 80)) } else { format!(
                                "{} proposed a change to its rules ({})",
                                by_words(actor),
                                guard::clean_card_body(&label_db, 80)
                            ) },
                            with_note(
                                &held_text_for_actor(h.reason, h.detail.as_deref(), actor),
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
                }
            } else {
                None
            };

            let held_card_id = if let Some(hash) = hash_db.as_deref() {
                Some(tx.query_row("SELECT id FROM assistant_cards WHERE kind='rules_change' AND status='open' AND json_extract(payload_json,'$.rulesHash')=?1", [hash], |r| r.get::<_, String>(0))?)
            } else { None };
            tx.commit()?;
            Ok(WriteTx::Stored {
                withdrew,
                withdrawn,
                note_card,
                held_card,
                held_card_id,
            })
        })
        .await
        .map_err(ProposeError::from)?
    };

    match outcome {
        WriteTx::Moved => {
            if let (Some(ref m), true) = (&managed, changes_now) {
                let path = std::path::PathBuf::from(&m.project_path);
                let prev_file = accepted.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    managed_file::write_rules_file(&path, &prev_file)
                })
                .await;
            }
            Err(ProposeError::Refusal(CHANGED_MEANWHILE.into()))
        }
        WriteTx::Stored {
            withdrew,
            withdrawn,
            note_card,
            held_card,
            held_card_id,
        } => {
            for (card, waiting_moved) in withdrawn {
                card_store::announce(s, &card, waiting_moved, "changed").await;
            }
            if let Some(card) = note_card {
                card_store::announce(s, &card, false, "created").await;
            }
            if let Some(card) = held_card {
                card_store::announce(s, &card, true, "created").await;
            }
            review::sweep_stale_rules_cards(s).await;
            if let Some(ref m) = managed {
                crate::assistant::announce_managers_for(s, &[m.project_name.clone()]).await;
            }
            let (pending_added, pending_removed) = diff::changes(in_force, &next);
            match (held, hash) {
                (Some(h), Some(hash)) => Ok(ProposeOutcome::Held {
                    card_id: held_card_id.ok_or_else(|| ProposeError::Internal("Held proposal has no approval card".into()))?,
                    pending_added: pending_added.len(), pending_removed: pending_removed.len(),
                    pending_lines: next.lines().filter(|l| !l.trim().is_empty()).count(),
                    layer: label,
                    reason: h.reason,
                    hash,
                    lines: h.lines,
                    added,
                    removed,
                    withdrew,
                }),
                _ => Ok(ProposeOutcome::Applied {
                    layer: label,
                    added,
                    removed,
                    withdrew,
                }),
            }
        }
    }
}

/// Whether an AI's new lines in this layer go through the duty check (`org-rules-propose.ts`): only a
/// layer other chats read as PPM's own rules, `dept` and `reports`. `self` reaches only its writer, and
/// the project layer is the manager's own rules, which reach the manager chat alone.
fn checks_duties(kind: &str) -> bool {
    kind != "self" && kind != "project"
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_layers_other_chats_read_go_through_the_duty_check() {
        assert!(checks_duties("dept"));
        assert!(checks_duties("reports"));
        assert!(!checks_duties("self"));
        assert!(!checks_duties("project"));
    }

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
    fn keep_and_add_preserves_existing_lines_and_skips_held() {
        assert_eq!(
            keep_and_add("- Keep old\n", &["- Safe new".into(), "- Duty new".into()], &["- Duty new".into()]),
            "- Keep old\n- Safe new\n"
        );
        assert_eq!(
            keep_and_add("- Keep old\n", &["- Duty new".into()], &["- Duty new".into()]),
            "- Keep old\n"
        );
    }

    #[test]
    fn parse_text_enforces_limits_and_mode() {
        assert!(parse_text(&json!({"text": "   ", "reason": "ok"})).is_err());
        assert!(parse_text(&json!({"text": "a".repeat(16 * 1024), "reason": "ok"})).is_ok());
        assert!(parse_text(&json!({"text": "a".repeat(16 * 1024 + 1), "reason": "ok"})).is_err());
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
