pub(crate) mod change_cards;
pub(crate) mod guard;
pub(crate) mod learned;
pub(crate) mod own_rules;
pub(crate) mod propose;
pub(crate) mod assistant_log;
pub(crate) mod rekey;
pub(crate) mod review;
pub(super) mod write;
mod managed_file;
pub(crate) mod merged;
pub(super) mod sentinels;
pub(super) mod diff;
/// The hidden-character check the lesson lint shares (ppm/154).
pub(crate) use diff::has_hidden_char;
mod layer;
mod subjects;
mod identity;
#[cfg(test)]
mod identity_tests;
#[cfg(test)]
mod migrated_proposal_tests;
#[cfg(test)]
mod assistant_proposal_tests;
use super::*;

pub(crate) fn manager_rules_view(db:&Connection,key:&str)->Result<Value,Failure>{
    let sql="SELECT approved,accepted,proposed,pending_hash,approved_at FROM org_rules
             WHERE ?2 AND scope_kind='project' AND scope_id=?1 AND EXISTS(SELECT 1 FROM manager_chats WHERE project_key=?1)
             UNION ALL SELECT rules_approved,rules_accepted,rules_proposed,rules_pending_hash,rules_approved_at
             FROM manager_chats WHERE project_key=?1 LIMIT 1";
    let (approved,accepted,proposed,hash,at)=db.query_row(sql,params![key,enabled(db)?],|r|Ok((
        r.get::<_,Option<String>>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,Option<String>>(2)?,
        r.get::<_,Option<String>>(3)?,r.get::<_,Option<i64>>(4)?))).optional()?.ok_or_else(||missing("That project has no manager chat"))?;
    let (added,_,under)=approved.as_deref().zip(accepted.as_deref()).map(|(a,b)|diff::annotated(a,b)).unwrap_or_default();
    let proposed_diff=proposed.as_deref().map(|text|{
        let (added,removed)=diff::changes(accepted.as_deref().or(approved.as_deref()).unwrap_or(""),text);
        json!({"added":added,"removed":removed})
    });
    Ok(json!({"approved":approved,"accepted":accepted,"proposed":proposed,"pendingHash":hash,"approvedAt":at,
        "addedSince":added,"addedSinceUnder":under,"proposedDiff":proposed_diff}))
}

pub(super) fn checked_id(db: &Connection, kind: &str, id: &str) -> Result<String, Failure> {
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
            let agent = subjects::is_org_chat(db, id)?;
            if agent || (kind=="reports" && crate::collab::is_assistant_session(db, id)?) {
                return identity::layer_id(db, kind, id);
            }
            return Err(missing(if kind=="self" {"Only an agent or a manager chat has rules of its own"} else {"Only an agent, a manager or the PPM Assistant holds rules for those who report to it"}));
        }
    };
    db.query_row(query, [id], |r| r.get(0))
        .optional()?
        .ok_or_else(|| missing(error))
}

pub(in crate::org) fn child_project_key(db: &Connection, session_id: &str) -> Result<Option<String>, Failure> {
    Ok(subjects::subject_of(db, session_id)?.filter(|s| s.kind == subjects::SubjectKind::Child).map(|s| s.project_key))
}

pub(in crate::org) fn is_org_chat(db: &Connection, session_id: &str) -> Result<bool, Failure> {
    subjects::is_org_chat(db, session_id)
}

pub(in crate::org) fn oversees(
    db: &Connection,
    caller: &str,
    target: &str,
) -> Result<bool, Failure> {
    subjects::oversees(db, caller, target)
}

pub(super) async fn history(
    State(s): State<Server>,
    Query(q): Query<HashMap<String, String>>,
) -> Reply {
    api::db(s, move |db| {
        require(db)?;
        let kind = q.get("kind").map(String::as_str).unwrap_or("");
        let id = checked_id(db, kind, q.get("id").map(String::as_str).unwrap_or(""))?;
        Ok(api::ok(json!({"history":history_rows(db,kind,&id)?})))
    })
    .await
}

fn history_rows(db: &Connection, kind: &str, id: &str) -> Result<Vec<Value>, Failure> {
    let owned = identity::layer_id(db, kind, id)?;
    let id = owned.as_str();
    let mut stmt=db.prepare("SELECT id,text,change,actor,at FROM org_rules_history WHERE scope_kind=? AND scope_id=? ORDER BY at DESC,id DESC LIMIT 100")?;
    let entries=stmt.query_map(params![kind,id],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"scope":{"kind":kind,"id":id},"text":r.get::<_,String>(1)?,"change":r.get::<_,String>(2)?,"actor":r.get::<_,String>(3)?,"at":r.get::<_,i64>(4)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(entries)
}

pub(super) async fn detail(
    State(s): State<Server>,
    Query(q): Query<HashMap<String, String>>,
) -> Reply {
    api::db(s,move|db|{
        require(db)?;
        let kind=q.get("kind").map(String::as_str).unwrap_or("");
        let id=checked_id(db,kind,q.get("id").map(String::as_str).unwrap_or(""))?;
        let all=subjects::agents(db)?;
        let assistant=crate::assistant::sessions::main_id(db)?;
        let mut names=Vec::new();
        let mut children=0;
        for agent in &all {
            let receives=|child| -> Result<bool, Failure> {
                for (k, i) in subjects::scopes(agent,&all,assistant.as_deref(),child) {
                    if k == kind && identity::same_scope(db, kind, &i, &id)? { return Ok(true); }
                }
                Ok(false)
            };
            if receives(false)?{names.push(layer::chat_label(db,&agent.id)?);}
            if receives(true)?{
                let project=project_name(db,&agent.key)?;
                if let Some(original)=crate::collab::original(db,&project,&agent.id)?{
                    children+=crate::collab::children(db,&project,&original)?.iter().filter(|(_,i)|!all.iter().any(|a| &a.id==i)).count();
                }
            }
        }
        Ok(api::ok(json!({"detail":{"layer":layer::view(db,kind,&id)?,"history":history_rows(db,kind,&id)?,"receivers":{"agents":names.len(),"childChats":children,"names":names}}})))
    }).await
}
