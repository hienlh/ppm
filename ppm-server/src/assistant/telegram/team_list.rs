//! The `/team` list as plain data: the members of the org chart in chart order with their depth
//! (`assistant-telegram-team-list.ts`). Pure — it reads an `OrgView` JSON value (what `GET /api/org`
//! answers) and nothing else, which is how `/team` lists exactly the members the chart shows.
//!
//! Chart order, per project: the manager first, then the agents under it by department (agents with
//! no department last, then in creation order), each followed by the agents that report to it. An
//! agent that reports to the Assistant or to a superior that is not in the list hangs under the
//! manager. Archived agents are not part of the team and are left out. Child chats are not rows:
//! each org chat only carries how many it started.
use icu_collator::Collator;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// Rows on one page of the list.
pub const TEAM_PAGE_SIZE: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrgChatState {
    Working,
    Needs,
    Idle,
}

impl OrgChatState {
    fn from_str(s: Option<&str>) -> Self {
        match s {
            Some("working") => Self::Working,
            Some("needs") => Self::Needs,
            _ => Self::Idle,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeamTask {
    pub r#ref: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeamRow {
    pub session_id: String,
    pub provider_id: String,
    pub project_name: String,
    /// The project's manager chat; its `role` is `"Manager"` unless it also holds an agent row.
    pub is_manager: bool,
    /// The agent's title, or `"Manager"`.
    pub role: String,
    /// PPM's title for the chat; `None` when it has none yet.
    pub chat_title: Option<String>,
    pub state: OrgChatState,
    /// 0 for a root of the project, one more per level of "reports to".
    pub depth: usize,
    /// Child chats the node started, for the `"+N chats"` it carries.
    pub child_chats: u64,
    pub schedules: u64,
    pub current_task: Option<TeamTask>,
    pub department_name: Option<String>,
    /// Who it reports to, worded (`"Manager"`, `"PPM Assistant"`, an agent's title).
    pub reports_to: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page<T> {
    pub rows: Vec<T>,
    pub page: usize,
    pub pages: usize,
}

/// The projects that have anyone in them, in chart order.
pub fn team_project_names(view: &Value) -> Vec<String> {
    let Some(projects) = view["projects"].as_array() else {
        return Vec::new();
    };
    projects
        .iter()
        .filter(|p| {
            !p["manager"].is_null()
                || p["members"]
                    .as_array()
                    .is_some_and(|ms| ms.iter().any(|m| m["archivedAt"].is_null()))
        })
        .filter_map(|p| p["name"].as_str().map(str::to_owned))
        .collect()
}

/// Every row of the chart for the filter's project (`None`: all projects), in chart order.
pub fn team_rows(view: &Value, project_name: Option<&str>) -> Vec<TeamRow> {
    let Some(projects) = view["projects"].as_array() else {
        return Vec::new();
    };
    let collator = Collator::try_new(Default::default(), Default::default()).ok();
    projects
        .iter()
        .filter(|p| match project_name {
            None => true,
            Some(wanted) => p["name"].as_str() == Some(wanted),
        })
        .flat_map(|p| project_rows(p, collator.as_ref()))
        .collect()
}

fn current_task_of(info: &Value) -> Option<TeamTask> {
    let t = info.get("currentTask").filter(|v| v.is_object())?;
    let r = t["ref"].as_str()?;
    let title = t["title"].as_str()?;
    Some(TeamTask { r#ref: r.to_owned(), title: title.to_owned() })
}

struct ProjectWalker<'a> {
    project: &'a Value,
    project_name: &'a str,
    manager: Option<&'a Value>,
    manager_id: Option<&'a str>,
    rest: Vec<&'a Value>,
    by_id: HashMap<&'a str, &'a Value>,
    departments: HashMap<&'a str, &'a str>,
    collator: Option<&'a icu_collator::CollatorBorrowed<'a>>,
}

impl<'a> ProjectWalker<'a> {
    fn department_name(&self, m: &Value) -> Option<&'a str> {
        m["departmentId"].as_str().and_then(|id| self.departments.get(id).copied())
    }

    /// Who hangs under whom: a member under the member it reports to, anyone else under the manager.
    fn parent_of(&self, m: &'a Value) -> Option<&'a str> {
        let to = &m["reportsTo"];
        if to["kind"].as_str() == Some("member") {
            if let Some(to_id) = to["sessionId"].as_str().filter(|s| !s.is_empty()) {
                if Some(to_id) != m["sessionId"].as_str() && self.by_id.contains_key(to_id) {
                    return Some(to_id);
                }
            }
        }
        self.manager_id
    }

    fn sorted(&self, mut list: Vec<&'a Value>) -> Vec<&'a Value> {
        list.sort_by(|a, b| match (self.department_name(a), self.department_name(b)) {
            (None, None) => std::cmp::Ordering::Equal,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some(_), None) => std::cmp::Ordering::Less,
            (Some(da), Some(db)) => {
                if da == db {
                    std::cmp::Ordering::Equal
                } else if let Some(c) = self.collator {
                    c.compare(da, db)
                } else {
                    da.cmp(db)
                }
            }
        });
        list
    }

    fn emit(
        &self,
        session_id: &str,
        member: Option<&'a Value>,
        depth: usize,
        seen: &mut HashSet<String>,
        out: &mut Vec<TeamRow>,
    ) {
        if !seen.insert(session_id.to_owned()) {
            return;
        }
        let Some(info) = member.or(self.manager) else {
            return;
        };
        let is_manager = self.manager_id == Some(session_id);
        let role = if is_manager && member.is_none() {
            "Manager".to_owned()
        } else {
            member
                .and_then(|m| m["title"].as_str())
                .unwrap_or("Manager")
                .to_owned()
        };
        let reports_to = if is_manager {
            "PPM Assistant".to_owned()
        } else {
            let to = &member.unwrap()["reportsTo"];
            match to["kind"].as_str() {
                Some("assistant") => "PPM Assistant".to_owned(),
                Some("manager") => "Manager".to_owned(),
                _ => to["sessionId"]
                    .as_str()
                    .and_then(|id| self.by_id.get(id))
                    .and_then(|m| m["title"].as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("another agent")
                    .to_owned(),
            }
        };
        let provider_id = member
            .and_then(|m| m["providerId"].as_str())
            .or_else(|| info["providerId"].as_str())
            .unwrap_or_default()
            .to_owned();
        let chat_title = info["chatTitle"].as_str().map(str::to_owned);
        out.push(TeamRow {
            session_id: session_id.to_owned(),
            provider_id,
            project_name: self.project_name.to_owned(),
            is_manager,
            role,
            chat_title,
            state: OrgChatState::from_str(info["state"].as_str()),
            depth,
            child_chats: self.project["childCounts"][session_id].as_u64().unwrap_or(0),
            schedules: info["schedules"].as_u64().unwrap_or(0),
            current_task: current_task_of(info),
            department_name: member.and_then(|m| self.department_name(m)).map(str::to_owned),
            reports_to,
        });
        let children: Vec<&'a Value> = self
            .rest
            .iter()
            .copied()
            .filter(|r| self.parent_of(r) == Some(session_id))
            .collect();
        for child in self.sorted(children) {
            if let Some(cid) = child["sessionId"].as_str() {
                self.emit(cid, Some(child), depth + 1, seen, out);
            }
        }
    }
}

fn project_rows<'a>(
    project: &'a Value,
    collator: Option<&'a icu_collator::CollatorBorrowed<'a>>,
) -> Vec<TeamRow> {
    let project_name = project["name"].as_str().unwrap_or_default();
    let members: Vec<&Value> = project["members"]
        .as_array()
        .map(|ms| ms.iter().filter(|m| m["archivedAt"].is_null()).collect())
        .unwrap_or_default();
    let by_id: HashMap<&str, &Value> = members
        .iter()
        .filter_map(|m| m["sessionId"].as_str().map(|id| (id, *m)))
        .collect();
    let manager = project.get("manager").filter(|v| v.is_object());
    let manager_id: Option<&str> = manager.and_then(|m| m["sessionId"].as_str());
    let departments: HashMap<&str, &str> = project["departments"]
        .as_array()
        .map(|ds| {
            ds.iter()
                .filter_map(|d| Some((d["id"].as_str()?, d["name"].as_str()?)))
                .collect()
        })
        .unwrap_or_default();

    let mut nodes: Vec<(&str, Option<&Value>)> = Vec::new();
    if let Some(mid) = manager_id {
        nodes.push((mid, by_id.get(mid).copied()));
    }
    let rest: Vec<&Value> = members
        .iter()
        .copied()
        .filter(|m| m["sessionId"].as_str() != manager_id)
        .collect();

    let walker = ProjectWalker {
        project,
        project_name,
        manager,
        manager_id,
        rest,
        by_id,
        departments,
        collator,
    };

    let mut out: Vec<TeamRow> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for (sid, m) in nodes {
        walker.emit(sid, m, 0, &mut seen, &mut out);
    }
    // With no manager the agents hang from the top; a cycle among them is cut where it closes.
    let top = usize::from(manager_id.is_some());
    let orphans: Vec<&Value> =
        walker.rest.iter().copied().filter(|r| walker.parent_of(r).is_none()).collect();
    for m in walker.sorted(orphans) {
        if let Some(sid) = m["sessionId"].as_str() {
            walker.emit(sid, Some(m), top, &mut seen, &mut out);
        }
    }
    for m in walker.sorted(walker.rest.clone()) {
        if let Some(sid) = m["sessionId"].as_str() {
            walker.emit(sid, Some(m), top, &mut seen, &mut out);
        }
    }
    out
}

/// One page of rows, the page number clamped to what exists.
pub fn page_of<T: Clone>(rows: &[T], page: usize) -> Page<T> {
    let pages = rows.len().div_ceil(TEAM_PAGE_SIZE).max(1);
    let at = page.min(pages - 1);
    let start = at * TEAM_PAGE_SIZE;
    let end = (start + TEAM_PAGE_SIZE).min(rows.len());
    Page { rows: rows[start..end].to_vec(), page: at, pages }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chart_order_sorts_by_department_with_none_last_handles_cycles_and_skips_archived() {
        let view = json!({
            "enabled": true,
            "projects": [
                {
                    "name": "empty",
                    "path": "/p/empty",
                    "departments": [],
                    "manager": null,
                    "members": [{"sessionId": "arch", "providerId": "claude", "title": "Old", "archivedAt": 100, "state": "idle", "schedules": 0, "reportsTo": {"kind": "assistant", "sessionId": null}}],
                    "childCounts": {}
                },
                {
                    "name": "alpha",
                    "path": "/p/alpha",
                    "departments": [
                        {"id": "d-ops", "name": "Ops"},
                        {"id": "d-api", "name": "API"}
                    ],
                    "manager": {"sessionId": "m1", "providerId": "claude", "chatTitle": "Lead chat", "state": "working", "schedules": 1, "currentTask": null},
                    "members": [
                        {"sessionId": "a-none", "providerId": "claude", "title": "Floater", "chatTitle": null, "state": "idle", "schedules": 0, "departmentId": null, "archivedAt": null, "reportsTo": {"kind": "manager", "sessionId": "m1"}},
                        {"sessionId": "a-ops", "providerId": "codex", "title": "Ops Lead", "chatTitle": "Deploy", "state": "needs", "schedules": 2, "departmentId": "d-ops", "archivedAt": null, "reportsTo": {"kind": "manager", "sessionId": "m1"}},
                        {"sessionId": "a-api", "providerId": "claude", "title": "API Dev", "chatTitle": null, "state": "idle", "schedules": 0, "departmentId": "d-api", "archivedAt": null, "reportsTo": {"kind": "assistant", "sessionId": null}},
                        {"sessionId": "a-sub", "providerId": "claude", "title": "API Junior", "chatTitle": null, "state": "working", "schedules": 0, "departmentId": "d-api", "archivedAt": null, "reportsTo": {"kind": "member", "sessionId": "a-api"}},
                        {"sessionId": "a-arch", "providerId": "claude", "title": "Gone", "chatTitle": null, "state": "idle", "schedules": 0, "departmentId": null, "archivedAt": 55, "reportsTo": {"kind": "manager", "sessionId": "m1"}}
                    ],
                    "childCounts": {"m1": 2, "a-ops": 1}
                },
                {
                    "name": "cycle",
                    "path": "/p/cycle",
                    "departments": [],
                    "manager": null,
                    "members": [
                        {"sessionId": "c1", "providerId": "claude", "title": "One", "chatTitle": null, "state": "idle", "schedules": 0, "departmentId": null, "archivedAt": null, "reportsTo": {"kind": "member", "sessionId": "c2"}},
                        {"sessionId": "c2", "providerId": "claude", "title": "Two", "chatTitle": null, "state": "idle", "schedules": 0, "departmentId": null, "archivedAt": null, "reportsTo": {"kind": "member", "sessionId": "c1"}}
                    ],
                    "childCounts": {}
                }
            ]
        });

        assert_eq!(team_project_names(&view), ["alpha", "cycle"]);
        let alpha = team_rows(&view, Some("alpha"));
        let summary: Vec<(&str, &str, usize, &str)> = alpha
            .iter()
            .map(|r| (r.session_id.as_str(), r.role.as_str(), r.depth, r.reports_to.as_str()))
            .collect();
        assert_eq!(
            summary,
            [
                ("m1", "Manager", 0, "PPM Assistant"),
                ("a-api", "API Dev", 1, "PPM Assistant"),
                ("a-sub", "API Junior", 2, "API Dev"),
                ("a-ops", "Ops Lead", 1, "Manager"),
                ("a-none", "Floater", 1, "Manager"),
            ]
        );
        assert_eq!(alpha[0].child_chats, 2);
        assert_eq!(alpha[3].state, OrgChatState::Needs);

        let cyc = team_rows(&view, Some("cycle"));
        assert_eq!(cyc.len(), 2);
        assert_eq!((cyc[0].session_id.as_str(), cyc[0].depth), ("c1", 0));
        assert_eq!((cyc[1].session_id.as_str(), cyc[1].depth), ("c2", 1));

        let p = page_of(&(1..=12).collect::<Vec<_>>(), 99);
        assert_eq!((p.page, p.pages, p.rows.len()), (1, 2, 2));
    }
}
