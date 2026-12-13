//! `org_member_add` on `/api/sessions-mcp` (`ppm-sessions`): an AI makes an existing chat an agent
//! of the team. It takes the same checks as `POST /api/org/members` (`members::promotable_chat`,
//! `members::insert_member`), writes the starting rules as the agent's own layer the way a new
//! agent's are written (`save_own_rules`: in force, or held on a card while the user approves every
//! AI rule change), tells the user on the team-change note (the same flow `create_session` with a
//! `role` and `org_member_update` use), and tells the promoted chat about its new role.
use super::org_tools::{caller_name, department_arg, fail, json_result, ORG_OFF_MESSAGE};
use super::*;
use crate::org::{members, OrgChange, OrgChangeKind, OrgFieldChange, OwnRules};
use serde_json::Value;

pub(crate) const ORG_MEMBER_ADD_TOOL: &str = "org_member_add";

/// What the database half decided: the new agent, or why not.
#[derive(Debug)]
pub(crate) struct Promoted {
    pub agent_id: String,
    pub provider: String,
    pub project_name: String,
    pub project_key: String,
    pub title: String,
    pub icon: String,
    pub chat_title: Option<String>,
    pub reports_to: String,
    pub department: Option<String>,
    pub rules: Option<String>,
    /// Who made it, as a rules history row names an AI: `manager`, `agent` or `assistant`.
    pub actor: &'static str,
    /// The calling chat in words, for the note and the promoted chat.
    pub by_chat: String,
}

fn arg_text<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str).map(crate::org::rules::propose::es_trim).filter(|v| !v.is_empty())
}

/// The project a chat belongs to, by any id it goes by; None for an Assistant or PPM chat.
fn chat_project(db: &Connection, id: &str) -> Result<Option<String>, Failure> {
    Ok(db
        .query_row(
            "SELECT s.project FROM chat_sessions s LEFT JOIN codex_sessions c ON c.id=s.id
              WHERE (s.id=?1 OR c.thread_id=?1) AND s.project IS NOT NULL",
            [id],
            |r| r.get::<_, String>(0),
        )
        .optional()?)
}

fn chat_title(db: &Connection, id: &str) -> Result<Option<String>, Failure> {
    Ok(db
        .query_row(
            "SELECT title FROM session_titles WHERE session_id IN (?1,(SELECT id FROM codex_sessions WHERE thread_id=?1)) LIMIT 1",
            [id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .filter(|t| !t.trim().is_empty()))
}

/// Checks the call against the chart and against who is calling, and makes the agent, in one
/// transaction. `Ok(Err(message))` is a refusal for the AI; the chart is left as it was.
pub(crate) fn promote_tx(
    db: &mut Connection,
    caller: &str,
    is_assistant: bool,
    caller_project: &str,
    args: &Value,
) -> Result<Result<Promoted, String>, Failure> {
    let Some(raw_session) = arg_text(args, "session").map(str::to_owned) else {
        return Ok(Err("`session` is required: the id of the chat to make an agent.".into()));
    };
    let Some(title) = arg_text(args, "title").map(str::to_owned) else {
        return Ok(Err("`title` is required: the agent's job in a few words, one line of at most 60 characters.".into()));
    };
    let rules = match members::starting_rules_arg(args.get("rules").unwrap_or(&Value::Null)) {
        Ok(r) => r,
        Err(e) => return Ok(Err(format!("`rules`: {}.", e.1))),
    };
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if !crate::org::enabled(&tx)? {
        return Ok(Err(ORG_OFF_MESSAGE.into()));
    }
    let caller_canon = members::canonical(&tx, caller)?;
    let Some(name) = chat_project(&tx, &raw_session)? else {
        return Ok(Err("No chat with that id in a project of PPM.".into()));
    };
    if !is_assistant && name != caller_project {
        return Ok(Err(format!("That chat belongs to another project ({name}); you may make agents only of chats of your own project.")));
    }
    let (id, provider) = match members::promotable_chat(&tx, &name, &raw_session) {
        Ok(found) => found,
        Err(e) if e.0.is_client_error() => return Ok(Err(format!("{}.", e.1.trim_end_matches('.')))),
        Err(e) => return Err(e),
    };
    let key: String = tx.query_row("SELECT path FROM projects WHERE name=?", [&name], |r| r.get(0))?;
    let manager = members::manager_of(&tx, &key)?;
    let is_manager = manager.as_deref() == Some(caller_canon.as_str());
    let opener = members::spawner_of(&tx, &id)?;
    let is_opener = opener.as_deref() == Some(caller_canon.as_str());
    if !is_assistant && !is_manager && !is_opener {
        return Ok(Err("Only the project's manager chat, the PPM Assistant or the chat that opened it may make it an agent.".into()));
    }
    // `superior`: absent is the default (whoever opened the chat, else the manager); null is the manager.
    let superior = match args.get("superior") {
        None => None,
        Some(Value::Null) => Some(manager.clone().filter(|m| m != &id)),
        Some(Value::String(s)) if crate::org::rules::propose::es_trim(s).is_empty() => None,
        Some(Value::String(s)) => Some(Some(members::canonical(&tx, crate::org::rules::propose::es_trim(s))?)),
        Some(_) => return Ok(Err("`superior` must be a session id, or null for the project's manager.".into())),
    };
    let department_id = match args.get("department") {
        None => None,
        Some(v) => match department_arg(&tx, &key, &name, v)? {
            Ok(d) => d,
            Err(msg) => return Ok(Err(msg)),
        },
    };
    let icon = match args.get("icon") {
        None | Some(Value::Null) => "bot".to_owned(),
        Some(v) => match v.as_str().filter(|s| members::ICONS.contains(s)) {
            Some(s) => s.to_owned(),
            None => return Ok(Err(format!("`icon` must be one of: {}.", members::ICONS.join(", ")))),
        },
    };
    let Some(clean_title) = crate::org::clean_title(&title) else {
        return Ok(Err("`title` must be one line of at most 60 characters.".into()));
    };
    let promotion = members::Promotion {
        title: clean_title.clone(),
        icon: icon.clone(),
        superior: superior.clone(),
        department: department_id.clone(),
        created_by_kind: if is_assistant { "assistant" } else { "session" },
        created_by_session: Some(caller_canon.clone()),
    };
    // An agent that opened the chat keeps it within its own branch: under itself or someone it oversees.
    if !is_assistant && !is_manager {
        let effective = match &superior {
            Some(s) => s.clone(),
            None => members::default_superior(&tx, &key, &id)?,
        };
        let within = match effective.as_deref() {
            Some(up) => up == caller_canon || crate::org::oversees(&tx, &caller_canon, up)?,
            None => false,
        };
        if !within {
            return Ok(Err("You may put the new agent only under yourself or under an agent that reports to you.".into()));
        }
    }
    let member = match members::insert_member(&tx, &name, &key, &id, &provider, &promotion) {
        Ok(m) => m,
        Err(e) if e.0.is_client_error() => return Ok(Err(format!("The chat was not made an agent: {}.", e.1.trim_end_matches('.')))),
        Err(e) => return Err(e),
    };
    let sup = member["superiorSessionId"].as_str().map(str::to_owned);
    let reports_to = match sup.as_deref() {
        None => "PPM Assistant".to_owned(),
        Some(s) if manager.as_deref() == Some(s) => "The project's manager chat".to_owned(),
        Some(s) if is_assistant_session(&tx, s)? => "PPM Assistant".to_owned(),
        Some(s) => members::row_optional(&tx, s)?
            .and_then(|m| m["title"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "An agent".to_owned()),
    };
    let department = match &department_id {
        Some(d) => crate::org::active_departments(&tx, &key)?.into_iter().find(|(id, _)| id == d).map(|(_, n)| n),
        None => None,
    };
    let by_chat = caller_name(&tx, &caller_canon, is_assistant, manager.as_deref())?;
    let chat_title = chat_title(&tx, &id)?;
    tx.commit()?;
    Ok(Ok(Promoted {
        agent_id: id,
        provider,
        project_name: name,
        project_key: key,
        title: clean_title,
        icon,
        chat_title,
        reports_to,
        department,
        rules,
        actor: if is_assistant { "assistant" } else if is_manager { "manager" } else { "agent" },
        by_chat,
    }))
}

/// What the promoted chat is told, as a note from PPM. Every name in it went through the chart's
/// label rules (one line, short), and the whole is defused of PPM's block markers.
pub(crate) fn role_note(p: &Promoted, rules: Option<&Result<OwnRules, String>>) -> String {
    let mut lines = vec![
        format!("PPM: {} made this chat an agent of the {} team.", p.by_chat, p.project_name),
        format!("Title: {}", p.title),
        format!("Reports to: {}", p.reports_to),
    ];
    if let Some(d) = &p.department {
        lines.push(format!("Department: {d}"));
    }
    lines.push(match rules {
        Some(Ok(OwnRules::Saved)) => "Your own rules layer now holds the starting rules you were given; PPM shows them with the team's rules at the start of each turn.".into(),
        Some(Ok(OwnRules::Held)) => "Starting rules were proposed for you; they wait for the user's approval and are not in force yet.".into(),
        Some(Err(_)) => "Starting rules were proposed for you but could not be saved; the user can write them on the Rules screen.".into(),
        None => "Your own rules layer is empty; the team's rules reach you from your next turn.".into(),
    });
    lines.push("Carry on with your work; this note needs no answer.".into());
    crate::org::neutralize_block_markers(&lines.join("\n"))
}

pub(crate) async fn call(s: Server, project: String, caller: String, args: Value) -> Result<Value, Failure> {
    let is_assistant = project == crate::assistant::sessions::PROJECT;
    let done = {
        let caller = caller.clone();
        let project = project.clone();
        api::db(s.clone(), move |db| promote_tx(db, &caller, is_assistant, &project, &args)).await?
    };
    let p = match done {
        Ok(p) => p,
        Err(msg) => {
            plog!(Info, "org", &caller, "org_member_add refused: {msg}");
            return Ok(fail(&msg));
        }
    };
    plog!(Info, "org", &caller, "org_member_add made chat {} the agent \"{}\" in {}", p.agent_id, p.title, p.project_name);
    crate::org::announce_org_changed(&s, std::slice::from_ref(&p.project_name));
    let rules = match p.rules.as_deref() {
        Some(text) => Some(crate::org::save_own_rules(&s, &p.agent_id, text, p.actor).await),
        None => None,
    };
    let mut changes = vec![
        OrgFieldChange { label: "Chat", from: None, to: p.chat_title.clone().unwrap_or_else(|| "Untitled chat".into()) },
        OrgFieldChange { label: "Title", from: None, to: p.title.clone() },
        OrgFieldChange { label: "Icon", from: None, to: p.icon.clone() },
    ];
    if let Some(d) = &p.department {
        changes.push(OrgFieldChange { label: "Department", from: None, to: d.clone() });
    }
    changes.push(OrgFieldChange { label: "Reports to", from: None, to: p.reports_to.clone() });
    let warning = match &rules {
        Some(Err(_)) => Some("Its starting rules were not saved: write them on the Rules screen."),
        Some(Ok(OwnRules::Held)) => Some("Its starting rules wait for your approval on their own card."),
        _ => None,
    };
    crate::org::announce_org_change(
        &s,
        OrgChange {
            kind: OrgChangeKind::AgentPromoted,
            project_name: p.project_name.clone(),
            project_key: p.project_key.clone(),
            agent_session_id: p.agent_id.clone(),
            agent_provider_id: Some(p.provider.clone()),
            agent_title: p.title.clone(),
            by_chat: p.by_chat.clone(),
            changes,
            rules: if matches!(rules, Some(Ok(OwnRules::Saved))) { p.rules.clone() } else { None },
            warning: warning.map(str::to_owned),
        },
    )
    .await;
    let told = crate::chat::socket::deliver_system_note(
        s.clone(),
        p.project_name.clone(),
        p.agent_id.clone(),
        p.provider.clone(),
        role_note(&p, rules.as_ref()),
    )
    .await;
    if let Err(e) = &told {
        plog!(Warn, "org", &caller, "org_member_add: the new agent {} was not told its role: {}", p.agent_id, e.1);
    }
    let rules_state = match &rules {
        None => "none",
        Some(Ok(OwnRules::Saved)) => "saved",
        Some(Ok(OwnRules::Held)) => "waiting_for_user",
        Some(Err(_)) => "not_saved",
    };
    let mut note = String::from("The chat is now an agent: the chart shows it, and the user was told on a card and can remove the role there.");
    match &rules {
        Some(Ok(OwnRules::Held)) => note.push_str(" Its starting rules wait for the user's approval on a card; nothing of them is in force yet."),
        Some(Err(why)) => note.push_str(&format!(" Its starting rules were not saved: {why} Tell the user; they can write them on the Rules screen.")),
        _ => {}
    }
    note.push_str(if told.is_ok() {
        " The chat was told its new role."
    } else {
        " PPM could not tell the chat its new role; tell it yourself with send_to_session."
    });
    Ok(json_result(
        json!({
            "added": true,
            "agent": {
                "session": p.agent_id,
                "title": p.title,
                "project": p.project_name,
                "reportsTo": p.reports_to,
                "department": p.department,
                "rules": rules_state,
            },
            "note": note,
        }),
        false,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A project `a` at `/p/a` with the chart on, manager `mgr`, agent `ag` under it, and chats:
    /// `c-mgr` opened by the manager, `c-ag` opened by the agent, `c-plain` opened by nobody.
    fn fixture() -> (tempfile::TempDir, crate::storage::Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        db.execute_batch(
            "INSERT INTO projects(path,name,sort_order) VALUES('/p/a','a',0),('/p/b','b',1);
             INSERT INTO settings(key,value) VALUES('agent_org','{\"enabled\":true}');
             INSERT INTO chat_sessions(id,project,title,created) VALUES
               ('mgr','a','QL a','2026-01-01T00:00:00Z'),('ag','a','Agent','2026-01-01T00:00:00Z'),
               ('c-mgr','a','QL Slack','2026-01-01T00:00:00Z'),('c-ag','a','Sub','2026-01-01T00:00:00Z'),
               ('c-plain','a','Plain','2026-01-01T00:00:00Z'),('c-b','b','Other','2026-01-01T00:00:00Z');
             INSERT INTO session_titles(session_id,title) VALUES('c-mgr','QL Slack');
             INSERT INTO chat_spawns(child,parent) VALUES('c-mgr','mgr'),('c-ag','ag');
             INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at)
               VALUES('/p/a','/p/a','mgr','claude','user',1);
             INSERT INTO org_members(session_id,provider_id,project_key,title,icon,superior_session_id,department_id,created_by_kind,created_by_session,created_at,updated_at,archived_at)
               VALUES('ag','claude','/p/a','Ops','bot','mgr',NULL,'user',NULL,1,1,NULL);
             INSERT INTO assistant_sessions(id,provider,title,created) VALUES('asst','claude','Assistant','2026-01-01T00:00:00Z');",
        )
        .unwrap();
        (dir, db)
    }

    fn superior_of(db: &Connection, id: &str) -> Option<String> {
        db.query_row("SELECT superior_session_id FROM org_members WHERE session_id=?", [id], |r| r.get(0)).unwrap()
    }

    #[test]
    fn the_manager_makes_a_chat_it_opened_an_agent_that_reports_to_it() {
        let (_d, mut db) = fixture();
        let p = promote_tx(&mut db, "mgr", false, "a", &json!({"session": "c-mgr", "title": "Slack manager", "icon": "hash"}))
            .unwrap()
            .unwrap();
        assert_eq!(p.reports_to, "The project's manager chat");
        assert_eq!(p.actor, "manager");
        assert_eq!(p.chat_title.as_deref(), Some("QL Slack"));
        assert_eq!(superior_of(&db, "c-mgr").as_deref(), Some("mgr"));
        let kind: String = db.query_row("SELECT created_by_kind FROM org_members WHERE session_id='c-mgr'", [], |r| r.get(0)).unwrap();
        assert_eq!(kind, "session");
    }

    #[test]
    fn the_opener_is_the_default_superior_and_may_promote() {
        let (_d, mut db) = fixture();
        let p = promote_tx(&mut db, "ag", false, "a", &json!({"session": "c-ag", "title": "Helper"})).unwrap().unwrap();
        assert_eq!(p.reports_to, "Ops");
        assert_eq!(p.actor, "agent");
        assert_eq!(superior_of(&db, "c-ag").as_deref(), Some("ag"));
    }

    #[test]
    fn an_agent_may_not_promote_a_chat_it_did_not_open_nor_place_it_outside_its_branch() {
        let (_d, mut db) = fixture();
        let refused = promote_tx(&mut db, "ag", false, "a", &json!({"session": "c-mgr", "title": "X"})).unwrap().unwrap_err();
        assert!(refused.contains("Only the project's manager chat"), "{refused}");
        let outside = promote_tx(&mut db, "ag", false, "a", &json!({"session": "c-ag", "title": "X", "superior": null})).unwrap().unwrap_err();
        assert!(outside.contains("only under yourself"), "{outside}");
        assert!(members::row_optional(&db, "c-ag").unwrap().is_none());
    }

    #[test]
    fn the_assistant_may_promote_any_projects_chat_and_a_chat_nobody_opened_reports_to_the_manager() {
        let (_d, mut db) = fixture();
        let p = promote_tx(&mut db, "asst", true, crate::assistant::sessions::PROJECT, &json!({"session": "c-plain", "title": "Plain role"}))
            .unwrap()
            .unwrap();
        assert_eq!(p.actor, "assistant");
        assert_eq!(superior_of(&db, "c-plain").as_deref(), Some("mgr"));
        let kind: String = db.query_row("SELECT created_by_kind FROM org_members WHERE session_id='c-plain'", [], |r| r.get(0)).unwrap();
        assert_eq!(kind, "assistant");
    }

    #[test]
    fn the_checks_of_post_members_apply() {
        let (_d, mut db) = fixture();
        let other = promote_tx(&mut db, "mgr", false, "a", &json!({"session": "c-b", "title": "X"})).unwrap().unwrap_err();
        assert!(other.contains("another project"), "{other}");
        let again = promote_tx(&mut db, "mgr", false, "a", &json!({"session": "ag", "title": "X"})).unwrap().unwrap_err();
        assert!(again.contains("already an agent"), "{again}");
        let no_title = promote_tx(&mut db, "mgr", false, "a", &json!({"session": "c-mgr"})).unwrap().unwrap_err();
        assert!(no_title.contains("`title` is required"), "{no_title}");
        let icon = promote_tx(&mut db, "mgr", false, "a", &json!({"session": "c-mgr", "title": "X", "icon": "nope"})).unwrap().unwrap_err();
        assert!(icon.contains("`icon` must be one of"), "{icon}");
        let rules = promote_tx(&mut db, "mgr", false, "a", &json!({"session": "c-mgr", "title": "X", "rules": "x".repeat(4097)}))
            .unwrap()
            .unwrap_err();
        assert!(rules.contains("4 KB"), "{rules}");
        let dept = promote_tx(&mut db, "mgr", false, "a", &json!({"session": "c-mgr", "title": "X", "department": "Nope"})).unwrap().unwrap_err();
        assert!(dept.contains("no departments yet"), "{dept}");
    }

    #[test]
    fn nothing_happens_while_the_chart_is_off() {
        let (_d, mut db) = fixture();
        db.execute("UPDATE settings SET value='{\"enabled\":false}' WHERE key='agent_org'", []).unwrap();
        let off = promote_tx(&mut db, "mgr", false, "a", &json!({"session": "c-mgr", "title": "X"})).unwrap().unwrap_err();
        assert_eq!(off, ORG_OFF_MESSAGE);
    }

    #[test]
    fn the_role_note_names_the_role_and_says_where_the_rules_stand() {
        let p = Promoted {
            agent_id: "c".into(),
            provider: "claude".into(),
            project_name: "a".into(),
            project_key: "/p/a".into(),
            title: "Slack manager".into(),
            icon: "hash".into(),
            chat_title: None,
            reports_to: "The project's manager chat".into(),
            department: Some("Ops".into()),
            rules: Some("- Be brief".into()),
            actor: "manager",
            by_chat: "QL a".into(),
        };
        let held = role_note(&p, Some(&Ok(OwnRules::Held)));
        assert!(held.starts_with("PPM: QL a made this chat an agent of the a team.\nTitle: Slack manager\nReports to: The project's manager chat\nDepartment: Ops\n"));
        assert!(held.contains("wait for the user's approval"));
        assert!(role_note(&p, None).contains("rules layer is empty"));
    }
}
