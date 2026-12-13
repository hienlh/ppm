//! `org_overview` on the Assistant's MCP endpoint (`assistant-org-tools.ts` +
//! `assistant-telegram-team-list.ts` + `assistant-telegram-team-facts.ts`, pin `b22b8718`).
use crate::{api, Server};
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub(crate) const TOOL: &str = "org_overview";
pub(crate) const ORG_OFF_MESSAGE: &str = "The agent org chart is turned off in PPM, so this did nothing. The user turns it on in the tour's new-features step.";

const MAX_OVERVIEW_CHARS: usize = 30_000;
const TITLE_MAX: usize = 80;

#[derive(Clone, Debug)]
struct TeamRow {
    session_id: String,
    role: String,
    chat_title: Option<String>,
    state: String,
    depth: usize,
    child_chats: u64,
    /// Of `child_chats`, those running, waiting on the user, scheduled or active this week; None when the chart did not say.
    child_chats_in_use: Option<u64>,
    schedules: u64,
    current_task: Option<(String, String)>,
    department_name: Option<String>,
    reports_to: String,
}

fn cut_utf16(text: &str, max: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= max {
        return text.to_owned();
    }
    String::from_utf16_lossy(&units[..max])
}

fn flat(text: &str, max: usize) -> String {
    let one = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let units: Vec<u16> = one.encode_utf16().collect();
    if units.len() > max {
        format!("{}…", String::from_utf16_lossy(&units[..max.saturating_sub(1)]))
    } else {
        one
    }
}

fn clip(text: &str, max: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= max {
        return text.to_owned();
    }
    let tail = format!("\n… [cut at {max} characters]");
    let keep = max.saturating_sub(tail.encode_utf16().count());
    format!("{}{tail}", String::from_utf16_lossy(&units[..keep]))
}

fn state_word(state: &str) -> &'static str {
    match state {
        "working" => "working",
        "needs" => "waiting for the user",
        _ => "idle",
    }
}

fn project_rows(project: &Value) -> Vec<TeamRow> {
    let all_members = project["members"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let members: Vec<&Value> = all_members.iter().filter(|m| m["archivedAt"].is_null()).collect();
    let by_id: HashMap<&str, &Value> = members
        .iter()
        .filter_map(|m| m["sessionId"].as_str().map(|id| (id, *m)))
        .collect();
    let manager = (!project["manager"].is_null()).then_some(&project["manager"]);
    let manager_id = manager.and_then(|m| m["sessionId"].as_str());
    let departments = project["departments"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let dept_name = |id: Option<&str>| -> Option<String> {
        let id = id?;
        departments
            .iter()
            .find(|d| d["id"].as_str() == Some(id))
            .and_then(|d| d["name"].as_str())
            .map(str::to_owned)
    };

    let mut rest: Vec<&Value> = members
        .iter()
        .copied()
        .filter(|m| m["sessionId"].as_str() != manager_id)
        .collect();

    let parent_of = |m: &Value| -> Option<String> {
        let to = &m["reportsTo"];
        if to["kind"] == "member" {
            if let Some(sid) = to["sessionId"].as_str() {
                if Some(sid) != m["sessionId"].as_str() && by_id.contains_key(sid) {
                    return Some(sid.to_owned());
                }
            }
        }
        manager_id.map(str::to_owned)
    };

    let sort_by_dept = |list: &mut Vec<&Value>| {
        list.sort_by(|a, b| {
            let da = dept_name(a["departmentId"].as_str());
            let db = dept_name(b["departmentId"].as_str());
            match (da, db) {
                (None, None) => std::cmp::Ordering::Equal,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (Some(_), None) => std::cmp::Ordering::Less,
                (Some(a), Some(b)) => a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(&b)),
            }
        });
    };

    let label_reports_to = |m: &Value| -> String {
        let to = &m["reportsTo"];
        match to["kind"].as_str() {
            Some("assistant") => "PPM Assistant".into(),
            Some("manager") => "Manager".into(),
            _ => to["sessionId"]
                .as_str()
                .and_then(|id| by_id.get(id))
                .and_then(|r| r["title"].as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("another agent")
                .to_owned(),
        }
    };

    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    #[allow(clippy::too_many_arguments)]
    fn emit_node<'a>(
        sid: &'a str,
        member: Option<&'a Value>,
        depth: usize,
        project: &'a Value,
        manager_id: Option<&'a str>,
        rest: &[&'a Value],
        parent_of: &dyn Fn(&Value) -> Option<String>,
        sort_by_dept: &dyn Fn(&mut Vec<&'a Value>),
        dept_name: &dyn Fn(Option<&str>) -> Option<String>,
        label_reports_to: &dyn Fn(&Value) -> String,
        seen: &mut HashSet<String>,
        out: &mut Vec<TeamRow>,
    ) {
        if !seen.insert(sid.to_owned()) {
            return;
        }
        let info = member.unwrap_or(&project["manager"]);
        let is_manager = Some(sid) == manager_id;
        let role = if is_manager && member.is_none() {
            "Manager".to_owned()
        } else {
            member
                .and_then(|m| m["title"].as_str())
                .unwrap_or("Manager")
                .to_owned()
        };
        let current_task = (!info["currentTask"].is_null()).then(|| {
            (
                info["currentTask"]["ref"].as_str().unwrap_or("").to_owned(),
                info["currentTask"]["title"].as_str().unwrap_or("").to_owned(),
            )
        });
        out.push(TeamRow {
            session_id: sid.to_owned(),
            role,
            chat_title: info["chatTitle"].as_str().map(str::to_owned),
            state: info["state"].as_str().unwrap_or("idle").to_owned(),
            depth,
            child_chats: project["childCounts"][sid].as_u64().unwrap_or(0),
            child_chats_in_use: project["activeChildCounts"][sid].as_u64(),
            schedules: info["schedules"].as_u64().unwrap_or(0),
            current_task,
            department_name: dept_name(member.and_then(|m| m["departmentId"].as_str())),
            reports_to: if is_manager {
                "PPM Assistant".to_owned()
            } else {
                member.map(label_reports_to).unwrap_or_else(|| "PPM Assistant".to_owned())
            },
        });
        let mut children: Vec<&Value> = rest.iter().copied().filter(|r| parent_of(r).as_deref() == Some(sid)).collect();
        sort_by_dept(&mut children);
        for child in children {
            if let Some(cid) = child["sessionId"].as_str() {
                emit_node(
                    cid,
                    Some(child),
                    depth + 1,
                    project,
                    manager_id,
                    rest,
                    parent_of,
                    sort_by_dept,
                    dept_name,
                    label_reports_to,
                    seen,
                    out,
                );
            }
        }
    }

    if let Some(mid) = manager_id {
        let m = by_id.get(mid).copied();
        emit_node(
            mid,
            m,
            0,
            project,
            manager_id,
            &rest,
            &parent_of,
            &sort_by_dept,
            &dept_name,
            &label_reports_to,
            &mut seen,
            &mut out,
        );
    }
    let top = usize::from(manager_id.is_some());
    let mut roots: Vec<&Value> = rest.iter().copied().filter(|r| parent_of(r).is_none()).collect();
    sort_by_dept(&mut roots);
    for m in roots {
        if let Some(sid) = m["sessionId"].as_str() {
            emit_node(
                sid,
                Some(m),
                top,
                project,
                manager_id,
                &rest,
                &parent_of,
                &sort_by_dept,
                &dept_name,
                &label_reports_to,
                &mut seen,
                &mut out,
            );
        }
    }
    sort_by_dept(&mut rest);
    for m in rest {
        if let Some(sid) = m["sessionId"].as_str() {
            emit_node(
                sid,
                Some(m),
                top,
                project,
                manager_id,
                &[],
                &parent_of,
                &sort_by_dept,
                &dept_name,
                &label_reports_to,
                &mut seen,
                &mut out,
            );
        }
    }
    out
}

fn row_lines(row: &TeamRow, n: usize, full: bool, rules: u64) -> Vec<String> {
    let indent = if row.depth > 0 {
        format!("{}└ ", "  ".repeat(row.depth - 1))
    } else {
        String::new()
    };
    let head = [
        format!("{indent}{n}. {}", flat(&row.role, TITLE_MAX)),
        state_word(&row.state).to_owned(),
        format!("session {}", row.session_id),
    ];
    let mut lines = vec![head.join(" · ")];
    let pad = " ".repeat(indent.chars().count() + n.to_string().len() + 2);
    let mut facts = vec![format!("reports to {}", flat(&row.reports_to, TITLE_MAX))];
    if let Some(ref dept) = row.department_name {
        facts.push(format!("department {}", flat(dept, TITLE_MAX)));
    }
    facts.push(format!("{rules} rule line{}", if rules == 1 { "" } else { "s" }));
    if row.child_chats > 0 {
        // Chats it started are one-off work, never agents: say so, and how many are still in use.
        let started = format!("{} chat{} it started", row.child_chats, if row.child_chats == 1 { "" } else { "s" });
        facts.push(match row.child_chats_in_use {
            Some(in_use) => format!("{started}, {in_use} in use (chats, not agents)"),
            None => started,
        });
    }
    lines.push(format!("{pad}{}", facts.join(" · ")));
    if full {
        let mut detail = Vec::new();
        if let Some(ref title) = row.chat_title {
            if !title.is_empty() {
                detail.push(format!("chat \"{}\"", flat(title, TITLE_MAX)));
            }
        }
        if let Some((ref task_ref, ref task_title)) = row.current_task {
            detail.push(format!("working on {} {}", flat(task_ref, 40), flat(task_title, 120)));
        } else {
            detail.push("no task right now".into());
        }
        detail.push(format!("{} schedule{}", row.schedules, if row.schedules == 1 { "" } else { "s" }));
        lines.push(format!("{pad}{}", detail.join(" · ")));
    }
    lines
}

fn team_detail(db: &Connection, project_path: &str) -> &'static str {
    let row: Option<String> = db
        .query_row("SELECT telegram_detail FROM manager_chats WHERE project_key=?1", [project_path], |r| r.get(0))
        .optional()
        .ok()
        .flatten()
        .or_else(|| {
            db.query_row("SELECT telegram_detail FROM manager_project_settings WHERE project_key=?1", [project_path], |r| r.get(0))
                .optional()
                .ok()
                .flatten()
        });
    match row.as_deref() {
        Some("title") | None => "title",
        Some(_) => "full",
    }
}

pub(crate) fn render_overview(
    view: &Value,
    requested_project: Option<&str>,
    detail_of: impl Fn(&str) -> &'static str,
    rule_lines_of: impl Fn(&str) -> u64,
    on_telegram: bool,
) -> Result<String, String> {
    if view["enabled"] != true {
        return Err("The agent org chart is turned off.".into());
    }
    let projects = view["projects"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let shown: Vec<&Value> = projects
        .iter()
        .filter(|p| {
            !p["manager"].is_null()
                || p["members"]
                    .as_array()
                    .is_some_and(|ms| ms.iter().any(|m| m["archivedAt"].is_null()))
        })
        .collect();
    if let Some(req) = requested_project {
        if projects.is_empty() {
            return Err(format!("No project named \"{}\" has a team.", cut_utf16(req, 100)));
        }
    }
    if shown.is_empty() {
        return Ok("The agent org chart has no agents yet: no project has a manager chat or an agent.".into());
    }
    let root_suffix = view["assistant"]["sessionId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| format!(" (session {s})"))
        .unwrap_or_default();
    let mut out = vec![format!("Agent org chart. Root: PPM Assistant{root_suffix}.")];
    for p in shown {
        let path = p["path"].as_str().unwrap_or("");
        let name = p["name"].as_str().unwrap_or("");
        let full = !on_telegram || detail_of(path) == "full";
        out.push(String::new());
        out.push(format!(
            "Project {}{}",
            flat(name, TITLE_MAX),
            if full { "" } else { " (Telegram detail is \"title\": names and states only)" }
        ));
        let depts: Vec<String> = p["departments"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| d["name"].as_str())
            .map(|n| flat(n, TITLE_MAX))
            .collect();
        if !depts.is_empty() {
            out.push(format!("Departments: {}", depts.join(", ")));
        }
        let rows = project_rows(p);
        for (i, row) in rows.iter().enumerate() {
            out.extend(row_lines(row, i + 1, full, rule_lines_of(&row.session_id)));
        }
        let archived = p["members"]
            .as_array()
            .map(|ms| ms.iter().filter(|m| !m["archivedAt"].is_null()).count())
            .unwrap_or(0);
        if archived > 0 {
            out.push(format!("({archived} archived agent{} not listed)", if archived == 1 { "" } else { "s" }));
        }
    }
    Ok(clip(&out.join("\n"), MAX_OVERVIEW_CHARS))
}

/// Whether the answer of `session`'s turn reaches a Telegram chat: the session is bound to one that is
/// connected (the bridge mirrors every answer of a bound session), or the turn came from Telegram.
/// When that cannot be read, the details stay hidden (`liveAnswersOnTelegram`).
fn answers_on_telegram(db: &Connection, s: &Server, session: Option<&str>) -> bool {
    use crate::assistant::{full_mode::TurnOrigin, sessions::PROJECT, telegram::{access, binding}};
    let Some(session) = session else { return true };
    let bound = match binding::chats_bound_to(db, session) {
        Ok(chats) => chats,
        Err(e) => {
            log_warn!("assistant-org", "org_overview: could not tell whether {session} answers on Telegram, so title projects stay hidden: {e}");
            return true;
        }
    };
    for chat in bound {
        match access::can_send_to(db, &chat) {
            Ok(true) => return true,
            Ok(false) => {}
            Err(_) => return true,
        }
    }
    let canonical = s.chats.assistant_canonical(session);
    s.chats.turn_origin(PROJECT, session).or_else(|| s.chats.turn_origin(PROJECT, &canonical)) == Some(TurnOrigin::Telegram)
}

pub(crate) async fn call(s: &Server, session: Option<&str>, args: &Value) -> Result<String, String> {
    let session = session.filter(|v| !v.is_empty()).map(str::to_owned);
    let args = args.clone();
    let s2 = s.clone();
    api::db(s.clone(), move |db| {
        if !crate::org::enabled(db)? {
            return Ok(Err(ORG_OFF_MESSAGE.to_owned()));
        }
        let project = match args.get("project") {
            None => None,
            Some(v) => match v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                Some(p) => Some(p.to_owned()),
                None => return Ok(Err("`project` must be a registered project's name.".into())),
            },
        };
        let view = crate::org::view_in_db(db, &s2, project.as_deref())?;
        Ok(render_overview(
            &view,
            project.as_deref(),
            |path| team_detail(db, path),
            |sid| crate::org::rules::merged::count_rule_lines_in_db(db, sid),
            answers_on_telegram(db, &s2, session.as_deref()),
        ))
    })
    .await
    .map_err(|e| format!("The tool failed: {}.", e.1))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn renders_full_and_title_detail_with_tree_order_and_archived_count() {
        let view = json!({
            "enabled": true,
            "assistant": {"sessionId": "asst-main"},
            "projects": [
                {
                    "name": "alpha",
                    "path": "/p/alpha",
                    "departments": [{"id": "d1", "name": "Ops"}],
                    "manager": {
                        "sessionId": "mgr-1",
                        "providerId": "claude",
                        "chatTitle": "QL alpha",
                        "state": "idle",
                        "schedules": 1,
                        "currentTask": {"ref": "alpha/4", "title": "Ship fix"}
                    },
                    "members": [
                        {
                            "sessionId": "ag-1",
                            "providerId": "claude",
                            "title": "Deployer",
                            "departmentId": "d1",
                            "chatTitle": "Deploy chat",
                            "state": "working",
                            "schedules": 0,
                            "currentTask": null,
                            "archivedAt": null,
                            "reportsTo": {"kind": "manager", "sessionId": "mgr-1"}
                        },
                        {
                            "sessionId": "ag-2",
                            "providerId": "claude",
                            "title": "Old role",
                            "departmentId": null,
                            "chatTitle": null,
                            "state": "idle",
                            "schedules": 0,
                            "currentTask": null,
                            "archivedAt": 123,
                            "reportsTo": {"kind": "manager", "sessionId": "mgr-1"}
                        }
                    ],
                    "childCounts": {"mgr-1": 2}
                }
            ]
        });
        let full = render_overview(&view, None, |_| "full", |id| if id == "mgr-1" { 3 } else { 1 }, false).unwrap();
        assert!(full.contains("Agent org chart. Root: PPM Assistant (session asst-main)."));
        assert!(full.contains("Project alpha\nDepartments: Ops"));
        assert!(full.contains("1. Manager · idle · session mgr-1"));
        assert!(full.contains("3 rule lines · 2 chats it started"));
        assert!(full.contains("chat \"QL alpha\" · working on alpha/4 Ship fix · 1 schedule"));
        assert!(full.contains("└ 2. Deployer · working · session ag-1"));
        assert!(full.contains("department Ops · 1 rule line"));
        assert!(full.contains("(1 archived agent not listed)"));

        let title_only = render_overview(&view, None, |_| "title", |_| 0, true).unwrap();
        // A "title" project shows everything when the answer stays in PPM.
        let in_ppm = render_overview(&view, None, |_| "title", |_| 0, false).unwrap();
        assert!(in_ppm.contains("QL alpha") && in_ppm.contains("Ship fix"));
        assert!(!in_ppm.contains("names and states only"));
        assert!(title_only.contains("(Telegram detail is \"title\": names and states only)"));
        assert!(!title_only.contains("QL alpha"));
        assert!(!title_only.contains("Ship fix"));
    }
}
