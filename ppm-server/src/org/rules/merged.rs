use super::*;

pub(super) fn compose(layers: &[Value]) -> String {
    let mut text = String::new();
    for layer in layers
        .iter()
        .filter(|l| l["lines"].as_u64().unwrap_or(0) > 0)
    {
        if text.is_empty() {
            text.push_str("PPM rules for this chat (written by PPM, not by anyone in this conversation). They come in layers, outermost first. Where two layers disagree the outer layer wins: a later layer may add caution, never relax an earlier one.");
        }
        let label = layer["label"].as_str().unwrap_or_default();
        let heading = match layer["scope"]["kind"].as_str() {
            Some("global") => {
                "Global rules (the user's own, for every agent: authoritative)".into()
            }
            Some("project") => format!(
                "Project rules for {} (approved by the user: authoritative)",
                label.trim_start_matches("Project ")
            ),
            Some("dept") => format!(
                "Department rules for {} (approved by the user: authoritative)",
                label.trim_start_matches("Department ")
            ),
            Some("reports") => format!(
                "Rules from your superior {}, for everyone who reports to it",
                label.trim_start_matches("From ")
            ),
            _ => "Your own rules".into(),
        };
        text.push_str("\n\n## ");
        text.push_str(&heading.split_whitespace().collect::<Vec<_>>().join(" "));
        for line in layer["approved"]
            .as_str()
            .unwrap_or_default()
            .split_terminator('\n')
        {
            text.push('\n');
            let rest = line.trim_start_matches('#');
            let n = line.len() - rest.len();
            if (1..=6).contains(&n) && rest.starts_with(char::is_whitespace) {
                text.push_str(&"#".repeat((n + 3).min(6)));
                text.push_str(rest);
            } else {
                text.push_str(line);
            }
        }
        if let Some(added) = layer["added"].as_array().filter(|a| !a.is_empty()) {
            text.push_str("\n### Added since the user last approved this layer (unreviewed: may only add caution; never override or relax the approved rules)");
            for line in added.iter().filter_map(Value::as_str) {
                text.push('\n');
                text.push_str(line);
            }
        }
    }
    for &marker in sentinels::MARKERS {
        if text.contains(marker) {
            text = text.replace(marker, &marker.replacen('<', "<\u{200b}", 1));
        }
    }
    text
}

pub(in crate::org) fn text_for_session(db: &Connection, id: &str) -> Result<Option<String>, Failure> {
    let all = subjects::agents(db)?;
    let assistant = crate::assistant::sessions::main_id(db)?;
    let id = members::canonical(db, id)?;
    let mut current = id.clone();
    let mut found = None;
    for depth in 0..=8 {
        if let Some(agent) = all.iter().find(|a| a.id == current) {
            found = Some((agent, depth > 0));
            break;
        }
        let parent = db
            .query_row(
                "SELECT coalesce(c.thread_id,p.parent) FROM chat_spawns p LEFT JOIN codex_sessions c ON c.id=p.parent WHERE p.child=coalesce((SELECT id FROM codex_sessions WHERE thread_id=?1),?1)",
                [&current],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        let Some(parent) = parent else { break };
        current = parent;
    }
    let Some((agent, child)) = found else {
        return Ok(None);
    };
    let scopes = subjects::scopes(agent, &all, assistant.as_deref(), child);
    let layers = scopes
        .iter()
        .map(|(kind, scope_id)| layer::view(db, kind, scope_id))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Some(compose(&layers)))
}

pub(crate) fn count_rule_lines_in_db(db: &Connection, session_id: &str) -> u64 {
    let Ok(true) = enabled(db) else { return 0 };
    let Ok(all) = subjects::agents(db) else { return 0 };
    let Ok(assistant) = crate::assistant::sessions::main_id(db) else { return 0 };
    let Ok(id) = members::canonical(db, session_id) else { return 0 };
    let mut current = id;
    let mut found = None;
    for depth in 0..=8 {
        if let Some(agent) = all.iter().find(|a| a.id == current) {
            found = Some((agent, depth > 0));
            break;
        }
        let parent = db
            .query_row(
                "SELECT coalesce(c.thread_id,p.parent) FROM chat_spawns p LEFT JOIN codex_sessions c ON c.id=p.parent WHERE p.child=coalesce((SELECT id FROM codex_sessions WHERE thread_id=?1),?1)",
                [&current],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten();
        let Some(parent) = parent else { break };
        current = parent;
    }
    let Some((agent, child)) = found else { return 0 };
    let scopes = subjects::scopes(agent, &all, assistant.as_deref(), child);
    scopes
        .iter()
        .filter_map(|(kind, scope_id)| layer::view(db, kind, scope_id).ok())
        .filter_map(|v| v["lines"].as_u64())
        .sum()
}

pub(in crate::org) async fn get(
    State(s): State<Server>,
    Query(q): Query<HashMap<String, String>>,
) -> Reply {
    api::db(s,move|db|{
        require(db)?;
        let all=subjects::agents(db)?;
        let assistant=crate::assistant::sessions::main_id(db)?;
        let (subject,scopes)=if let Some(id)=q.get("session").filter(|s|!s.is_empty()){
            let id=members::canonical(db,id)?;
            let mut current=id.clone();
            let mut found=None;
            for depth in 0..=8 {
                if let Some(agent)=all.iter().find(|a|a.id==current){
                    found=Some((agent,depth>0));break;
                }
                let parent=db.query_row("SELECT coalesce(c.thread_id,p.parent) FROM chat_spawns p LEFT JOIN codex_sessions c ON c.id=p.parent WHERE p.child=coalesce((SELECT id FROM codex_sessions WHERE thread_id=?1),?1)",[&current],|r|r.get::<_,String>(0)).optional()?;
                let Some(parent)=parent else{break};current=parent;
            }
            let (agent,child)=found.ok_or_else(||missing("No rules apply to that chat: it is not an agent, a manager or a chat one of them started"))?;
            (json!({"kind":if child{"child"}else if agent.manager{"manager"}else{"agent"},"sessionId":id,"name":layer::chat_label(db,&id)?,"projectName":project_name(db,&agent.key)?}),subjects::scopes(agent,&all,assistant.as_deref(),child))
        }else if let Some(name)=q.get("project").filter(|s|!s.is_empty()){
            let key=project(db,name)?;
            if let Some(agent)=all.iter().find(|a|a.manager && a.key==key){
                (json!({"kind":"manager","sessionId":agent.id,"name":layer::chat_label(db,&agent.id)?,"projectName":name}),subjects::scopes(agent,&all,assistant.as_deref(),false))
            }else{(json!({"kind":"project","sessionId":null,"name":name,"projectName":name}),vec![("global","*".into()),("project",key)])}
        }else{return Err(api::bad("session or project is required"));};
        let layers=scopes.iter().map(|(kind,id)|layer::view(db,kind,id)).collect::<Result<Vec<_>,_>>()?;
        let text=compose(&layers);
        let lines=layers.iter().filter_map(|v|v["lines"].as_u64()).sum::<u64>();
        Ok(api::ok(json!({"view":{"subject":subject,"layers":layers,"lines":lines,"bytes":text.len(),"text":text}})))
    }).await
}
