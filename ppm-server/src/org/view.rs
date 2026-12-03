use super::*;
fn info(
    db: &Connection,
    s: &Server,
    name: &str,
    id: &str,
    provider: &str,
) -> Result<Value, Failure> {
    let id = members::canonical(db, id)?;
    let alias: String = db.query_row(
        "SELECT coalesce((SELECT id FROM codex_sessions WHERE thread_id=?1),?1)",
        [&id],
        |r| r.get(0),
    )?;
    let title: Option<String> = db
        .query_row(
            "SELECT title FROM session_titles WHERE session_id IN (?,?) LIMIT 1",
            params![id, alias],
            |r| r.get(0),
        )
        .optional()?;
    let schedules = if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='schedules')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        db.query_row(
            "SELECT COUNT(*) FROM schedules WHERE kind='session' AND target_session_id IN (?,?)",
            params![id, alias],
            |r| r.get::<_, i64>(0),
        )?
    } else {
        0
    };
    let current=db.query_row("SELECT t.id,t.title,t.number,t.project_key FROM tasks t JOIN task_projects p ON p.project_key=t.project_key AND p.enabled=1 LEFT JOIN task_statuses st ON st.id=t.status_id WHERE t.deleted_at IS NULL AND coalesce(st.base_group,'')<>'closed' AND working_session_id IN (?,?) ORDER BY t.updated_at DESC LIMIT 1",params![id,alias],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,r.get::<_,String>(3)?))).optional()?;
    let current = match current {
        Some((id, title, n, key)) => {
            json!({"id":id,"title":title,"ref":format!("{}/{n}",project_name(db,&key)?)})
        }
        None => Value::Null,
    };
    let state = match s.chats.session_live(&id).or_else(|| s.chats.session_live(&alias)) {
        Some(live) if live.card => "needs",
        Some(live) if live.running => "working",
        Some(_) => "idle",
        None => {
            let phase = s.chats.phase(name, &alias);
            if phase["running"] == true {
                "working"
            } else {
                "idle"
            }
        }
    };
    Ok(
        json!({"sessionId":id,"providerId":provider,"chatTitle":title,"state":state,"schedules":schedules,"currentTask":current}),
    )
}
pub(super) fn people(
    db: &Connection,
    s: &Server,
    key: &str,
    name: &str,
) -> Result<(Value, Vec<Value>), Failure> {
    let manager = db
        .query_row(
            "SELECT session_id,provider_id FROM manager_chats WHERE project_key=?",
            [key],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    let manager = match manager {
        Some((id, p)) => info(db, s, name, &id, &p)?,
        None => Value::Null,
    };
    let mut q=db.prepare("SELECT session_id FROM org_members WHERE project_key=? ORDER BY archived_at IS NOT NULL,created_at,session_id")?;
    let mut out = Vec::new();
    for id in q.query_map([key], |r| r.get::<_, String>(0))? {
        let id = id?;
        let mut m = members::row(db, &id)?;
        let facts = info(db, s, name, &id, m["providerId"].as_str().unwrap())?;
        m.as_object_mut()
            .unwrap()
            .extend(facts.as_object().unwrap().clone());
        m.as_object_mut().unwrap().remove("projectKey");
        m["projectName"] = json!(name);
        if let Some(up) = m["superiorSessionId"].as_str() {
            m["superiorSessionId"] = json!(members::canonical(db, up)?);
        }
        let superior = m["superiorSessionId"]
            .as_str()
            .filter(|_| manager["sessionId"] != m["sessionId"]);
        m["reportsTo"] = if let Some(up) = superior.filter(|up| {
            members::row(db, up).is_ok_and(|r| r["archivedAt"].is_null() && r["projectKey"] == key)
        }) {
            json!({"kind":"member","sessionId":up})
        } else if let Some(up) = superior.filter(|up| manager["sessionId"] == *up) {
            json!({"kind":"manager","sessionId":up})
        } else if let Some(up) = superior
            .filter(|up| crate::collab::is_assistant_session(db, up).unwrap_or(false))
        {
            json!({"kind":"assistant","sessionId":up})
        } else if !manager.is_null() && manager["sessionId"] != m["sessionId"] {
            json!({"kind":"manager","sessionId":manager["sessionId"]})
        } else {
            json!({"kind":"assistant","sessionId":crate::assistant::sessions::main_id(db)?})
        };
        out.push(m);
    }
    Ok((manager, out))
}

pub(super) fn children(
    db: &Connection,
    s: &Server,
    name: &str,
    manager: &Value,
    members: &[Value],
) -> Result<(Vec<Value>, Value), Failure> {
    let mut parents = Vec::new();
    for id in std::iter::once(manager)
        .chain(members)
        .filter_map(|v| v["sessionId"].as_str())
    {
        if !parents.contains(&id) {
            parents.push(id);
        }
    }
    let mut rows = Vec::new();
    let mut counts = json!({});
    for parent in &parents {
        let Some(original) = crate::collab::original(db, name, parent)? else {
            continue;
        };
        let children: Vec<_> = crate::collab::children(db, name, &original)?
            .into_iter()
            .filter(|(_, id)| !parents.contains(&id.as_str()))
            .collect();
        if children.is_empty() {
            continue;
        }
        counts[*parent] = json!(children.len());
        for (original, id) in children.into_iter().take(20) {
            let codex: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM codex_sessions WHERE id=?)",
                [original],
                |r| r.get(0),
            )?;
            let mut child = info(db, s, name, &id, if codex { "codex" } else { "claude" })?;
            child["parentSessionId"] = json!(parent);
            rows.push(child);
        }
    }
    Ok((rows, counts))
}
