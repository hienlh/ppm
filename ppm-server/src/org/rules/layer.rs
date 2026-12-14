use super::*;

pub(super) fn chat_label(db: &Connection, id: &str) -> rusqlite::Result<String> {
    for alias in crate::basic::sessions::identity_ids(db, id)? {
        let label: Option<String> = db.query_row("SELECT CASE WHEN EXISTS(SELECT 1 FROM assistant_sessions WHERE id=?1) THEN 'the PPM Assistant' ELSE coalesce((SELECT title FROM org_members WHERE session_id=?1),(SELECT title FROM session_titles WHERE session_id=?1)) END",[&alias],|r|r.get(0))?;
        if let Some(label) = label { return Ok(label); }
    }
    Ok("another chat".into())
}

pub(super) fn count_lines(text: &str) -> usize {
    text.lines()
        .map(str::trim)
        .filter(|line| {
            let rest = line.trim_start_matches('#');
            let heading = matches!(line.len() - rest.len(), 1..=6)
                && (rest.is_empty() || rest.starts_with(char::is_whitespace));
            !line.is_empty() && !heading
        })
        .count()
}

pub(super) fn label(db: &Connection, kind: &str, id: &str) -> Result<String, Failure> {
    Ok(match kind {
        "global" => "Global".into(),
        "project" => format!("Project {}", project_name(db, id)?),
        "dept" => {
            let n: String = db
                .query_row("SELECT name FROM org_departments WHERE id=?", [id], |r| {
                    r.get(0)
                })
                .optional()?
                .unwrap_or_else(|| "this department".into());
            format!("Department {n}")
        }
        "reports" => format!("From {}", chat_label(db, id)?),
        _ => "Own".into(),
    })
}

pub(super) fn view(db: &Connection, kind: &str, id: &str) -> Result<Value, Failure> {
    let owned = identity::layer_id(db, kind, id)?;
    let id = owned.as_str();
    let (label, who, edit) = match kind {
        "global" => (
            "Global".into(),
            "Every agent, every project".into(),
            "Only you",
        ),
        "project" => {
            let n = project_name(db, id)?;
            (
                format!("Project {n}"),
                format!("The manager chat of {n}"),
                "You; the project's manager may add cautious lines",
            )
        }
        "dept" => {
            let n: String =
                db.query_row("SELECT name FROM org_departments WHERE id=?", [id], |r| {
                    r.get(0)
                })?;
            (
                format!("Department {n}"),
                format!("Members of {n}"),
                "You; its head may add cautious lines",
            )
        }
        "reports" => {
            let n = chat_label(db, id)?;
            (
                format!("From {n}"),
                format!("Everyone who reports to {n}"),
                "You; that chat may add cautious lines",
            )
        }
        _ => (
            "Own".into(),
            format!("Only {}", chat_label(db, id)?),
            "You; the chat itself may add cautious lines",
        ),
    };
    let (approved,accepted,proposed,hash)=db.query_row("SELECT approved,accepted,proposed,pending_hash FROM org_rules WHERE scope_kind=?1 AND scope_id=?2 UNION ALL SELECT rules_approved,rules_accepted,rules_proposed,rules_pending_hash FROM manager_chats WHERE ?1='project' AND project_key=?2 LIMIT 1",params![kind,id],|r|Ok((r.get::<_,Option<String>>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,Option<String>>(2)?,r.get::<_,Option<String>>(3)?))).optional()?.unwrap_or_default();
    let approved = match approved {
        None if kind == "project"
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM manager_chats WHERE project_key=?)",
                [id],
                |r| r.get::<_, bool>(0),
            )? =>
        {
            let own=db.query_row("SELECT json_extract(value,'$.manager_template') FROM settings WHERE key='assistant'",[],|r|r.get::<_,Option<String>>(0)).optional()?.flatten();
            match own.filter(|s| !s.trim().is_empty()) {
                Some(mut s) => {
                    if !s.ends_with('\n') {
                        s.push('\n')
                    }
                    s
                }
                None => include_str!("../../assistant/manager-template.md").into(),
            }
        }
        value => value.unwrap_or_default(),
    };
    let accepted = accepted.as_deref().unwrap_or(&approved);
    let (added, _) = diff::changes(&approved, accepted);
    let held = proposed
        .zip(hash.filter(|s| !s.is_empty()))
        .map(|(text, hash)| {
            let (plus, minus) = diff::changes(accepted, &text);
            json!({"hash":hash,"proposed":text,"added":plus,"removed":minus})
        });
    let last=db.query_row("SELECT at,actor,change FROM org_rules_history WHERE scope_kind=? AND scope_id=? ORDER BY at DESC,id DESC LIMIT 1",params![kind,id],|r|Ok(json!({"at":r.get::<_,i64>(0)?,"actor":r.get::<_,String>(1)?,"change":r.get::<_,String>(2)?}))).optional()?;
    let approved = approved.trim();
    let extra = added.join("\n");
    Ok(
        json!({"scope":{"kind":kind,"id":id},"label":label,"who":who,"edit":edit,"approved":approved,"added":added,"accepted":accepted,"lines":count_lines(approved)+count_lines(&extra),"bytes":approved.len()+extra.len(),"maxBytes":super::write::layer_max_bytes(db,kind,id)?,"held":held,"lastChange":last}),
    )
}
