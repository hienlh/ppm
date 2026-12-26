//! `manager_spec_*` tools on `ppm-sessions` MCP (`manager-spec-actions.ts`,
//! `manager-spec-tools.ts`, `manager-approvals-db.ts`, `manager-spec-live.ts`).
use super::{manager_hold, read, scheduler, submit, tasks, testing, valid};
use crate::assistant::managers::spec_grant;
use crate::{
    api::{self, Failure},
    collab::approvals,
    journal::{sections, write as journal_write},
    mcp_http::text_result,
    Server,
};
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Map, Value};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::LazyLock,
};

pub(crate) const NOT_THE_MANAGER: &str =
    "Only this project's manager chat can manage its specs for the user. Ask the user, or the manager chat, instead.";
pub(crate) const MANAGER_ACTION_REASON_MAX: usize = 500;
pub(crate) const MAX_PARALLEL_TASKS: usize = 3;

pub(crate) const TOOLS: [&str; 5] = [
    "manager_spec_status",
    "manager_spec_review",
    "manager_spec_task",
    "manager_spec_run",
    "manager_spec_setup",
];

const REVIEW_PHASES: [&str; 4] = ["requirements", "design", "tasks", "drawing"];

pub(crate) fn is_tool(name: &str) -> bool {
    TOOLS.contains(&name)
}

#[derive(Clone, Debug)]
struct ManagerRef {
    session_id: String,
    project_name: String,
    project_path: String,
    project_key: String,
    approves: bool,
}

#[derive(Debug)]
struct ActionOutcome {
    ok: bool,
    text: String,
    data: Option<Value>,
}

impl ActionOutcome {
    fn ok(text: impl Into<String>, data: Option<Value>) -> Self {
        Self {
            ok: true,
            text: text.into(),
            data,
        }
    }
    fn no(text: impl Into<String>) -> Self {
        Self {
            ok: false,
            text: text.into(),
            data: None,
        }
    }
    fn into_mcp_result(self) -> Value {
        let text = match (self.ok, self.data) {
            (true, Some(data)) => {
                let pretty = serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string());
                format!("{}\n{pretty}", self.text)
            }
            _ => self.text,
        };
        text_result(&text, !self.ok)
    }
}

fn str_arg(args: &Map<String, Value>, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn reason_of(args: &Map<String, Value>) -> Result<String, ActionOutcome> {
    let Some(reason) = str_arg(args, "reason") else {
        return Err(ActionOutcome::no(
            "`reason` is required: say in a sentence why, for the user's history.",
        ));
    };
    if js_len(&reason) > MANAGER_ACTION_REASON_MAX {
        return Err(ActionOutcome::no(format!(
            "`reason` is at most {MANAGER_ACTION_REASON_MAX} characters."
        )));
    }
    Ok(reason)
}

fn manager_ref_for_in_db(
    db: &Connection,
    s: &Server,
    session_id: &str,
) -> rusqlite::Result<Option<ManagerRef>> {
    let aliases = manager_hold::session_aliases_in_db(db, s, session_id);
    for candidate in aliases {
        let row = db
            .query_row(
                &crate::chat::remembered_approvals::key_join("SELECT m.session_id, p.name, p.path, m.project_key, m.approves
                   FROM manager_chats m
                   JOIN projects p ON p.path = m.project_key
                  WHERE m.session_id = ?1
                  LIMIT 1"),
                [&candidate],
                |r| {
                    Ok(ManagerRef {
                        session_id: r.get(0)?,
                        project_name: r.get(1)?,
                        project_path: r.get(2)?,
                        project_key: r.get(3)?,
                        approves: r.get(4)?,
                    })
                },
            )
            .optional()?;
        if row.is_some() {
            return Ok(row);
        }
    }
    Ok(None)
}

async fn gate(
    s: &Server,
    project: &str,
    caller_session: &str,
    grant: bool,
) -> Result<ManagerRef, ActionOutcome> {
    if project == crate::assistant::sessions::PROJECT {
        return Err(ActionOutcome::no(NOT_THE_MANAGER));
    }
    let s_db = s.clone();
    let sid = caller_session.to_owned();
    let m = api::db(s.clone(), move |db| Ok(manager_ref_for_in_db(db, &s_db, &sid)?))
        .await
        .map_err(|e| ActionOutcome::no(e.1))?;
    let Some(m) = m else {
        return Err(ActionOutcome::no(NOT_THE_MANAGER));
    };
    if !grant || m.approves {
        return Ok(m);
    }
    let asked = approvals::request(
        s,
        &m.project_name,
        &m.session_id,
        json!({ "kind": "spec_manager", "projectName": m.project_name }),
        false,
    )
    .await;
    match asked {
        approvals::Outcome::Refused { message, .. } => Err(ActionOutcome::no(format!(
            "Not allowed: {message} Nothing was done. You can ask again later by calling the tool again."
        ))),
        approvals::Outcome::Allowed(_) => {
            let s_tx = s.clone();
            let sid_tx = caller_session.to_owned();
            let expected_key = m.project_key.clone();
            let project_name = m.project_name.clone();
            let result = api::db(s.clone(), move |db| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let Some(now) = manager_ref_for_in_db(&tx, &s_tx, &sid_tx)? else {
                    return Ok(None);
                };
                if now.project_key != expected_key {
                    return Ok(None);
                }
                // False when the user switched it on in Settings while the card was open: nothing more to record.
                let granted = spec_grant::grant(
                    &tx,
                    &now.project_key,
                    &now.session_id,
                    &now.project_name,
                    spec_grant::GRANTED_ON_CARD,
                )?;
                let managers = crate::assistant::managers::summaries(&tx, &s_tx)?;
                tx.commit()?;
                Ok(Some((ManagerRef { approves: true, ..now }, granted, managers)))
            })
            .await
            .map_err(|e| ActionOutcome::no(e.1))?;
            let Some((updated, granted, managers)) = result else {
                return Err(ActionOutcome::no(NOT_THE_MANAGER));
            };
            if granted {
                spec_grant::announce_grant(s, &project_name, managers);
            }
            Ok(updated)
        }
    }
}

fn announce_spec_actions(s: &Server, project_name: &str) {
    let _ = s.events.send(
        json!({
            "type": "assistant:manager_spec_actions_changed",
            "projectName": project_name
        })
        .to_string(),
    );
}

fn flatten_journal_entry(text: &str, max: usize) -> String {
    static BREAKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*[\r\n]+\s*").unwrap());
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
    let flat = BREAKS.replace_all(text, " / ");
    let flat = SPACES.replace_all(&flat, " ");
    let flat = flat.trim();
    let chars: Vec<char> = flat.chars().collect();
    if chars.len() > max {
        format!("{}…", chars[..max - 1].iter().collect::<String>())
    } else {
        flat.to_owned()
    }
}

fn format_manager_journal_line(time: &str, text: &str) -> String {
    static LEAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[#>*+-]+\s*").unwrap());
    let clean = LEAD.replace(text, "");
    format!("- {time} · **Quyết định** · {clean}")
}

struct NewAction<'a> {
    spec_slug: &'a str,
    action: &'a str,
    phase: Option<&'a str>,
    task_id: Option<&'a str>,
    detail: Option<Value>,
    summary: String,
    reason: &'a str,
}

async fn record_action(s: &Server, m: &ManagerRef, a: NewAction<'_>) -> Result<(), Failure> {
    let project_key = m.project_key.clone();
    let project_path = m.project_path.clone();
    let project_name = m.project_name.clone();
    let manager_session_id = m.session_id.clone();
    let spec_slug = a.spec_slug.to_owned();
    let action = a.action.to_owned();
    let phase = a.phase.map(str::to_owned);
    let task_id = a.task_id.map(str::to_owned);
    let detail = a.detail.map(|v| v.to_string());
    let summary = a.summary;
    let reason = a.reason.to_owned();
    let write_journal = action != "grant" && action != "revoke";
    let journal_raw = format!("Manager: {summary} — {reason}");
    let scrubbed = crate::memory::redact_secrets(&s.vault.scrubber.scrub(&journal_raw, None));
    let flat = flatten_journal_entry(&scrubbed, 500);
    let zoned = jiff::Zoned::now();
    let day = zoned.date().to_string();
    let time = format!("{:02}:{:02}", zoned.hour(), zoned.minute());
    let line = format_manager_journal_line(&time, &flat);
    let at = jiff::Timestamp::now().as_millisecond();

    let day_for_db = day.clone();
    let journal_changed = api::db(s.clone(), move |db| {
        db.execute(
            "INSERT INTO manager_approvals
             (project_key, manager_session_id, spec_slug, action, phase, task_id, detail, summary, reason, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                project_key,
                manager_session_id,
                spec_slug,
                action,
                phase,
                task_id,
                detail,
                summary,
                reason,
                at
            ],
        )?;
        let mut j_changed = false;
        if write_journal {
            let actor = json!({
                "kind": "chat",
                "label": "Manager chat",
                "sessionId": manager_session_id,
            });
            match journal_write::change(db, &project_path, &day_for_db, &actor, "append", |prev| {
                sections::append_to_section(prev, "## Log", &line)
            }) {
                Ok((_, changed)) => j_changed = changed,
                Err(err) => {
                    log_warn!("manager-specs", "could not write the journal of {project_name}: {err}");
                }
            }
        }
        Ok(j_changed)
    })
    .await?;

    if journal_changed {
        let _ = s.events.send(
            json!({"type": "journal:changed", "project": m.project_name, "day": day}).to_string(),
        );
    }
    announce_spec_actions(s, &m.project_name);
    Ok(())
}

async fn spec_of(
    s: &Server,
    m: &ManagerRef,
    raw: Option<&Value>,
) -> Result<Result<Value, ActionOutcome>, Failure> {
    let Some(slug) = raw
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty() && valid(v))
        .map(str::to_owned)
    else {
        return Ok(Err(ActionOutcome::no(
            "`slug` must name a spec of this project (manager_spec_status lists them).",
        )));
    };
    let s_db = s.clone();
    let name = m.project_name.clone();
    let path = m.project_path.clone();
    let slugs = api::db(s.clone(), move |_db| read::slugs(&s_db, &name, &path)).await?;
    if !slugs.iter().any(|x| x == &slug) {
        return Ok(Err(ActionOutcome::no(format!(
            "There is no spec \"{slug}\" in {}.",
            m.project_name
        ))));
    }
    let view = read::detail(s.clone(), m.project_name.clone(), slug).await?;
    Ok(Ok(view))
}

async fn is_own_spec(s: &Server, m: &ManagerRef, view: &Value) -> bool {
    let Some(driver) = view["sessionId"].as_str().filter(|v| !v.is_empty()) else {
        return false;
    };
    let s_db = s.clone();
    let mgr_id = m.session_id.clone();
    let driver_id = driver.to_owned();
    api::db(s.clone(), move |db| {
        let mine = manager_hold::session_aliases_in_db(db, &s_db, &mgr_id);
        let canon = manager_hold::canonical_session_in_db(db, &s_db, &driver_id);
        Ok(mine.contains(&driver_id) || mine.contains(&canon))
    })
    .await
    .unwrap_or(false)
}

fn describe_spec(v: &Value, is_own: bool) -> Value {
    let current = v["current"].as_str().unwrap_or("requirements");
    let waiting = if current != "execution" && v["phases"][current]["submitted"] == true {
        Some(current)
    } else {
        None
    };
    // ppm-rs improvement (docs/deviations.md): a drawing with files and no current approval waits
    // for review too, ahead of design.md, which cannot be approved before it.
    let drawing_waits = v["needsDrawing"] == true
        && matches!(v["drawing"].as_str(), Some("draft" | "stale"))
        && matches!(waiting, None | Some("design"));
    let waiting = if drawing_waits { Some("drawing") } else { waiting };

    let mut phases_map = Map::new();
    for p in ["requirements", "design", "tasks"] {
        let ph = &v["phases"][p];
        let approval = &v["approvals"][p];
        let approved_by = if approval["by"].is_object() {
            json!("manager")
        } else if approval.is_object() {
            json!("user")
        } else {
            Value::Null
        };
        let mut entry = Map::new();
        entry.insert("status".into(), ph["status"].clone());
        entry.insert("submitted".into(), ph["submitted"].clone());
        entry.insert("approvedBy".into(), approved_by);
        if let Some(blocked) = ph["approveBlocked"].as_str() {
            entry.insert("approveBlocked".into(), json!(blocked));
        }
        phases_map.insert(p.into(), Value::Object(entry));
    }

    let empty = Vec::new();
    let all_tasks = v["tasks"].as_array().unwrap_or(&empty);
    let required: Vec<&Value> = all_tasks.iter().filter(|t| t["optional"] != true).collect();
    let done_count = required.iter().filter(|t| t["done"] == true).count();
    let task_list: Vec<Value> = all_tasks
        .iter()
        .map(|t| {
            let mut item = Map::new();
            item.insert("id".into(), t["id"].clone());
            item.insert("title".into(), t["title"].clone());
            item.insert("status".into(), t["status"].clone());
            item.insert("next".into(), t["next"].clone());
            if let Some(reason) = t["blockedReason"].as_str() {
                item.insert("blocked".into(), json!(reason));
            }
            Value::Object(item)
        })
        .collect();
    let mut tasks_obj = Map::new();
    tasks_obj.insert("done".into(), json!(done_count));
    tasks_obj.insert("total".into(), json!(required.len()));
    tasks_obj.insert("list".into(), Value::Array(task_list));

    let run = if v["run"].is_object() {
        let mut r = Map::new();
        r.insert("active".into(), v["run"]["active"].clone());
        r.insert("live".into(), v["runLive"].clone());
        r.insert("wave".into(), v["run"]["wave"].clone());
        Value::Object(r)
    } else {
        Value::Null
    };

    let suite_new_failures = v["suite"]["newFailures"]
        .as_array()
        .map_or(0, Vec::len);

    let mut out = Map::new();
    out.insert("slug".into(), v["slug"].clone());
    out.insert("title".into(), v["title"].clone());
    out.insert("kind".into(), v["kind"].clone());
    out.insert("checks".into(), v["checks"].clone());
    out.insert("current".into(), v["current"].clone());
    out.insert("waitingForReview".into(), json!(waiting));
    if let Some(w) = waiting {
        let file = if w == "drawing" {
            json!(format!("designs/{}/", v["designSlug"].as_str().unwrap_or_default()))
        } else {
            v["phases"][w]["file"].clone()
        };
        out.insert("file".into(), file);
    }
    if v["needsDrawing"] == true {
        out.insert("drawing".into(), v["drawing"].clone());
    }
    out.insert("phases".into(), Value::Object(phases_map));
    out.insert("tasks".into(), Value::Object(tasks_obj));
    out.insert("run".into(), run);
    out.insert("suiteNewFailures".into(), json!(suite_new_failures));
    out.insert("chat".into(), v["sessionId"].clone());
    if is_own {
        out.insert(
            "yours".into(),
            json!("You drive this spec yourself. You may still review its documents and drawing; the user can take an approval back."),
        );
    }
    Value::Object(out)
}

/// What resetting a task in this state does to the work around it (`resetWarning` in TS).
pub(crate) fn reset_warning(status: &str, checks: &str, chat: Option<&str>) -> String {
    let where_str = chat.map(|c| format!(" (chat {c})")).unwrap_or_default();
    if status == "running" {
        return format!(
            "Its chat{where_str} may still be working on it: PPM now refuses that chat's task_red, task_green and task_done for this task until it is started again. Nothing in the files was undone."
        );
    }
    if status == "red" {
        let chat_note = if where_str.is_empty() {
            String::new()
        } else {
            format!(" Its chat{where_str} is refused on task_green until the task is started again.")
        };
        return format!(
            "Its tests had been locked after their failing run; they are unlocked now, so a chat can change those tests before the task is started again — Thorough's guard against editing tests to make them pass is lifted for this task.{chat_note} Nothing in the files was undone."
        );
    }
    if status == "done" {
        return if checks == "thorough" {
            "The task counts as not done again: Run all and Start task will run it again. Its code stays as it is.".to_owned()
        } else {
            "In Standard a ticked box in tasks.md still counts the task as done: untick it to run it again. Its code stays as it is.".to_owned()
        };
    }
    "Its failure is cleared; it can be started again. Nothing in the files was undone.".to_owned()
}

/// What Run all will start, in words (`runPlan` in TS).
pub(crate) fn run_plan(
    checks: &str,
    test_command: Option<(&str, &str)>,
    tasks: usize,
    wave_sizes: &[usize],
    mode: &str,
    max_parallel: usize,
) -> String {
    let waves = wave_sizes.len();
    let chats = if mode == "chat" {
        format!(
            "It opens no new chat: the spec's own chat runs the {tasks} open task(s) in {waves} wave(s), one subagent per task, tasks of a wave sharing no files side by side."
        )
    } else {
        let peak = wave_sizes.iter().copied().max().unwrap_or(0);
        format!(
            "It opens {tasks} new chat(s), one per task, in {waves} wave(s), at most {} at once.",
            max_parallel.min(peak)
        )
    };
    let tests = match (checks == "thorough", test_command) {
        (true, Some((task_cmd, suite_cmd))) => format!(
            " PPM runs each task's own tests twice (red, then green: `{task_cmd}`) and the whole suite (`{suite_cmd}`) once tasks running side by side have finished, about once per wave ({waves} wave(s))."
        ),
        _ => " This spec is Standard: PPM itself runs no tests (the chats may run their own).".to_owned(),
    };
    format!("{chats}{tests}")
}

fn normalize_path_for_compare(raw: &str) -> PathBuf {
    let p = Path::new(raw);
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn chat_of_in_db(
    db: &Connection,
    s: &Server,
    m: &ManagerRef,
    raw: Option<&Value>,
) -> Result<String, ActionOutcome> {
    let Some(asked) = raw
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
    else {
        return Err(ActionOutcome::no(
            "`session_id` must name a chat of this project.",
        ));
    };
    let id = manager_hold::canonical_session_in_db(db, s, asked);
    let mgr_aliases = manager_hold::session_aliases_in_db(db, s, &m.session_id);
    if id == m.session_id || mgr_aliases.contains(&id) {
        return Err(ActionOutcome::no(
            "You cannot put yourself on a spec: a spec you drive is the user's to review.",
        ));
    }
    let is_asst: bool = db
        .query_row(
            "SELECT EXISTS(
                SELECT 1 FROM assistant_sessions a
                LEFT JOIN codex_sessions c ON c.id = a.id
                WHERE a.id = ?1 OR c.thread_id = ?1
            )",
            [&id],
            |r| r.get(0),
        )
        .unwrap_or(false);
    let is_design: bool = db
        .query_row(
            "SELECT EXISTS(
                SELECT 1 FROM session_designs d
                LEFT JOIN codex_sessions cx ON cx.id = d.session_id
                LEFT JOIN antigravity_sessions ag ON ag.id = d.session_id
                LEFT JOIN cursor_sessions cur ON cur.id = d.session_id
                WHERE d.session_id = ?1 OR cx.thread_id = ?1 OR ag.acp_id = ?1 OR cur.cli_id = ?1
            )",
            [&id],
            |r| r.get(0),
        )
        .unwrap_or(false);
    if is_asst || is_design {
        return Err(ActionOutcome::no("That chat cannot drive a spec."));
    }
    let stored_path: Option<String> = db
        .query_row(
            "SELECT p.path
               FROM chat_sessions s
               JOIN projects p ON p.name = s.project
               LEFT JOIN codex_sessions cx ON cx.id = s.id
               LEFT JOIN antigravity_sessions ag ON ag.id = s.id
               LEFT JOIN cursor_sessions cur ON cur.id = s.id
              WHERE s.id = ?1 OR cx.thread_id = ?1 OR ag.acp_id = ?1 OR cur.cli_id = ?1
              LIMIT 1",
            [&id],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    let Some(path) = stored_path else {
        return Err(ActionOutcome::no(format!(
            "That chat is not a chat of {}.",
            m.project_name
        )));
    };
    if normalize_path_for_compare(&path) != normalize_path_for_compare(&m.project_path) {
        return Err(ActionOutcome::no(format!(
            "That chat is not a chat of {}.",
            m.project_name
        )));
    }
    Ok(id)
}

async fn handle_status(
    s: &Server,
    project: &str,
    session: &str,
    args: &Map<String, Value>,
) -> Result<ActionOutcome, Failure> {
    let m = match gate(s, project, session, false).await {
        Ok(m) => m,
        Err(outcome) => return Ok(outcome),
    };
    let granted = if m.approves {
        "You manage this project's specs for the user."
    } else {
        "You do not manage specs yet: your first action shows the user a card asking to allow it, once."
    };
    if let Some(raw_slug) = args.get("slug") {
        let view = match spec_of(s, &m, Some(raw_slug)).await? {
            Ok(v) => v,
            Err(outcome) => return Ok(outcome),
        };
        let own = is_own_spec(s, &m, &view).await;
        let mut data = Map::new();
        data.insert("spec".into(), describe_spec(&view, own));
        return Ok(ActionOutcome::ok(granted, Some(Value::Object(data))));
    }
    let summaries = read::list_summaries(s.clone(), m.project_name.clone()).await?;
    let mut specs = Vec::new();
    for item in summaries.as_array().into_iter().flatten() {
        let Some(slug) = item["slug"].as_str() else {
            continue;
        };
        if let Ok(view) = read::detail(s.clone(), m.project_name.clone(), slug.to_owned()).await {
            let own = is_own_spec(s, &m, &view).await;
            specs.push(describe_spec(&view, own));
        }
    }
    let mut data = Map::new();
    data.insert("project".into(), json!(m.project_name));
    data.insert("specs".into(), Value::Array(specs));
    Ok(ActionOutcome::ok(granted, Some(Value::Object(data))))
}

async fn handle_review(
    s: &Server,
    project: &str,
    session: &str,
    args: &Map<String, Value>,
) -> Result<ActionOutcome, Failure> {
    let Some(phase) = args
        .get("phase")
        .and_then(Value::as_str)
        .filter(|p| REVIEW_PHASES.contains(p))
    else {
        return Ok(ActionOutcome::no(format!(
            "`phase` must be one of {}.",
            REVIEW_PHASES.join(", ")
        )));
    };
    let Some(decision) = args
        .get("decision")
        .and_then(Value::as_str)
        .filter(|d| matches!(*d, "approve" | "request_changes" | "leave_to_user"))
    else {
        return Ok(ActionOutcome::no(
            "`decision` must be \"approve\", \"request_changes\" or \"leave_to_user\".",
        ));
    };
    let reason = match reason_of(args) {
        Ok(r) => r,
        Err(outcome) => return Ok(outcome),
    };
    let note = str_arg(args, "note");
    if decision == "request_changes" && note.is_none() {
        return Ok(ActionOutcome::no(
            "`note` is required with request_changes: say what should change; the spec's chat gets it word for word.",
        ));
    }
    if let Some(ref n) = note {
        if js_len(n) > 4000 {
            return Ok(ActionOutcome::no("`note` is at most 4000 characters."));
        }
    }
    let m = match gate(s, project, session, true).await {
        Ok(m) => m,
        Err(outcome) => return Ok(outcome),
    };
    let view = match spec_of(s, &m, args.get("slug")).await? {
        Ok(v) => v,
        Err(outcome) => return Ok(outcome),
    };
    let slug = view["slug"].as_str().unwrap_or_default().to_owned();
    let title = view["title"].as_str().unwrap_or_default().to_owned();
    let what = if phase == "drawing" {
        "the UI drawing".to_owned()
    } else {
        view["phases"][phase]["file"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };

    if decision == "leave_to_user" {
        s.spec_holds.settle(s, &m.project_path, &slug, phase, true);
        record_action(
            s,
            &m,
            NewAction {
                spec_slug: &slug,
                action: "leave_to_user",
                phase: Some(phase),
                task_id: None,
                detail: None,
                summary: format!("Left {what} of \"{title}\" to the user"),
                reason: &reason,
            },
        )
        .await?;
        return Ok(ActionOutcome::ok(
            format!(
                "Left to the user: they are notified now that {what} waits for their review. If they need your view to decide, file report_to_assistant with kind needs_decision."
            ),
            None,
        ));
    }

    if decision == "request_changes" {
        let note = note.unwrap();
        super::request_changes_and_tell(
            s.clone(),
            m.project_name.clone(),
            slug.clone(),
            phase.to_owned(),
            note.clone(),
            true,
        )
        .await?;
        s.spec_holds.settle(s, &m.project_path, &slug, phase, false);
        record_action(
            s,
            &m,
            NewAction {
                spec_slug: &slug,
                action: "request_changes",
                phase: Some(phase),
                task_id: None,
                detail: Some(json!({ "note": note })),
                summary: format!("Asked for changes to {what} of \"{title}\""),
                reason: &reason,
            },
        )
        .await?;
        return Ok(ActionOutcome::ok(
            format!("Changes requested: the spec's chat was asked to change {what} and submit it again."),
            None,
        ));
    }

    let by = json!({
        "kind": "manager",
        "sessionId": m.session_id,
        "reason": reason,
    });
    let approved = match submit::approve_and_tell(
        s.clone(),
        m.project_name.clone(),
        slug.clone(),
        phase.to_owned(),
        true,
        Some(by),
    )
    .await
    {
        Ok(res) => res,
        Err(Failure(status, msg)) if status == axum::http::StatusCode::CONFLICT => {
            return Ok(ActionOutcome::no(format!("Not approved: {msg}")));
        }
        Err(e) => return Err(e),
    };
    s.spec_holds.settle(s, &m.project_path, &slug, phase, false);
    record_action(
        s,
        &m,
        NewAction {
            spec_slug: &slug,
            action: "approve",
            phase: Some(phase),
            task_id: None,
            detail: None,
            summary: format!("Approved {what} of \"{title}\""),
            reason: &reason,
        },
    )
    .await?;
    let after = &approved["spec"];
    let baseline = if phase == "tasks"
        && after["checks"] == "thorough"
        && after["current"] == "execution"
    {
        after["testCommand"]["suite"]
            .as_str()
            .map(|suite| {
                format!(
                    " PPM is now running the whole suite once (`{suite}`) to record the baseline of failures that already exist."
                )
            })
            .unwrap_or_default()
    } else {
        String::new()
    };
    Ok(ActionOutcome::ok(
        format!(
            "Approved {what}; the spec's chat was told to go on. The user sees \"Approved by manager\" with your reason and can take it back while nothing after it has been approved.{baseline}"
        ),
        None,
    ))
}

async fn handle_task(
    s: &Server,
    project: &str,
    session: &str,
    args: &Map<String, Value>,
) -> Result<ActionOutcome, Failure> {
    let Some(action) = args
        .get("action")
        .and_then(Value::as_str)
        .filter(|a| matches!(*a, "run" | "reset"))
    else {
        return Ok(ActionOutcome::no("`action` must be \"run\" or \"reset\"."));
    };
    let id = match args.get("task") {
        Some(Value::Number(n)) => Some(n.to_string()),
        Some(Value::String(v)) => {
            let trimmed = v.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        _ => None,
    };
    let Some(id) = id.filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())) else {
        return Ok(ActionOutcome::no(
            "`task` must be a task number of the spec, like \"3\".",
        ));
    };
    let reason = match reason_of(args) {
        Ok(r) => r,
        Err(outcome) => return Ok(outcome),
    };
    let m = match gate(s, project, session, true).await {
        Ok(m) => m,
        Err(outcome) => return Ok(outcome),
    };
    let view = match spec_of(s, &m, args.get("slug")).await? {
        Ok(v) => v,
        Err(outcome) => return Ok(outcome),
    };
    let slug = view["slug"].as_str().unwrap_or_default().to_owned();
    let title = view["title"].as_str().unwrap_or_default().to_owned();
    let Some(task) = view["tasks"]
        .as_array()
        .and_then(|rows| rows.iter().find(|t| t["id"].as_str() == Some(id.as_str())))
    else {
        return Ok(ActionOutcome::no(format!("\"{title}\" has no task {id}.")));
    };
    let task_title = task["title"].as_str().unwrap_or_default().to_owned();

    if action == "run" {
        match tasks::run_in_spec_chat(s.clone(), m.project_name.clone(), slug.clone(), id.clone()).await {
            Ok(msg) => {
                record_action(
                    s,
                    &m,
                    NewAction {
                        spec_slug: &slug,
                        action: "run_task",
                        phase: None,
                        task_id: Some(&id),
                        detail: None,
                        summary: format!("Ran task {id} \"{task_title}\" of \"{title}\""),
                        reason: &reason,
                    },
                )
                .await?;
                return Ok(ActionOutcome::ok(msg, None));
            }
            Err(Failure(status, msg)) if status.is_client_error() => {
                return Ok(ActionOutcome::no(format!("Not run: {msg}")));
            }
            Err(e) => return Err(e),
        }
    }

    let before = task["status"].as_str().unwrap_or("todo").to_owned();
    if task["run"].is_null() {
        return Ok(ActionOutcome::no(format!(
            "Task {id} has not started, so there is nothing to reset."
        )));
    }
    let chat = task["run"]["sessionId"].as_str().map(str::to_owned);
    let checks = view["checks"].as_str().unwrap_or("standard");
    let warning = reset_warning(&before, checks, chat.as_deref());
    tasks::reset_task(s.clone(), m.project_name.clone(), slug.clone(), id.clone()).await?;
    let mut detail = Map::new();
    detail.insert("before".into(), json!(before));
    if let Some(ref c) = chat {
        detail.insert("chat".into(), json!(c));
    }
    record_action(
        s,
        &m,
        NewAction {
            spec_slug: &slug,
            action: "reset_task",
            phase: None,
            task_id: Some(&id),
            detail: Some(Value::Object(detail)),
            summary: format!("Reset task {id} \"{task_title}\" of \"{title}\" (was {before})"),
            reason: &reason,
        },
    )
    .await?;
    Ok(ActionOutcome::ok(
        format!("Task {id} is back to not started (it was {before}). {warning}"),
        None,
    ))
}

async fn handle_run(
    s: &Server,
    project: &str,
    session: &str,
    args: &Map<String, Value>,
) -> Result<ActionOutcome, Failure> {
    let Some(action) = args
        .get("action")
        .and_then(Value::as_str)
        .filter(|a| matches!(*a, "run_all" | "stop" | "check_suite"))
    else {
        return Ok(ActionOutcome::no(
            "`action` must be \"run_all\", \"stop\" or \"check_suite\".",
        ));
    };
    let mode = match args.get("mode") {
        None => "chat",
        Some(Value::String(m)) if matches!(m.as_str(), "chat" | "sessions") => m.as_str(),
        _ => {
            return Ok(ActionOutcome::no(
                "`mode` must be \"chat\" (the default) or \"sessions\".",
            ));
        }
    };
    let reason = match reason_of(args) {
        Ok(r) => r,
        Err(outcome) => return Ok(outcome),
    };
    let m = match gate(s, project, session, true).await {
        Ok(m) => m,
        Err(outcome) => return Ok(outcome),
    };
    let view = match spec_of(s, &m, args.get("slug")).await? {
        Ok(v) => v,
        Err(outcome) => return Ok(outcome),
    };
    let slug = view["slug"].as_str().unwrap_or_default().to_owned();
    let title = view["title"].as_str().unwrap_or_default().to_owned();
    let confirm = args.get("confirm").and_then(Value::as_bool) == Some(true);

    if action == "stop" {
        let running: Vec<String> = view["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| matches!(t["status"].as_str(), Some("running" | "red")))
            .filter_map(|t| t["id"].as_str().map(str::to_owned))
            .collect();
        if !s.spec_schedulers.live(&m.project_name, &slug) && view["run"].is_null() {
            return Ok(ActionOutcome::no(format!("\"{title}\" has no run to stop.")));
        }
        let message = tasks::stop_run(s.clone(), m.project_name.clone(), slug.clone()).await?;
        record_action(
            s,
            &m,
            NewAction {
                spec_slug: &slug,
                action: "stop",
                phase: None,
                task_id: None,
                detail: Some(json!({ "tasks": running })),
                summary: format!("Stopped the run of \"{title}\""),
                reason: &reason,
            },
        )
        .await?;
        let cut = if running.is_empty() {
            String::new()
        } else {
            let names = running
                .iter()
                .map(|id| format!("task {id}"))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                " The turns of the task chats running {names} were stopped mid-way; their unsaved work stays in those chats and in the files as they left them."
            )
        };
        return Ok(ActionOutcome::ok(format!("{message}{cut}"), None));
    }

    if action == "check_suite" {
        let suite = view["testCommand"]["suite"]
            .as_str()
            .filter(|s| !s.is_empty());
        if suite.is_none() || !view["approvals"]["design"].is_object() {
            return Ok(ActionOutcome::no(
                "This spec has no approved suite command (design.md's ppm-test block).",
            ));
        }
        let suite = suite.unwrap();
        if !confirm {
            let mut data = Map::new();
            data.insert("preview".into(), json!(true));
            data.insert("command".into(), json!(suite));
            return Ok(ActionOutcome::ok(
                format!(
                    "Preview only, nothing ran. Checking the suite runs `{suite}` once in {}, which can take minutes and load the machine. Call again with confirm: true to run it.",
                    m.project_name
                ),
                Some(Value::Object(data)),
            ));
        }
        let res = testing::suite(s.clone(), m.project_name.clone(), slug.clone()).await?;
        let ok = res["ok"] == true;
        let msg = res["message"].as_str().unwrap_or_default().to_owned();
        record_action(
            s,
            &m,
            NewAction {
                spec_slug: &slug,
                action: "check_suite",
                phase: None,
                task_id: None,
                detail: Some(json!({ "ok": ok })),
                summary: format!("Checked the whole suite of \"{title}\""),
                reason: &reason,
            },
        )
        .await?;
        return Ok(if ok {
            ActionOutcome::ok(msg, None)
        } else {
            ActionOutcome::no(msg)
        });
    }

    // run_all
    if s.spec_schedulers.live(&m.project_name, &slug) {
        return Ok(ActionOutcome::no(
            "The tasks are already running in task chats; stop that run first.",
        ));
    }
    if let Some(blocked) = scheduler::run_all_blocker(&view) {
        return Ok(ActionOutcome::no(format!("Run all cannot start: {blocked}")));
    }
    let open_ids: HashSet<String> = view["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["optional"] != true && t["done"] != true)
        .filter_map(|t| t["id"].as_str().map(str::to_owned))
        .collect();
    let wave_sizes: Vec<usize> = view["waves"]["waves"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| {
            let count = w
                .as_array()
                .into_iter()
                .flatten()
                .filter(|id| id.as_str().is_some_and(|s| open_ids.contains(s)))
                .count();
            (count > 0).then_some(count)
        })
        .collect();
    let test_cmd = match (
        view["testCommand"]["task"].as_str(),
        view["testCommand"]["suite"].as_str(),
    ) {
        (Some(t), Some(su)) => Some((t, su)),
        _ => None,
    };
    let checks = view["checks"].as_str().unwrap_or("standard");
    let plan = run_plan(
        checks,
        test_cmd,
        open_ids.len(),
        &wave_sizes,
        mode,
        MAX_PARALLEL_TASKS,
    );
    if !confirm {
        let mut data = Map::new();
        data.insert("preview".into(), json!(true));
        data.insert("mode".into(), json!(mode));
        data.insert("tasks".into(), json!(open_ids.len()));
        data.insert("waves".into(), json!(wave_sizes.len()));
        return Ok(ActionOutcome::ok(
            format!("Preview only, nothing started. {plan} Call again with confirm: true to start."),
            Some(Value::Object(data)),
        ));
    }
    let started_msg = match scheduler::run_all_for_mode(
        s.clone(),
        m.project_name.clone(),
        slug.clone(),
        mode,
    )
    .await
    {
        Ok(msg) => msg,
        Err(Failure(status, msg)) if status.is_client_error() => {
            return Ok(ActionOutcome::no(format!("Not started: {msg}")));
        }
        Err(e) => return Err(e),
    };
    let mut detail = Map::new();
    detail.insert("mode".into(), json!(mode));
    detail.insert("tasks".into(), json!(open_ids.len()));
    detail.insert("waves".into(), json!(wave_sizes.len()));
    let mode_label = if mode == "chat" {
        "in the spec's chat"
    } else {
        "in task chats"
    };
    record_action(
        s,
        &m,
        NewAction {
            spec_slug: &slug,
            action: "run_all",
            phase: None,
            task_id: None,
            detail: Some(Value::Object(detail)),
            summary: format!(
                "Ran all {} open task(s) of \"{title}\" ({mode_label})",
                open_ids.len()
            ),
            reason: &reason,
        },
    )
    .await?;
    Ok(ActionOutcome::ok(format!("{started_msg} {plan}"), None))
}

async fn handle_setup(
    s: &Server,
    project: &str,
    session: &str,
    args: &Map<String, Value>,
) -> Result<ActionOutcome, Failure> {
    let Some(action) = args
        .get("action")
        .and_then(Value::as_str)
        .filter(|a| matches!(*a, "checks" | "attach" | "create"))
    else {
        return Ok(ActionOutcome::no(
            "`action` must be \"checks\", \"attach\" or \"create\".",
        ));
    };
    let reason = match reason_of(args) {
        Ok(r) => r,
        Err(outcome) => return Ok(outcome),
    };
    if action == "checks"
        && !matches!(
            args.get("checks").and_then(Value::as_str),
            Some("standard" | "thorough")
        )
    {
        return Ok(ActionOutcome::no(
            "`checks` must be \"standard\" or \"thorough\".",
        ));
    }
    let m = match gate(s, project, session, true).await {
        Ok(m) => m,
        Err(outcome) => return Ok(outcome),
    };

    if action == "create" {
        let Some(title) = str_arg(args, "title").filter(|t| js_len(t) <= 120) else {
            return Ok(ActionOutcome::no(
                "`title` is required (at most 120 characters).",
            ));
        };
        let kind = match args.get("kind") {
            None => None,
            Some(Value::String(k)) if matches!(k.as_str(), "feature" | "bugfix" | "quick") => {
                Some(k.as_str())
            }
            _ => {
                return Ok(ActionOutcome::no(
                    "`kind` must be \"feature\", \"bugfix\" or \"quick\".",
                ));
            }
        };
        let workflow = match args.get("workflow") {
            None => None,
            Some(Value::String(w))
                if matches!(w.as_str(), "requirements-first" | "design-first") =>
            {
                Some(w.as_str())
            }
            _ => {
                return Ok(ActionOutcome::no(
                    "`workflow` must be \"requirements-first\" or \"design-first\".",
                ));
            }
        };
        let checks = match args.get("checks") {
            None => None,
            Some(Value::String(c)) if matches!(c.as_str(), "standard" | "thorough") => {
                Some(c.as_str())
            }
            _ => {
                return Ok(ActionOutcome::no(
                    "`checks` must be \"standard\" or \"thorough\".",
                ));
            }
        };
        let session_id = if let Some(raw_sid) = args.get("session_id").cloned() {
            let s_db = s.clone();
            let m_db = m.clone();
            match api::db(s.clone(), move |db| {
                Ok(chat_of_in_db(db, &s_db, &m_db, Some(&raw_sid)))
            })
            .await?
            {
                Ok(id) => Some(id),
                Err(outcome) => return Ok(outcome),
            }
        } else {
            None
        };

        let mut body = Map::new();
        if let Some(k) = kind {
            body.insert("kind".into(), json!(k));
        }
        if let Some(w) = workflow {
            body.insert("workflow".into(), json!(w));
        }
        if let Some(c) = checks {
            body.insert("checks".into(), json!(c));
        }
        if let Some(ref sid) = session_id {
            body.insert("sessionId".into(), json!(sid));
        }
        let body_val = Value::Object(body);
        let s_db = s.clone();
        let proj_name = m.project_name.clone();
        let proj_path = m.project_path.clone();
        let title_clone = title.clone();
        let view = api::db(s.clone(), move |db| {
            super::create_in_project(db, &s_db, &proj_name, &proj_path, &body_val, &title_clone)
        })
        .await?;

        let slug = view["slug"].as_str().unwrap_or_default().to_owned();
        let view_title = view["title"].as_str().unwrap_or(&title).to_owned();
        let mut detail = Map::new();
        detail.insert("kind".into(), view["kind"].clone());
        detail.insert("checks".into(), view["checks"].clone());
        if let Some(ref sid) = session_id {
            detail.insert("chat".into(), json!(sid));
        }
        record_action(
            s,
            &m,
            NewAction {
                spec_slug: &slug,
                action: "create",
                phase: None,
                task_id: None,
                detail: Some(Value::Object(detail)),
                summary: format!("Created the spec \"{view_title}\""),
                reason: &reason,
            },
        )
        .await?;
        let suffix = if session_id.is_some() {
            " That chat drives it now."
        } else {
            " No chat drives it yet: attach one, or tell a chat to write it."
        };
        let mut data = Map::new();
        data.insert("slug".into(), json!(slug));
        return Ok(ActionOutcome::ok(
            format!("Created specs/{slug}.{suffix}"),
            Some(Value::Object(data)),
        ));
    }

    let view = match spec_of(s, &m, args.get("slug")).await? {
        Ok(v) => v,
        Err(outcome) => return Ok(outcome),
    };
    let slug = view["slug"].as_str().unwrap_or_default().to_owned();
    let view_title = view["title"].as_str().unwrap_or_default().to_owned();

    if action == "checks" {
        let checks = match args.get("checks").and_then(Value::as_str) {
            Some("thorough") => "thorough",
            _ => "standard",
        };
        let prev_checks = view["checks"].as_str().unwrap_or("standard").to_owned();
        if prev_checks == checks {
            return Ok(ActionOutcome::ok(
                format!("\"{view_title}\" is already {checks}; nothing changed."),
                None,
            ));
        }
        let after = super::set_checks(s.clone(), m.project_name.clone(), slug.clone(), checks).await?;
        let mut detail = Map::new();
        detail.insert("from".into(), json!(prev_checks));
        detail.insert("to".into(), json!(checks));
        let label = if checks == "thorough" {
            "Thorough TDD"
        } else {
            "Standard"
        };
        record_action(
            s,
            &m,
            NewAction {
                spec_slug: &slug,
                action: "set_checks",
                phase: None,
                task_id: None,
                detail: Some(Value::Object(detail)),
                summary: format!("Switched \"{view_title}\" to {label}"),
                reason: &reason,
            },
        )
        .await?;
        let baseline = if checks == "thorough" && after["current"] == "execution" {
            after["testCommand"]["suite"]
                .as_str()
                .map(|suite| {
                    format!(
                        " The tasks are already approved, so PPM is running the whole suite (`{suite}`) now for the baseline."
                    )
                })
                .unwrap_or_default()
        } else {
            String::new()
        };
        return Ok(ActionOutcome::ok(
            format!("\"{view_title}\" is now {checks}.{baseline}"),
            None,
        ));
    }

    // attach
    let raw_sid = args.get("session_id").cloned();
    let s_db = s.clone();
    let m_db = m.clone();
    let id = match api::db(s.clone(), move |db| {
        Ok(chat_of_in_db(db, &s_db, &m_db, raw_sid.as_ref()))
    })
    .await?
    {
        Ok(id) => id,
        Err(outcome) => return Ok(outcome),
    };
    super::attach_session(s.clone(), m.project_name.clone(), slug.clone(), id.clone()).await?;
    let previous = view["sessionId"].clone();
    let mut detail = Map::new();
    detail.insert("chat".into(), json!(id));
    detail.insert("previous".into(), previous.clone());
    record_action(
        s,
        &m,
        NewAction {
            spec_slug: &slug,
            action: "attach",
            phase: None,
            task_id: None,
            detail: Some(Value::Object(detail)),
            summary: format!("Put a chat on the spec \"{view_title}\""),
            reason: &reason,
        },
    )
    .await?;
    let replaced = previous
        .as_str()
        .filter(|p| !p.is_empty() && *p != id)
        .map(|_| " The chat that drove it before no longer does.")
        .unwrap_or("");
    Ok(ActionOutcome::ok(
        format!(
            "That chat drives \"{view_title}\" now; its next turn carries the spec's state.{replaced}"
        ),
        None,
    ))
}

/// Dispatches one call of a `manager_spec_*` tool on `/api/sessions-mcp`.
pub(crate) async fn call(
    s: Server,
    project: String,
    session: String,
    tool: &str,
    raw_args: Value,
) -> Result<Value, Failure> {
    let empty = Map::new();
    let args = raw_args.as_object().unwrap_or(&empty);
    let result = match tool {
        "manager_spec_status" => handle_status(&s, &project, &session, args).await,
        "manager_spec_review" => handle_review(&s, &project, &session, args).await,
        "manager_spec_task" => handle_task(&s, &project, &session, args).await,
        "manager_spec_run" => handle_run(&s, &project, &session, args).await,
        "manager_spec_setup" => handle_setup(&s, &project, &session, args).await,
        _ => return Ok(text_result(&format!("Unknown tool {tool}"), true)),
    };
    match result {
        Ok(outcome) => Ok(outcome.into_mcp_result()),
        Err(Failure(_, msg)) => Ok(text_result(&format!("{tool} failed: {msg}"), true)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use sha2::{Digest, Sha256};
    use tower::ServiceExt;

    #[test]
    fn reset_warning_matches_ts_for_every_state() {
        assert_eq!(
            reset_warning("running", "standard", Some("c1")),
            "Its chat (chat c1) may still be working on it: PPM now refuses that chat's task_red, task_green and task_done for this task until it is started again. Nothing in the files was undone."
        );
        assert_eq!(
            reset_warning("running", "standard", None),
            "Its chat may still be working on it: PPM now refuses that chat's task_red, task_green and task_done for this task until it is started again. Nothing in the files was undone."
        );
        assert_eq!(
            reset_warning("red", "thorough", Some("c2")),
            "Its tests had been locked after their failing run; they are unlocked now, so a chat can change those tests before the task is started again — Thorough's guard against editing tests to make them pass is lifted for this task. Its chat (chat c2) is refused on task_green until the task is started again. Nothing in the files was undone."
        );
        assert_eq!(
            reset_warning("red", "thorough", None),
            "Its tests had been locked after their failing run; they are unlocked now, so a chat can change those tests before the task is started again — Thorough's guard against editing tests to make them pass is lifted for this task. Nothing in the files was undone."
        );
        assert_eq!(
            reset_warning("done", "thorough", None),
            "The task counts as not done again: Run all and Start task will run it again. Its code stays as it is."
        );
        assert_eq!(
            reset_warning("done", "standard", None),
            "In Standard a ticked box in tasks.md still counts the task as done: untick it to run it again. Its code stays as it is."
        );
        assert_eq!(
            reset_warning("failed", "standard", None),
            "Its failure is cleared; it can be started again. Nothing in the files was undone."
        );
    }

    #[test]
    fn run_plan_matches_ts_for_chat_sessions_standard_and_thorough() {
        assert_eq!(
            run_plan("standard", None, 4, &[2, 2], "chat", 3),
            "It opens no new chat: the spec's own chat runs the 4 open task(s) in 2 wave(s), one subagent per task, tasks of a wave sharing no files side by side. This spec is Standard: PPM itself runs no tests (the chats may run their own)."
        );
        assert_eq!(
            run_plan(
                "thorough",
                Some(("bun test {files}", "bun test")),
                5,
                &[4, 1],
                "sessions",
                3
            ),
            "It opens 5 new chat(s), one per task, in 2 wave(s), at most 3 at once. PPM runs each task's own tests twice (red, then green: `bun test {files}`) and the whole suite (`bun test`) once tasks running side by side have finished, about once per wave (2 wave(s))."
        );
    }

    #[test]
    fn describe_spec_omits_optional_fields_and_preserves_js_key_order() {
        let view = json!({
            "slug": "alpha",
            "title": "Alpha",
            "kind": "feature",
            "checks": "standard",
            "current": "requirements",
            "needsDrawing": false,
            "drawing": "not-needed",
            "phases": {
                "requirements": {"status": "draft", "file": "specs/alpha/requirements.md", "submitted": true, "approveBlocked": null},
                "design": {"status": "missing", "file": "specs/alpha/design.md", "submitted": false, "approveBlocked": "Write design.md first."},
                "tasks": {"status": "missing", "file": "specs/alpha/tasks.md", "submitted": false, "approveBlocked": null}
            },
            "approvals": {},
            "tasks": [
                {"id": "1", "title": "First", "optional": false, "done": false, "status": "todo", "next": "blocked", "blockedReason": "Approve requirements first."}
            ],
            "run": null,
            "runLive": false,
            "suite": null,
            "sessionId": "chat-1"
        });
        let described = describe_spec(&view, false);
        let keys: Vec<&str> = described
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            vec![
                "slug",
                "title",
                "kind",
                "checks",
                "current",
                "waitingForReview",
                "file",
                "phases",
                "tasks",
                "run",
                "suiteNewFailures",
                "chat"
            ]
        );
        assert!(described.get("drawing").is_none());
        assert!(described.get("yours").is_none());
        assert!(described["phases"]["requirements"].get("approveBlocked").is_none());
        assert_eq!(
            described["phases"]["design"]["approveBlocked"],
            "Write design.md first."
        );
        assert_eq!(
            described["tasks"]["list"][0]["blocked"],
            "Approve requirements first."
        );

        let own = describe_spec(&view, true);
        assert_eq!(
            own["yours"],
            "You drive this spec yourself. You may still review its documents and drawing; the user can take an approval back."
        );
    }

    #[test]
    fn drawing_hash_matches_ts_safe_walk_and_skips_design_json() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        let design = proj.join("designs/hero");
        std::fs::create_dir_all(design.join(".design")).unwrap();
        std::fs::create_dir_all(design.join("sub")).unwrap();
        std::fs::write(design.join("design.json"), b"{\"title\":\"Hero\"}").unwrap();
        std::fs::write(design.join(".design/meta.json"), b"{}").unwrap();

        let s = crate::test_server(&home);
        let proj_str = proj.to_string_lossy().into_owned();
        // Missing design folder and design with only design.json + .design/* both return Ok(None).
        assert_eq!(read::drawing_hash(&s, &proj_str, "missing").unwrap(), None);
        assert_eq!(read::drawing_hash(&s, &proj_str, "hero").unwrap(), None);

        std::fs::write(design.join("index.html"), b"<h1>Hi</h1>").unwrap();
        std::fs::write(design.join("sub/style.css"), b"body{}").unwrap();
        let mut expected = Sha256::new();
        expected.update(b"index.html\0<h1>Hi</h1>\0");
        expected.update(b"sub/style.css\0body{}\0");
        assert_eq!(
            read::drawing_hash(&s, &proj_str, "hero").unwrap(),
            Some(format!("{:x}", expected.finalize()))
        );
    }

    #[test]
    fn drawing_hash_streams_over_50mib_asset_and_propagates_walk_errors() {
        use std::io::Write;
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        let s = crate::test_server(&home);
        let proj_str = proj.to_string_lossy().into_owned();

        // 1. >50 MiB asset (51 MiB): must stream into SHA-256 and hash successfully, never None/409.
        let large = proj.join("designs/large");
        std::fs::create_dir_all(&large).unwrap();
        let chunk = vec![0x5au8; 1024 * 1024];
        let mut expected = Sha256::new();
        expected.update(b"big.bin\0");
        {
            let mut f = std::fs::File::create(large.join("big.bin")).unwrap();
            for _ in 0..51 {
                f.write_all(&chunk).unwrap();
                expected.update(&chunk);
            }
        }
        expected.update(b"\0");
        let got = read::drawing_hash(&s, &proj_str, "large").expect("51 MiB asset must hash");
        assert_eq!(got, Some(format!("{:x}", expected.finalize())));

        // 2. Failed walk (nesting deeper than 32 levels): must return Err(403), NEVER Ok(None).
        let mut deep = proj.join("designs/deep");
        for i in 0..34 {
            deep = deep.join(format!("d{i}"));
        }
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("leaf.html"), b"<p>deep</p>").unwrap();
        let err = read::drawing_hash(&s, &proj_str, "deep")
            .expect_err("walk exceeding max depth must propagate Err, not Ok(None)");
        assert_eq!(err.0, axum::http::StatusCode::FORBIDDEN);
        assert!(
            err.1.contains("Design tree nests deeper than 32 levels"),
            "unexpected walk error: {}",
            err.1
        );

        // 3. Approve drawing on the failing-walk design propagates the 403 walk error rather than
        //    masquerading as 409 "The drawing has no files yet.".
        {
            let mut db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
            db.execute(
                "INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)",
                [&proj_str],
            )
            .unwrap();
            let spec_dir = proj.join("specs/draw-err");
            std::fs::create_dir_all(&spec_dir).unwrap();
            std::fs::write(spec_dir.join("requirements.md"), "# Spec\n\nUI: yes\n").unwrap();
            let state_dir = s
                .home
                .join("specs")
                .join(&format!("{:x}", Sha256::digest(proj_str.as_bytes()))[..16]);
            std::fs::create_dir_all(&state_dir).unwrap();
            std::fs::write(
                state_dir.join("draw-err.json"),
                json!({
                    "version": 1,
                    "slug": "draw-err",
                    "title": "Draw Err",
                    "kind": "feature",
                    "workflow": "requirements-first",
                    "checks": "standard",
                    "createdAt": "2026-12-03T00:00:00.000Z",
                    "updatedAt": "2026-12-03T00:00:00.000Z",
                    "designSlug": "deep",
                    "approvals": {},
                    "tasks": {}
                })
                .to_string(),
            )
            .unwrap();
            let approve_err = submit::apply_with_by(&mut db, &s, "demo", "draw-err", "drawing", true, None)
                .expect_err("approve drawing must propagate walk error");
            assert_eq!(approve_err.0, axum::http::StatusCode::FORBIDDEN);
            assert!(
                approve_err.1.contains("Design tree nests deeper than 32 levels"),
                "unexpected approve error: {}",
                approve_err.1
            );
            assert_ne!(approve_err.1, "The drawing has no files yet.");
        }
    }

    async fn post_sessions_mcp(s: &Server, token: &str, body: Value) -> Value {
        let app = axum::Router::new()
            .route("/api/sessions-mcp", axum::routing::post(super::super::mcp::sessions))
            .with_state(s.clone());
        let req = Request::builder()
            .method("POST")
            .uri("/api/sessions-mcp")
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn sessions_mcp_gating_and_grant_card_recheck_on_manager_change() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&proj).unwrap();
        let s = crate::test_server(&home);
        let proj_str = proj.to_string_lossy().into_owned();

        // Register project, ordinary chat, manager chat, and turn off all optional ppm_tools.
        {
            let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
            db.execute(
                "INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)",
                [&proj_str],
            )
            .unwrap();
            db.execute(
                "INSERT INTO settings(key,value) VALUES('ai','{\"ppm_tools\":{\"session_status\":false,\"create_session\":false,\"send_to_session\":false}}')
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,digest,telegram_detail,approves,assigned_by,assigned_at)
                 VALUES(?1,?1,'mgr-1','claude',1,'title',0,'user',1)",
                [&proj_str],
            )
            .unwrap();
        }

        s.sessions_tokens.insert_test("tok-ord", "demo", "ord-1");
        s.sessions_tokens.insert_test("tok-asst", "__assistant__", "asst-1");
        s.sessions_tokens.insert_test("tok-mgr", "demo", "mgr-1");

        // 1. Ordinary chat & Assistant do NOT see manager_spec_* and direct call gets NOT_THE_MANAGER.
        for tok in ["tok-ord", "tok-asst"] {
            let list = post_sessions_mcp(
                &s,
                tok,
                json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}),
            )
            .await;
            let names: Vec<&str> = list["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|t| t["name"].as_str())
                .collect();
            for tool in TOOLS {
                assert!(!names.contains(&tool), "{tok} should not list {tool}");
            }
            let denied = post_sessions_mcp(
                &s,
                tok,
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"manager_spec_status","arguments":{}}}),
            )
            .await;
            assert_eq!(denied["result"]["isError"], true);
            assert_eq!(denied["result"]["content"][0]["text"], NOT_THE_MANAGER);
        }

        // 2. Manager chat sees all 5 tools even when all optional ppm_tools are off.
        let list = post_sessions_mcp(
            &s,
            "tok-mgr",
            json!({"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}}),
        )
        .await;
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        for tool in TOOLS {
            assert!(names.contains(&tool), "manager should list {tool}");
        }

        // 3. Grant card race: while the spec_manager card is open, replace the manager chat;
        //    allowing the stale card must refuse with NOT_THE_MANAGER and leave approves=0.
        let _chat_handle = s.chats.insert_test_handle(&s, "demo", proj.clone(), "mgr-1", "thinking");
        let s_call = s.clone();
        let handle = tokio::spawn(async move {
            call(
                s_call,
                "demo".into(),
                "mgr-1".into(),
                "manager_spec_setup",
                json!({"action":"create","title":"Race","reason":"Test manager swap"}),
            )
            .await
            .unwrap()
        });
        let card_id = {
            let mut found = None;
            for _ in 0..200 {
                if let Some(id) = s.collab_approvals.pending_id_for("mgr-1") {
                    found = Some(id);
                    break;
                }
                if handle.is_finished() {
                    panic!("manager_spec_setup returned before asking: {:?}", handle.await);
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            found.expect("pending spec_manager card did not appear")
        };
        assert_eq!(
            s.collab_approvals.pending_input(&card_id),
            Some(json!({"kind":"spec_manager","projectName":"demo"}))
        );
        {
            let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
            db.execute(
                "UPDATE manager_chats SET session_id='mgr-2' WHERE project_key=?1",
                [&proj_str],
            )
            .unwrap();
        }
        assert!(s.collab_approvals.settle_test(&card_id, "allow_once"));
        let res = handle.await.unwrap();
        assert_eq!(res["isError"], true);
        assert_eq!(res["content"][0]["text"], NOT_THE_MANAGER);
        {
            let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
            let approves: bool = db
                .query_row(
                    "SELECT approves FROM manager_chats WHERE project_key=?1",
                    [&proj_str],
                    |r| r.get(0),
                )
                .unwrap();
            let count: i64 = db
                .query_row(
                    "SELECT count(*) FROM manager_approvals WHERE project_key=?1",
                    [&proj_str],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(!approves, "stale manager swap must not flip approves=1");
            assert_eq!(count, 0, "stale manager swap must not insert grant row");
        }
    }

    #[tokio::test]
    async fn switching_it_on_while_the_card_is_open_writes_one_grant_and_the_call_goes_through() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&proj).unwrap();
        let s = crate::test_server(&home);
        let proj_str = proj.to_string_lossy().into_owned();
        {
            let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [&proj_str]).unwrap();
            db.execute(
                "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,digest,telegram_detail,approves,assigned_by,assigned_at)
                 VALUES(?1,?1,'mgr-1','claude',1,'title',0,'user',1)",
                [&proj_str],
            )
            .unwrap();
        }
        let _chat_handle = s.chats.insert_test_handle(&s, "demo", proj.clone(), "mgr-1", "thinking");
        let s_call = s.clone();
        let handle = tokio::spawn(async move {
            call(
                s_call,
                "demo".into(),
                "mgr-1".into(),
                "manager_spec_setup",
                json!({"action":"create","title":"Both","reason":"Card and switch at once"}),
            )
            .await
            .unwrap()
        });
        let mut card = None;
        for _ in 0..200 {
            card = s.collab_approvals.pending_id_for("mgr-1");
            if card.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let card = card.expect("pending spec_manager card did not appear");

        let mut headers = axum::http::HeaderMap::new();
        headers.insert("host", "ppm.test".parse().unwrap());
        headers.insert("origin", "http://ppm.test".parse().unwrap());
        let switched = crate::assistant::managers::spec_grant::turn_on(
            axum::extract::State(s.clone()),
            axum::extract::Path("demo".to_owned()),
            headers,
            axum::http::Extensions::new(),
        )
        .await
        .map_err(|e| e.1)
        .unwrap();
        assert_eq!(switched.0["data"]["updated"], true);

        assert!(s.collab_approvals.settle_test(&card, "allow_once"));
        let res = handle.await.unwrap();
        assert_ne!(res["isError"], true, "{res}");
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        let reasons: Vec<String> = db
            .prepare("SELECT reason FROM manager_approvals WHERE action='grant'")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(reasons, [spec_grant::GRANTED_IN_SETTINGS]);
    }
}
