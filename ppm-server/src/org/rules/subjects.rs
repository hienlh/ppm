use super::*;

pub(super) struct Agent {
    pub id: String,
    pub key: String,
    pub manager: bool,
    department: Option<String>,
    superior: Option<String>,
    superior_is_assistant: bool,
}

pub(super) fn agents(db: &Connection) -> Result<Vec<Agent>, Failure> {
    let mut list: Vec<Agent> = Vec::new();
    let mut q = db.prepare("SELECT session_id,project_key FROM manager_chats ORDER BY rowid")?;
    for row in q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (id, key) = row?;
        list.push(Agent {
            id: members::canonical(db, &id)?,
            key,
            manager: true,
            department: None,
            superior: None,
            superior_is_assistant: false,
        });
    }
    let mut q=db.prepare("SELECT session_id,project_key,department_id,superior_session_id FROM org_members WHERE archived_at IS NULL ORDER BY created_at,session_id")?;
    for row in q.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<String>>(3)?,
        ))
    })? {
        let (id, key, department, superior) = row?;
        let id = members::canonical(db, &id)?;
        let superior = superior.map(|s| members::canonical(db, &s)).transpose()?;
        let superior_is_assistant = match superior.as_deref() {
            Some(up) => crate::collab::is_assistant_session(db, up)?,
            None => false,
        };
        if let Some(agent) = list.iter_mut().find(|a| a.id == id) {
            agent.department = department;
            agent.superior = superior;
            agent.superior_is_assistant = superior_is_assistant;
        } else {
            list.push(Agent {
                id,
                key,
                department,
                superior,
                superior_is_assistant,
                manager: false,
            });
        }
    }
    Ok(list)
}

/// Superiors of `agent`, farthest first (`org-rules-layers.ts:superiorsNearestFirst(...).reverse()`).
pub(super) fn superiors_farthest_first(
    agent: &Agent,
    all: &[Agent],
    assistant: Option<&str>,
) -> Vec<String> {
    let mut chain = Vec::new();
    let mut current = agent;
    for _ in 0..32 {
        let (parent, direct_assistant) = if current.manager {
            (None, current.superior_is_assistant.then(|| current.superior.as_deref()).flatten())
        } else if let Some(member_parent) = all
            .iter()
            .find(|a| Some(&a.id) == current.superior.as_ref() && a.key == current.key)
        {
            (Some(member_parent), None)
        } else if current.superior_is_assistant {
            (None, current.superior.as_deref())
        } else {
            (all.iter().find(|a| a.manager && a.key == current.key), None)
        };
        let id = parent.map(|a| a.id.as_str()).or(direct_assistant).or(assistant);
        let Some(id) = id else { break };
        if id == agent.id || chain.contains(&id.to_owned()) {
            break;
        }
        chain.push(id.to_owned());
        let Some(next) = parent else { break };
        current = next;
    }
    chain.reverse();
    chain
}

pub(super) fn scopes(
    agent: &Agent,
    all: &[Agent],
    assistant: Option<&str>,
    child: bool,
) -> Vec<(&'static str, String)> {
    let mut result = vec![("global", "*".into())];
    // The project layer is the manager's own rules (the old manager columns, `.ppm/manager.md`): it
    // reaches the manager chat alone, never an agent or a child chat (`org-rules-layers.ts:layerScopes`).
    if agent.manager && !child {
        result.push(("project", agent.key.clone()));
    }
    if !child {
        if let Some(dep) = &agent.department {
            result.push(("dept", dep.clone()));
        }
    }
    let chain = superiors_farthest_first(agent, all, assistant);
    result.extend(chain.into_iter().map(|id| ("reports", id)));
    result.push((if child { "reports" } else { "self" }, agent.id.clone()));
    result
}

/// How a chat relates to the org rules (`org-rules-layers.ts:subjectOf`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SubjectKind {
    Manager,
    Agent,
    Child,
}

#[derive(Clone, Debug)]
pub(super) struct Subject {
    pub kind: SubjectKind,
    pub project_key: String,
}

/// Resolves whether `session_id` is a manager, active agent, or child chat of an org chat.
pub(super) fn subject_of(db: &Connection, session_id: &str) -> Result<Option<Subject>, Failure> {
    let id = members::canonical(db, session_id)?;
    if crate::collab::is_assistant_session(db, &id)? {
        return Ok(None);
    }
    let all = agents(db)?;
    if let Some(a) = all.iter().find(|a| a.id == id) {
        return Ok(Some(Subject {
            kind: if a.manager {
                SubjectKind::Manager
            } else {
                SubjectKind::Agent
            },
            project_key: a.key.clone(),
        }));
    }
    let spawned_by = |sid: &str| -> Result<Option<String>, Failure> {
        let parent: Option<String> = db
            .query_row(
                "SELECT p.parent FROM chat_spawns p
                   LEFT JOIN codex_sessions c ON c.id = p.child
                  WHERE p.child = ?1 OR c.thread_id = ?1
                  LIMIT 1",
                [sid],
                |r| r.get(0),
            )
            .optional()?;
        match parent {
            Some(p) => Ok(Some(members::canonical(db, &p)?)),
            None => Ok(None),
        }
    };
    let mut ancestor = spawned_by(&id)?;
    for _ in 0..8 {
        let Some(cur) = ancestor else { break };
        if let Some(creator) = all.iter().find(|a| a.id == cur) {
            return Ok(Some(Subject {
                kind: SubjectKind::Child,
                project_key: creator.key.clone(),
            }));
        }
        ancestor = spawned_by(&cur)?;
    }
    Ok(None)
}

/// Whether `session_id` (canonical) is a project's manager chat or an active agent (`isOrgChat`).
pub(in crate::org) fn is_org_chat(db: &Connection, session_id: &str) -> Result<bool, Failure> {
    let id = members::canonical(db, session_id)?;
    let all = agents(db)?;
    Ok(all.iter().any(|a| a.id == id))
}

/// Whether `caller` stands above `target` in the chart (any superior, up to the PPM Assistant).
pub(in crate::org) fn oversees(db: &Connection, caller: &str, target: &str) -> Result<bool, Failure> {
    let caller = members::canonical(db, caller)?;
    let target = members::canonical(db, target)?;
    if crate::collab::is_assistant_session(db, &target)? {
        return Ok(false);
    }
    let all = agents(db)?;
    let assistant = crate::assistant::sessions::main_id(db)?;
    if let Some(agent) = all.iter().find(|a| a.id == target) {
        let sups = superiors_farthest_first(agent, &all, assistant.as_deref());
        return Ok(sups.iter().any(|s| s == &caller));
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(id: &str, manager: bool, superior: Option<&str>, department: Option<&str>) -> Agent {
        Agent {
            id: id.into(),
            key: "/p/a".into(),
            manager,
            department: department.map(Into::into),
            superior: superior.map(Into::into),
            superior_is_assistant: false,
        }
    }

    fn kinds(list: &[(&'static str, String)]) -> Vec<String> {
        list.iter().map(|(k, i)| format!("{k}/{i}")).collect()
    }

    /// The project layer is the manager's own rules: only the manager chat receives it, never an
    /// agent and never a child chat of the manager or of an agent (`org-rules-layers.ts:layerScopes`).
    #[test]
    fn project_layer_reaches_the_manager_chat_alone() {
        let all = vec![
            chat("mgr", true, None, None),
            chat("lead", false, Some("mgr"), Some("dep")),
        ];
        let (mgr, lead) = (&all[0], &all[1]);
        assert_eq!(kinds(&scopes(mgr, &all, Some("asst"), false)), ["global/*", "project//p/a", "reports/asst", "self/mgr"]);
        assert_eq!(kinds(&scopes(mgr, &all, Some("asst"), true)), ["global/*", "reports/asst", "reports/mgr"]);
        assert_eq!(kinds(&scopes(lead, &all, Some("asst"), false)), ["global/*", "dept/dep", "reports/asst", "reports/mgr", "self/lead"]);
        assert_eq!(kinds(&scopes(lead, &all, Some("asst"), true)), ["global/*", "reports/asst", "reports/mgr", "reports/lead"]);
    }
}
