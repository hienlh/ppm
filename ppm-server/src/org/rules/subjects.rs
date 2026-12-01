use super::*;

pub(super) struct Agent {
    pub id: String,
    pub key: String,
    pub manager: bool,
    department: Option<String>,
    superior: Option<String>,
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
        if let Some(agent) = list.iter_mut().find(|a| a.id == id) {
            agent.department = department;
            agent.superior = superior;
        } else {
            list.push(Agent {
                id,
                key,
                department,
                superior,
                manager: false,
            });
        }
    }
    Ok(list)
}

pub(super) fn scopes(
    agent: &Agent,
    all: &[Agent],
    assistant: Option<&str>,
    child: bool,
) -> Vec<(&'static str, String)> {
    let mut result = vec![("global", "*".into()), ("project", agent.key.clone())];
    if !child {
        if let Some(dep) = &agent.department {
            result.push(("dept", dep.clone()));
        }
    }
    let mut chain = Vec::new();
    let mut current = agent;
    for _ in 0..32 {
        let parent = if current.manager {
            None
        } else {
            all.iter()
                .find(|a| Some(&a.id) == current.superior.as_ref() && a.key == current.key)
                .or_else(|| all.iter().find(|a| a.manager && a.key == current.key))
        };
        let id = parent.map(|a| a.id.as_str()).or(assistant);
        let Some(id) = id else { break };
        if id == agent.id || chain.contains(&id.to_owned()) {
            break;
        }
        chain.push(id.to_owned());
        let Some(next) = parent else { break };
        current = next;
    }
    result.extend(chain.into_iter().rev().map(|id| ("reports", id)));
    result.push((if child { "reports" } else { "self" }, agent.id.clone()));
    result
}
