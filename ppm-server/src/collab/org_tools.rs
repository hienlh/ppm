//! `org_rules_propose` and `org_member_update` on `/api/sessions-mcp` (`ppm-sessions`).
//! Exact port of `collab-org-tools.ts`, `collab-org-tool-gate.ts`, `org-agent-cards.ts`.
use super::*;
use crate::{
    mcp_http::text_result,
    org::{
        members::{self, MemberUpdateInput},
        rules::propose::{self, ProposeCaller, ProposeError, ProposeOutcome},
    },
};
use serde::Serialize;
use serde_json::{ser::PrettyFormatter, Serializer, Value};

pub(crate) const ORG_RULES_PROPOSE_TOOL: &str = "org_rules_propose";
pub(crate) const ORG_MEMBER_UPDATE_TOOL: &str = "org_member_update";
pub(crate) use super::org_member_add::ORG_MEMBER_ADD_TOOL;
pub(crate) const ORG_OFF_MESSAGE: &str =
    "The agent org chart is turned off in PPM, so this did nothing. The user turns it on in the tour's new-features step.";

const ORG_DEFAULT_ICON: &str = "bot";

pub(crate) fn is_org_tool(name: &str) -> bool {
    matches!(name, ORG_RULES_PROPOSE_TOOL | ORG_MEMBER_UPDATE_TOOL | ORG_MEMBER_ADD_TOOL)
}

/// Whether an org session tool is offered to `session_id` (`collab-org-tool-gate.ts:orgToolOnFor`).
/// Follows `org::enabled(db)` rather than Settings → Tools.
pub(crate) fn tool_on_for(
    db: &Connection,
    tool: &str,
    session_id: &str,
    is_assistant: bool,
) -> Result<bool, Failure> {
    if !crate::org::enabled(db)? {
        return Ok(false);
    }
    if is_assistant || super::is_assistant_session(db, session_id)? {
        return Ok(matches!(tool, ORG_MEMBER_UPDATE_TOOL | ORG_MEMBER_ADD_TOOL));
    }
    crate::org::is_org_chat(db, session_id)
}

/// Matches JS `JSON.stringify(value, null, 1)` used by `collab-org-tools.ts`.
fn json_1space(value: &Value) -> String {
    let mut buf = Vec::new();
    let formatter = PrettyFormatter::with_indent(b" ");
    let mut ser = Serializer::with_formatter(&mut buf, formatter);
    value
        .serialize(&mut ser)
        .expect("serializing serde_json::Value never fails");
    String::from_utf8(buf).expect("serde_json outputs valid UTF-8")
}

pub(super) fn json_result(value: Value, is_error: bool) -> Value {
    text_result(&json_1space(&value), is_error)
}

pub(super) fn fail(message: &str) -> Value {
    text_result(message, true)
}

pub(crate) async fn call(
    s: Server,
    project: String,
    caller: String,
    tool: &str,
    args: Value,
) -> Result<Value, Failure> {
    if !s.collab_calls.take(&caller) {
        return Ok(fail(
            "At most 30 session tool calls a minute; wait a little before the next.",
        ));
    }
    let Some(_slot) = s.collab_slots.acquire(&caller) else {
        return Ok(fail(
            "At most 3 session tool calls may run at once; wait for one to finish.",
        ));
    };
    let args = if args.is_object() { args } else { json!({}) };
    if tool == ORG_RULES_PROPOSE_TOOL {
        call_rules_propose(s, project, caller, args).await
    } else if tool == ORG_MEMBER_ADD_TOOL {
        super::org_member_add::call(s, project, caller, args).await
    } else {
        call_member_update(s, project, caller, args).await
    }
}

pub(crate) fn propose_answer(o: ProposeOutcome) -> Value {
    match o {
        ProposeOutcome::Applied {
            layer,
            added,
            removed,
            withdrew,
        } => {
            let extra = if withdrew {
                " A change that was waiting for the user on this layer was withdrawn by this one: if its lines are still wanted, propose them again."
            } else {
                ""
            };
            json_result(
                json!({
                    "applied": true,
                    "layer": layer,
                    "added": added.len(),
                    "removed": removed.len(),
                    "note": format!("The change is in force from your next turn. The user was told on a card and can restore an earlier version from the layer's history.{extra}"),
                }),
                false,
            )
        }
        ProposeOutcome::Held {
            card_id, pending_added, pending_removed, pending_lines,
            layer,
            reason,
            lines,
            added,
            removed,
            withdrew,
            ..
        } => {
            let extra = if withdrew {
                " A change that was waiting for the user on this layer was withdrawn by this one: if its lines are still wanted, propose them again."
            } else {
                ""
            };
            let base = match reason {
                "duty" => "The lines in `waiting` order an action, and other chats read this layer as PPM's own rules, so they wait for the user, who got a card. New lines that do not are in force; lines you removed stay until the user decides. Do not propose those lines again while the card waits.",
                "approval_required" => "Nothing of this change is in force: the user asked to approve every rule change an AI makes, and got a card with the whole change. Carry on under the rules you have; do not propose it again while the card waits.",
                "hidden_characters" => "The lines in `waiting` hold characters nobody can see, so they wait for the user, who got a card. Write rules as plain text.",
                _ => "PPM could not check whether the new lines order an action, so they wait for the user, who got a card; lines you removed stay until the user decides. Do not propose them again while the card waits.",
            };
            json_result(
                json!({
                    "applied": !added.is_empty() || !removed.is_empty(),
                    "held": true,
                    "cardId": card_id,
                    "appliedCounts": {"added":added.len(),"removed":removed.len()},
                    "pending": {"added":pending_added,"removed":pending_removed,"lines":pending_lines},
                    "layer": layer,
                    "reason": reason,
                    "waiting": lines,
                    "note": format!("{base}{extra}"),
                }),
                false,
            )
        }
        ProposeOutcome::AlreadyHeld { layer, card_id, pending_added, pending_removed, pending_lines } => json_result(
            json!({
                "applied": false,
                "held": true,
                "cardId": card_id,
                "appliedCounts": {"added":0,"removed":0},
                "pending": {"added":pending_added,"removed":pending_removed,"lines":pending_lines},
                "layer": layer,
                "note": "This very change already waits for the user's decision. Nothing new was sent.",
            }),
            false,
        ),
        ProposeOutcome::Unchanged { layer } => json_result(
            json!({
                "applied": false,
                "layer": layer,
                "note": "That text changes nothing in the layer.",
            }),
            false,
        ),
    }
}

async fn call_rules_propose(
    s: Server,
    project: String,
    caller: String,
    args: Value,
) -> Result<Value, Failure> {
    let org_on = api::db(s.clone(), |db| crate::org::enabled(db)).await?;
    if !org_on {
        return Ok(fail(ORG_OFF_MESSAGE));
    }
    let is_assistant = project == crate::assistant::sessions::PROJECT;
    match Box::pin(propose::propose(
        &s,
        ProposeCaller {
            session_id: caller.clone(),
            is_assistant,
        },
        args,
    ))
    .await
    {
        Ok(outcome) => Ok(propose_answer(outcome)),
        Err(ProposeError::Refusal(msg)) => Ok(fail(&msg)),
        Err(ProposeError::Internal(err)) => {
            plog!(Warn, "org", "", "org_rules_propose from {caller} failed: {err}");
            Ok(fail(
                "The rules could not be changed: PPM hit an error. Nothing was changed; tell the user.",
            ))
        }
    }
}

fn session_title(db: &Connection, canonical_id: &str, raw_id: &str) -> Result<Option<String>, Failure> {
    Ok(db
        .query_row(
            "SELECT title FROM session_titles WHERE session_id IN (?1, ?2) LIMIT 1",
            params![canonical_id, raw_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?)
}

fn name_of(
    db: &Connection,
    session_id: Option<&str>,
    manager_id: Option<&str>,
) -> Result<String, Failure> {
    let Some(sid) = session_id.filter(|s| !s.is_empty()) else {
        return Ok(if manager_id.is_some() {
            "The project's manager chat"
        } else {
            "PPM Assistant"
        }
        .to_owned());
    };
    let id = members::canonical(db, sid)?;
    if manager_id == Some(id.as_str()) {
        return Ok("The project's manager chat".to_owned());
    }
    if super::is_assistant_session(db, &id)? {
        return Ok("PPM Assistant".to_owned());
    }
    if let Some(m) = members::row_optional(db, &id)? {
        if let Some(t) = m["title"].as_str() {
            return Ok(t.to_owned());
        }
    }
    if let Some(t) = session_title(db, &id, sid)? {
        return Ok(t);
    }
    Ok(format!("Session {}", id.chars().take(8).collect::<String>()))
}

pub(super) fn department_arg(
    db: &Connection,
    project_key: &str,
    project_name: &str,
    asked: &Value,
) -> Result<Result<Option<String>, String>, Failure> {
    if asked.is_null() || asked.as_str() == Some("") {
        return Ok(Ok(None));
    }
    let Some(raw) = asked.as_str() else {
        return Ok(Err(
            "`department` must be a department's name, or null for none.".into(),
        ));
    };
    let wanted = propose::es_trim(raw).to_lowercase();
    let all = crate::org::active_departments(db, project_key)?;
    if let Some((id, _)) = all.iter().find(|(_, name)| name.to_lowercase() == wanted) {
        return Ok(Ok(Some(id.clone())));
    }
    if all.is_empty() {
        Ok(Err(format!(
            "{project_name} has no departments yet; the user makes them."
        )))
    } else {
        let names = all
            .iter()
            .map(|(_, n)| n.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        Ok(Err(format!(
            "{project_name} has no department \"{}\". Its departments: {names}.",
            propose::es_trim(raw).chars().take(60).collect::<String>()
        )))
    }
}

/// The agent a call names, checked against who is calling (`orgMemberUpdateTool`'s first half).
struct Target {
    member: Value,
    member_id: String,
    project_key: String,
    project_name: String,
    manager_id: Option<String>,
    by_chat: String,
    archive: bool,
}

enum Updated {
    Refuse(String),
    NoOp,
    Archived(Target),
    Changed(Target, Vec<crate::org::OrgFieldChange>, String),
}

/// The chat that made a change, in words for the note: its agent title, never its chat title (the
/// note reaches Telegram, where a "title" project hides chat titles).
pub(super) fn caller_name(
    db: &Connection,
    caller_canon: &str,
    is_assistant: bool,
    manager_id: Option<&str>,
) -> Result<String, Failure> {
    if is_assistant {
        return Ok("PPM Assistant".to_owned());
    }
    if let Some(m) = members::row_optional(db, caller_canon)? {
        if let Some(t) = m["title"].as_str() {
            return Ok(t.to_owned());
        }
    }
    Ok(if manager_id == Some(caller_canon) {
        "The project's manager chat".to_owned()
    } else {
        "An agent".to_owned()
    })
}

fn target_of(
    db: &Connection,
    caller: &str,
    raw_session: &str,
    args: &Value,
    is_assistant: bool,
) -> Result<Result<Target, String>, Failure> {
    let not_active = || Ok(Err("That chat is not an active agent of a team.".to_owned()));
    let caller_canon = members::canonical(db, caller)?;
    let target_id = members::canonical(db, raw_session)?;
    let Some(member) = members::row_optional(db, &target_id)? else {
        return not_active();
    };
    if !member["archivedAt"].is_null() {
        return not_active();
    }
    let member_id = members::canonical(db, member["sessionId"].as_str().unwrap_or(""))?;
    if args.get("archive").is_some_and(|v| *v != json!(true)) {
        return Ok(Err("`archive` takes only true: to archive the agent.".into()));
    }
    let archive = args.get("archive").is_some();
    if !is_assistant {
        let is_self = member_id == caller_canon;
        if !is_self && !crate::org::oversees(db, &caller_canon, &member_id)? {
            return Ok(Err(
                "You may change only agents that report to you, directly or through others, and your own title and icon."
                    .into(),
            ));
        }
        if is_self
            && (args.get("superior").is_some() || args.get("department").is_some() || archive)
        {
            return Ok(Err(
                "An agent cannot change its own place in the chart or archive itself: ask the agent it reports to, or tell the user."
                    .into(),
            ));
        }
    }
    let project_key = member["projectKey"].as_str().unwrap_or("").to_owned();
    let project_name = crate::org::project_name_for_key(db, &project_key)?;
    let manager_id: Option<String> = db
        .query_row(
            "SELECT session_id FROM manager_chats WHERE project_key=?",
            [&project_key],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .map(|m| members::canonical(db, &m))
        .transpose()?;
    let by_chat = caller_name(db, &caller_canon, is_assistant, manager_id.as_deref())?;
    Ok(Ok(Target { member, member_id, project_key, project_name, manager_id, by_chat, archive }))
}

fn client_message(e: Failure, fallback: &str) -> String {
    if e.0.is_client_error() { e.1 } else { fallback.to_owned() }
}

async fn announce_changed(s: &Server, t: &Target, changes: Vec<crate::org::OrgFieldChange>) {
    crate::org::announce_org_changed(s, &[t.project_name.clone()]);
    crate::org::announce_org_change(
        s,
        crate::org::OrgChange {
            kind: crate::org::OrgChangeKind::AgentChanged,
            project_name: t.project_name.clone(),
            project_key: t.project_key.clone(),
            agent_session_id: t.member_id.clone(),
            agent_provider_id: t.member["providerId"].as_str().map(str::to_owned),
            agent_title: t.member["title"].as_str().unwrap_or("").to_owned(),
            by_chat: t.by_chat.clone(),
            changes,
            rules: None,
            warning: None,
        },
    )
    .await;
}

async fn call_member_update(
    s: Server,
    project: String,
    caller: String,
    args: Value,
) -> Result<Value, Failure> {
    use crate::org::OrgFieldChange;
    let is_assistant = project == crate::assistant::sessions::PROJECT;
    let org_on = api::db(s.clone(), |db| crate::org::enabled(db)).await?;
    if !org_on {
        return Ok(fail(ORG_OFF_MESSAGE));
    }
    let Some(raw_session) = args
        .get("session")
        .and_then(Value::as_str)
        .map(propose::es_trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
    else {
        return Ok(fail("`session` is required: the agent's session id."));
    };

    let done = {
        let caller = caller.clone();
        let args = args.clone();
        api::db(s.clone(), move |db| {
            let target = match target_of(db, &caller, &raw_session, &args, is_assistant)? {
                Ok(t) => t,
                Err(msg) => return Ok(Updated::Refuse(msg)),
            };
            if target.archive {
                if ["title", "icon", "superior", "department"].iter().any(|k| args.get(*k).is_some()) {
                    return Ok(Updated::Refuse(
                        "`archive` goes alone: archive the agent, or change its fields, in separate calls.".into(),
                    ));
                }
                return Ok(match members::lifecycle_tx(db, &target.member_id, "archive") {
                    Ok(_) => Updated::Archived(target),
                    Err(e) => Updated::Refuse(client_message(e, "The agent could not be archived.")),
                });
            }

            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let member = &target.member;
            let mut input = MemberUpdateInput::default();
            let mut any_field = false;
            if let Some(v) = args.get("title") {
                input.title = Some(v.clone());
                any_field = true;
            }
            if let Some(v) = args.get("icon") {
                input.icon = Some(v.clone());
                any_field = true;
            }
            if let Some(v) = args.get("superior") {
                if v.is_null() {
                    input.superior_session_id = Some(None);
                } else if let Some(s) = v.as_str() {
                    let trimmed = propose::es_trim(s);
                    input.superior_session_id = if trimmed.is_empty() {
                        Some(None)
                    } else {
                        Some(Some(members::canonical(&tx, trimmed)?))
                    };
                } else {
                    return Ok(Updated::Refuse("`superior` must be a session id, or null.".into()));
                }
                any_field = true;
            }
            if let Some(v) = args.get("department") {
                match department_arg(&tx, &target.project_key, &target.project_name, v)? {
                    Ok(dept_id) => input.department_id = Some(dept_id),
                    Err(msg) => return Ok(Updated::Refuse(msg)),
                }
                any_field = true;
            }
            if !any_field {
                return Ok(Updated::Refuse(
                    "Give at least one of title, icon, superior or department to change, or archive: true.".into(),
                ));
            }
            let (current, patch) = match members::plan_update(&tx, &target.member_id, &input) {
                Ok(p) => p,
                Err(e) => return Ok(Updated::Refuse(client_message(e, "The agent could not be changed."))),
            };

            let depts = crate::org::active_departments(&tx, &target.project_key)?;
            let dept_name = |dept_id: Option<&str>| -> String {
                match dept_id {
                    None => "none".to_owned(),
                    Some(id) => depts
                        .iter()
                        .find(|(did, _)| did == id)
                        .map(|(_, n)| n.clone())
                        .unwrap_or_else(|| "a department".to_owned()),
                }
            };
            let member_title = member["title"].as_str().unwrap_or("");
            let member_icon = member["icon"].as_str().unwrap_or("");
            let member_sup = match member["superiorSessionId"].as_str() {
                Some(s) => Some(members::canonical(&tx, s)?),
                None => None,
            };
            let member_dept = member["departmentId"].as_str();

            let mut changes = Vec::new();
            if let Some(ref next_title) = patch.title {
                if next_title != member_title {
                    changes.push(OrgFieldChange { label: "Title", from: Some(member_title.to_owned()), to: next_title.clone() });
                }
            }
            if let Some(ref next_icon) = patch.icon {
                if next_icon != member_icon {
                    let from = if member_icon.is_empty() { ORG_DEFAULT_ICON } else { member_icon };
                    changes.push(OrgFieldChange { label: "Icon", from: Some(from.to_owned()), to: next_icon.clone() });
                }
            }
            if let Some(ref next_sup_opt) = patch.superior_session_id {
                let next_sup = match next_sup_opt.as_deref() {
                    Some(s) => Some(members::canonical(&tx, s)?),
                    None => None,
                };
                if next_sup != member_sup {
                    changes.push(OrgFieldChange {
                        label: "Reports to",
                        from: Some(name_of(&tx, member_sup.as_deref(), target.manager_id.as_deref())?),
                        to: name_of(&tx, next_sup.as_deref(), target.manager_id.as_deref())?,
                    });
                }
            }
            if let Some(ref next_dept) = patch.department_id {
                if next_dept.as_deref() != member_dept {
                    changes.push(OrgFieldChange {
                        label: "Department",
                        from: Some(dept_name(member_dept)),
                        to: dept_name(next_dept.as_deref()),
                    });
                }
            }
            if changes.is_empty() {
                return Ok(Updated::NoOp);
            }
            let stored_sid = current["sessionId"].as_str().unwrap_or(&target.member_id).to_owned();
            members::apply_patch_in_tx(&tx, &stored_sid, &patch)?;
            tx.commit()?;
            let final_title = patch.title.clone().unwrap_or_else(|| member_title.to_owned());
            Ok(Updated::Changed(target, changes, final_title))
        })
        .await?
    };

    let (target, changes, final_title) = match done {
        Updated::Refuse(msg) => return Ok(fail(&msg)),
        Updated::NoOp => {
            return Ok(json_result(
                json!({"updated": false, "note": "The agent already has exactly that; nothing to change."}),
                false,
            ))
        }
        Updated::Archived(target) => {
            let changes = vec![OrgFieldChange {
                label: "Status",
                from: Some("Active".into()),
                to: "Archived (restore it on the chart; those who reported to it stay with its superior)".into(),
            }];
            let title = target.member["title"].as_str().unwrap_or("").to_owned();
            announce_changed(&s, &target, changes).await;
            return Ok(json_result(
                json!({
                    "updated": true,
                    "agent": {"session": target.member_id, "title": title, "changed": ["Archived"]},
                    "note": "The agent is archived: off the active team, its chat kept. Those who reported to it now report to its superior. The user was told and can restore it on the chart.",
                }),
                false,
            ));
        }
        Updated::Changed(target, changes, final_title) => (target, changes, final_title),
    };
    let labels: Vec<&str> = changes.iter().map(|c| c.label).collect();
    let answer = json!({
        "updated": true,
        "agent": {"session": target.member_id, "title": final_title, "changed": labels},
        "note": "The chart now shows the change. The user was told on a card and can change it back on the chart.",
    });
    announce_changed(&s, &target, changes).await;
    Ok(json_result(answer, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_1space_matches_js_stringify_indent_1() {
        let s = json_1space(&json!({"updated": false, "note": "ok"}));
        assert_eq!(s, "{\n \"updated\": false,\n \"note\": \"ok\"\n}");
    }

    #[test]
    fn tool_on_for_follows_org_switch_and_roles() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        db.execute(
            "INSERT INTO projects(path,name,sort_order) VALUES('/p/a','a',0)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES('/p/a','/p/a','mgr-1','claude','user',1)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO org_members(session_id,provider_id,project_key,title,icon,superior_session_id,department_id,created_by_kind,created_by_session,created_at,updated_at,archived_at)
             VALUES('ag-1','claude','/p/a','Dev','bot',NULL,NULL,'user',NULL,1,1,NULL)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO assistant_sessions(id,provider,title,created) VALUES('asst-1','claude','Assistant','2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();

        // Org OFF -> all false.
        assert!(!tool_on_for(&db, ORG_MEMBER_UPDATE_TOOL, "mgr-1", false).unwrap());
        assert!(!tool_on_for(&db, ORG_RULES_PROPOSE_TOOL, "mgr-1", false).unwrap());
        assert!(!tool_on_for(&db, ORG_MEMBER_UPDATE_TOOL, "asst-1", true).unwrap());

        // Turn org ON.
        db.execute(
            "INSERT INTO settings(key,value) VALUES('agent_org','{\"enabled\":true}')
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [],
        )
        .unwrap();

        // Ordinary chat -> neither tool.
        assert!(!tool_on_for(&db, ORG_MEMBER_UPDATE_TOOL, "ord-1", false).unwrap());
        assert!(!tool_on_for(&db, ORG_RULES_PROPOSE_TOOL, "ord-1", false).unwrap());

        // Assistant -> org_member_update and org_member_add, never org_rules_propose.
        assert!(tool_on_for(&db, ORG_MEMBER_UPDATE_TOOL, "asst-1", true).unwrap());
        assert!(tool_on_for(&db, ORG_MEMBER_ADD_TOOL, "asst-1", true).unwrap());
        assert!(tool_on_for(&db, ORG_MEMBER_ADD_TOOL, "mgr-1", false).unwrap());
        assert!(!tool_on_for(&db, ORG_MEMBER_ADD_TOOL, "ord-1", false).unwrap());
        assert!(!tool_on_for(&db, ORG_RULES_PROPOSE_TOOL, "asst-1", true).unwrap());

        // Manager and active agent -> both tools.
        assert!(tool_on_for(&db, ORG_MEMBER_UPDATE_TOOL, "mgr-1", false).unwrap());
        assert!(tool_on_for(&db, ORG_RULES_PROPOSE_TOOL, "mgr-1", false).unwrap());
        assert!(tool_on_for(&db, ORG_MEMBER_UPDATE_TOOL, "ag-1", false).unwrap());
        assert!(tool_on_for(&db, ORG_RULES_PROPOSE_TOOL, "ag-1", false).unwrap());

        // Org card is never remembered and never auto-approved in Full mode.
        assert!(crate::chat::remembered_approvals::approval_pattern_for(
            &crate::chat::remembered_approvals::ApprovalRequestShape {
                tool: "ppm:session_collab",
                input: &json!({"kind": "org", "action": "update_member"}),
                project_path: "/p/a",
                hard_limits: &[],
            }
        )
        .is_none());
    }
}
