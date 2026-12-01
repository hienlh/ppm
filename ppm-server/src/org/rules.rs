use super::*;

fn checked_id(db: &Connection, kind: &str, id: &str) -> Result<String, Failure> {
    if !matches!(kind, "global" | "project" | "dept" | "reports" | "self") {
        return Err(api::bad("Unknown rules layer"));
    }
    if id.is_empty() {
        return Err(api::bad("A layer id is required"));
    }
    let (query, error) = match kind {
        "global" if id == "*" => return Ok(id.into()),
        "global" => return Err(api::bad("The global layer has the id *")),
        "project" => ("SELECT path FROM projects WHERE path=?1 UNION SELECT project_key FROM manager_chats WHERE project_key=?1", "No such project"),
        "dept" => ("SELECT id FROM org_departments WHERE id=?1 AND archived_at IS NULL", "No such department"),
        _ => {
            let session = db.query_row("SELECT thread_id FROM codex_sessions WHERE id=? AND thread_id IS NOT NULL", [id], |r| r.get::<_,String>(0)).optional()?.unwrap_or_else(||id.to_owned());
            let agent:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM org_members WHERE session_id=?1 AND archived_at IS NULL UNION ALL SELECT 1 FROM manager_chats WHERE session_id=?1)",[&session],|r|r.get(0))?;
            if agent || (kind=="reports" && db.query_row("SELECT EXISTS(SELECT 1 FROM assistant_sessions WHERE id=?)",[&session],|r|r.get::<_,bool>(0))?) {
                return Ok(session);
            }
            return Err(missing(if kind=="self" {"Only an agent or a manager chat has rules of its own"} else {"Only an agent, a manager or the PPM Assistant holds rules for those who report to it"}));
        }
    };
    db.query_row(query, [id], |r| r.get(0))
        .optional()?
        .ok_or_else(|| missing(error))
}

pub(super) async fn history(
    State(s): State<Server>,
    Query(q): Query<HashMap<String, String>>,
) -> Reply {
    api::db(s,move|db|{
        require(db)?;
        let kind=q.get("kind").map(String::as_str).unwrap_or("");
        let id=checked_id(db,kind,q.get("id").map(String::as_str).unwrap_or(""))?;
        let mut stmt=db.prepare("SELECT id,text,change,actor,at FROM org_rules_history WHERE scope_kind=? AND scope_id=? ORDER BY at DESC,id DESC LIMIT 100")?;
        let entries=stmt.query_map(params![kind,id],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"scope":{"kind":kind,"id":id},"text":r.get::<_,String>(1)?,"change":r.get::<_,String>(2)?,"actor":r.get::<_,String>(3)?,"at":r.get::<_,i64>(4)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(api::ok(json!({"history":entries})))
    }).await
}
