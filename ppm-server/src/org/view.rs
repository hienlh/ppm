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

/// How many child chats the chart lists in full per org chat (`ORG_CHILDREN_LISTED`).
pub(super) const CHILDREN_LISTED: usize = 20;
/// A child chat active this recently is "in use" even when idle and unscheduled.
pub(super) const IN_USE_WINDOW_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// What the chart ranks a child chat by, before its full facts are read.
#[derive(Debug, Clone)]
pub(super) struct ChildRank {
    pub original: String,
    pub id: String,
    /// When it last did anything, in ms: its newest trace event, else its creation time.
    pub last_active: Option<i64>,
    pub in_use: bool,
}

/// In use first, then newest first; ties keep their spawn order newest first. Pure, so the order is
/// testable without a server.
pub(super) fn rank_children(mut rows: Vec<ChildRank>) -> Vec<ChildRank> {
    // Spawn order is oldest first; reversing first makes the stable sort break ties newest first.
    rows.reverse();
    rows.sort_by(|a, b| b.in_use.cmp(&a.in_use).then(b.last_active.cmp(&a.last_active)));
    rows
}

/// The newest session-trace event of a chat (by its PPM id or a provider id it migrated to).
fn trace_last_active(trace: Option<&Connection>, original: &str, id: &str) -> Option<i64> {
    let trace = trace?;
    trace
        .query_row(
            "SELECT max(ts) FROM (SELECT (SELECT ts FROM session_events WHERE trace_id=t ORDER BY seq DESC LIMIT 1) AS ts
               FROM (SELECT ?1 AS t UNION SELECT ?2 UNION SELECT trace_id FROM trace_aliases WHERE alias_id IN (?1,?2)))",
            params![original, id],
            |r| r.get::<_, Option<i64>>(0),
        )
        .ok()
        .flatten()
}

fn created_ms(db: &Connection, original: &str) -> Result<Option<i64>, Failure> {
    let created: Option<String> = db
        .query_row("SELECT created FROM chat_sessions WHERE id=?", [original], |r| r.get(0))
        .optional()?;
    Ok(created.and_then(|c| c.parse::<jiff::Timestamp>().ok()).map(|t| t.as_millisecond()))
}

fn schedule_count(db: &Connection, original: &str, id: &str) -> Result<i64, Failure> {
    let has_table = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='schedules')",
        [],
        |r| r.get::<_, bool>(0),
    )?;
    if !has_table {
        return Ok(0);
    }
    Ok(db.query_row(
        "SELECT COUNT(*) FROM schedules WHERE kind='session' AND target_session_id IN (?,?)",
        params![original, id],
        |r| r.get(0),
    )?)
}

/// Whether the chat is running or shows a card, from the live registry only (no database read).
fn is_live_busy(s: &Server, name: &str, original: &str, id: &str) -> bool {
    match s.chats.session_live(id).or_else(|| s.chats.session_live(original)) {
        Some(live) => live.card || live.running,
        None => s.chats.phase(name, original)["running"] == true,
    }
}

/// Every child chat of every org chat, ranked; the first `CHILDREN_LISTED` of each in full. Answers
/// the listed rows, each org chat's total, and how many of them are in use (running, waiting on the
/// user, scheduled, or active within `IN_USE_WINDOW_MS`).
pub(super) fn children(
    db: &Connection,
    s: &Server,
    name: &str,
    manager: &Value,
    members: &[Value],
    trace: Option<&Connection>,
) -> Result<(Vec<Value>, Value, Value), Failure> {
    let mut parents = Vec::new();
    for id in std::iter::once(manager)
        .chain(members)
        .filter_map(|v| v["sessionId"].as_str())
    {
        if !parents.contains(&id) {
            parents.push(id);
        }
    }
    let now = jiff::Timestamp::now().as_millisecond();
    let mut rows = Vec::new();
    let mut counts = json!({});
    let mut active = json!({});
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
        let mut ranks = Vec::with_capacity(children.len());
        for (original, id) in children {
            let last_active = trace_last_active(trace, &original, &id)
                .into_iter()
                .chain(created_ms(db, &original)?)
                .max();
            let in_use = is_live_busy(s, name, &original, &id)
                || schedule_count(db, &original, &id)? > 0
                || last_active.is_some_and(|at| now - at <= IN_USE_WINDOW_MS);
            ranks.push(ChildRank { original, id, last_active, in_use });
        }
        counts[*parent] = json!(ranks.len());
        active[*parent] = json!(ranks.iter().filter(|r| r.in_use).count());
        for rank in rank_children(ranks).into_iter().take(CHILDREN_LISTED) {
            let provider = crate::basic::sessions::recorded_provider(db, &rank.original)?;
            let mut child = info(db, s, name, &rank.id, &provider)?;
            child["parentSessionId"] = json!(parent);
            child["lastActiveAt"] = json!(rank.last_active);
            child["inUse"] = json!(rank.in_use);
            rows.push(child);
        }
    }
    Ok((rows, counts, active))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(id: &str, last_active: Option<i64>, in_use: bool) -> ChildRank {
        ChildRank { original: id.into(), id: id.into(), last_active, in_use }
    }

    fn ids(rows: &[ChildRank]) -> Vec<&str> {
        rows.iter().map(|r| r.id.as_str()).collect()
    }

    #[test]
    fn in_use_chats_come_first_then_the_newest() {
        // Spawn order, oldest first, as `collab::children` answers it.
        let ranked = rank_children(vec![
            r("old-idle", Some(10), false),
            r("old-scheduled", Some(20), true),
            r("new-idle", Some(90), false),
            r("newest-running", Some(100), true),
        ]);
        assert_eq!(ids(&ranked), ["newest-running", "old-scheduled", "new-idle", "old-idle"]);
    }

    #[test]
    fn the_listed_twenty_are_the_newest_not_the_oldest() {
        let rows: Vec<_> = (0..30).map(|i| r(&format!("c{i:02}"), Some(i), false)).collect();
        let listed: Vec<_> = rank_children(rows).into_iter().take(CHILDREN_LISTED).collect();
        assert_eq!(listed.first().unwrap().id, "c29");
        assert_eq!(listed.last().unwrap().id, "c10");
    }

    #[test]
    fn chats_with_no_known_time_sort_last_newest_spawn_first() {
        let ranked = rank_children(vec![r("a", None, false), r("b", None, false), r("c", Some(5), false)]);
        assert_eq!(ids(&ranked), ["c", "b", "a"]);
    }

    #[test]
    fn the_last_active_time_is_the_newest_trace_event_or_an_alias_of_it() {
        let dir = tempfile::tempdir().unwrap();
        let trace = crate::session_trace::open(dir.path()).unwrap();
        trace
            .execute_batch(
                "INSERT INTO session_events(trace_id,seq,ts,source,origin,type,payload_json) VALUES
                   ('ppm-1',1,100,'server','ws','user_message','{}'),('ppm-1',2,300,'server','ws','done','{}'),
                   ('ppm-2',1,50,'server','ws','user_message','{}'),('moved',1,900,'server','ws','done','{}');
                 INSERT INTO trace_aliases VALUES('thread-2','moved',1);",
            )
            .unwrap();
        assert_eq!(trace_last_active(Some(&trace), "ppm-1", "ppm-1"), Some(300));
        assert_eq!(trace_last_active(Some(&trace), "ppm-2", "thread-2"), Some(900));
        assert_eq!(trace_last_active(Some(&trace), "none", "none"), None);
        assert_eq!(trace_last_active(None, "ppm-1", "ppm-1"), None);
    }
}
