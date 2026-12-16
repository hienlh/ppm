//! Operational account facts only: no credentials or conversation content.
use crate::{api, Server};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};

pub(crate) fn read(db: &Connection, session: &str, provider: &str) -> Result<Value, api::Failure> {
    let id: Option<String> = db.query_row(
        "SELECT account FROM managed_session_accounts WHERE provider=?1 AND session=COALESCE((SELECT id FROM codex_sessions WHERE thread_id=?2),?2)",
        rusqlite::params![provider, session], |r| r.get(0)).optional()?;
    let account = id.as_deref().map(|id| super::store::account(db, provider, id)).transpose()?.flatten();
    let stop: Option<String> = db.query_row(
        "SELECT stop FROM chat_turn_stops WHERE id=COALESCE((SELECT id FROM codex_sessions WHERE thread_id=?1),?1)",
        [session], |r| r.get(0)).optional()?;
    Ok(json!({"account":account.map(|a| json!({"id":a["id"],"label":super::usage_caps::label_of(&a),
        "status":a["status"],"capState":super::usage_caps::state_for(db,provider,&a,chrono::Utc::now().timestamp_millis())})),
        "turnStop":stop.and_then(|s|serde_json::from_str::<Value>(&s).ok())}))
}

/// One waiting report per incident, guarded against a concurrent resume.
pub(super) async fn write_card(s: &Server, project: &str, session: &str, message: &str, subtype: &'static str, incident: u64) -> Result<(), api::Failure> {
    let (project, session, message) = (project.to_owned(), session.to_owned(), message.to_owned());
    let card = api::db(s.clone(), move |db| {
        let path: Option<String> = db.query_row("SELECT path FROM projects WHERE name=?", [&project], |r|r.get(0)).optional()?;
        let Some(path) = path else { return Ok(None) };
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !super::hold_reports::current(&session, incident) { return Ok(None); }
        let existing: Option<String> = tx.query_row("SELECT id FROM assistant_cards WHERE session_id=? AND status='open' AND json_extract(payload_json,'$.chatHold')=1 LIMIT 1", [&session], |r|r.get(0)).optional()?;
        let id = existing.unwrap_or_else(||uuid::Uuid::new_v4().to_string());
        let now = chrono::Utc::now().timestamp_millis();
        let title = message.lines().next().unwrap_or("Chat waiting for an account");
        let payload = json!({"chatHold":true,"accountHold":subtype==super::usage_caps::STOP_SUBTYPE,"holdReason":subtype,"projectName":project,"chat":{"title":"Chat waiting to start"}});
        tx.execute("INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,wake,created_at,updated_at) VALUES(?1,'failed',?2,?3,?4,?5,?6,'open','none',?7,?7) ON CONFLICT(id) DO UPDATE SET title=excluded.title,body=excluded.body,payload_json=excluded.payload_json,updated_at=excluded.updated_at",
            rusqlite::params![id,path,session,title,message,payload.to_string(),now])?;
        let card=crate::assistant::card_store::read(&tx,&id)?;
        tx.commit()?;
        Ok(card)
    }).await?;
    if let Some(card)=card { crate::assistant::card_store::announce(s,&card,true,"changed").await; }
    Ok(())
}

/// A real provider turn started: the prior hold is no longer waiting on the user.
pub(crate) async fn resumed(s: Server, session: String) {
    let changed=api::db(s.clone(),move|db| {
        // Timer writes check their generation under the same write lock. Whichever
        // transaction wins first, this resume resolves all of the prior incident.
        let tx=db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::hold_reports::clear(&session);
        let ids={let mut q=tx.prepare("SELECT id FROM assistant_cards WHERE session_id=?1 AND status='open' AND json_extract(payload_json,'$.chatHold')=1")?;
            let ids=q.query_map([session],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;ids};
        let mut cards=Vec::new();
        for id in ids {
            let moved=crate::assistant::card_store::cas_in(&tx,&id,"open","resolved",Some(&json!({"reason":"chat_resumed"})),chrono::Utc::now().timestamp_millis())?;
            if moved.ok { if let Some(card)=moved.card { cards.push(card); } }
        }
        tx.commit()?;
        Ok(cards)
    }).await.unwrap_or_default();
    for card in changed { crate::assistant::card_store::announce(&s,&card,true,"changed").await; }
}

pub(crate) use super::hold_reports::waiting;

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn account_hold_report_is_deduplicated_then_resolved_without_exposing_credentials() {
        let dir=tempfile::tempdir().unwrap();let server=crate::test_server(dir.path());
        let sid={let db=server._db_anchor.lock().unwrap();
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)",[dir.path().to_string_lossy().as_ref()]).unwrap();
            crate::chat::sessions::insert_session(&db,"demo","test",false).unwrap().0};
        super::super::seed_claude_account(&server,"jim","sk-ant-oat-test-secret");
        {let db=server._db_anchor.lock().unwrap();super::super::bind(&db,&sid,"claude","jim").unwrap();
            let view=read(&db,&sid,"claude").unwrap().to_string();
            assert!(!view.contains("sk-ant") && !view.contains("accessToken"));}
        {let db=server._db_anchor.lock().unwrap();db.execute("INSERT INTO chat_spawns(child,parent) VALUES(?1,'manager')",[&sid]).unwrap();}
        for _ in 0..2 {waiting(&server,"demo",&sid,"Every Claude account is at its usage cap.",super::super::usage_caps::STOP_SUBTYPE).await.unwrap();}
        let count=|| {let db=server._db_anchor.lock().unwrap();db.query_row("SELECT count(*) FROM assistant_cards WHERE status='open'",[],|r|r.get::<_,i64>(0)).unwrap()};
        assert_eq!(count(),1);
        let refreshed=chrono::Utc::now().timestamp_millis()+10;
        {let db=server._db_anchor.lock().unwrap();db.execute("UPDATE assistant_cards SET updated_at=?1 WHERE session_id=?2",rusqlite::params![refreshed,sid]).unwrap();}
        resumed(server.clone(),sid.clone()).await;
        assert_eq!(count(),0,"a timer committed before resume is resolved regardless of its timestamp");
        resumed(server.clone(),sid.clone()).await;
        assert_eq!(count(),0);
        waiting(&server,"demo",&sid,"Claude did not report a process start.","error_startup_timeout").await.unwrap();
        let db=server._db_anchor.lock().unwrap();
        let payload:String=db.query_row("SELECT payload_json FROM assistant_cards WHERE status='open'",[],|r|r.get(0)).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&payload).unwrap()["accountHold"],false);
    }
}
