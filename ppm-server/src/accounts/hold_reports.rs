//! Delay background notifications while a person is looking at the held chat.
use crate::{api, Server};
use rusqlite::OptionalExtension;
use std::{collections::HashMap, sync::{LazyLock, Mutex, atomic::{AtomicU64, Ordering}}, time::{Duration, Instant}};

struct Hold { generation: u64, since: Instant, published: bool }
static HOLDS: LazyLock<Mutex<HashMap<String, Hold>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT: AtomicU64 = AtomicU64::new(1);
const GRACE: Duration = Duration::from_secs(300);

pub(super) fn current(session: &str, generation: u64) -> bool {
    HOLDS.lock().unwrap().get(session).is_some_and(|h|h.generation==generation)
}
pub(super) fn clear(session: &str) { HOLDS.lock().unwrap().remove(session); }
fn eligible(watching: bool, unattended: bool, age: Duration) -> bool {
    !watching && (unattended || age >= GRACE)
}
async fn publish(s: &Server, project: &str, session: &str, message: &str, subtype: &'static str, generation: u64) -> Result<bool, api::Failure> {
    let age={let holds=HOLDS.lock().unwrap();
        let Some(h)=holds.get(session).filter(|h|h.generation==generation) else {return Ok(true)};
        if h.published {return Ok(true)} h.since.elapsed()};
    if age >= Duration::from_secs(24*60*60) {clear(session);return Ok(true)}
    let sid=session.to_owned();
    let unattended=api::db(s.clone(),move|db| {
        Ok(db.query_row("SELECT 1 WHERE EXISTS(SELECT 1 FROM chat_spawns WHERE child=?1) OR EXISTS(SELECT 1 FROM schedule_runs WHERE session_id=?1 OR rotated_to_session_id=?1) OR EXISTS(SELECT 1 FROM assistant_sessions WHERE id=?1)",[sid],|_|Ok(())).optional()?.is_some())
    }).await?;
    if !eligible(s.devices.watching(&s.chats.canonical_of(session)),unattended,age) {return Ok(false)}
    super::session_status::write_card(s,project,session,message,subtype,generation).await?;
    if let Some(h)=HOLDS.lock().unwrap().get_mut(session).filter(|h|h.generation==generation) {h.published=true;}
    Ok(true)
}

pub(crate) async fn waiting(s: &Server, project: &str, session: &str, message: &str, subtype: &'static str) -> Result<(), api::Failure> {
    let generation={let mut holds=HOLDS.lock().unwrap();
        if holds.contains_key(session) {return Ok(())}
        let generation=NEXT.fetch_add(1,Ordering::Relaxed);
        holds.insert(session.to_owned(),Hold{generation,since:Instant::now(),published:false});generation};
    let result=publish(s,project,session,message,subtype,generation).await;
    if !matches!(result,Ok(true)) {
        let (s,project,session,message)=(s.clone(),project.to_owned(),session.to_owned(),message.to_owned());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(30)).await;
                if !current(&session,generation) {break}
                match publish(&s,&project,&session,&message,subtype,generation).await {
                    Ok(true)=>break,
                    Ok(false)=>{},
                    Err(e)=>log_warn!("chat","session={} hold report failed: {}",session,e.1),
                }
            }
        });
    }
    result.map(|_|())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn account_hold_report_policy_respects_viewers_and_grace() {
        for unattended in [false,true] {
            assert!(!eligible(true,unattended,Duration::ZERO));
            assert!(!eligible(true,unattended,GRACE));
        }
        assert!(eligible(false,true,Duration::ZERO));
        assert!(!eligible(false,false,GRACE-Duration::from_millis(1)));
        assert!(eligible(false,false,GRACE));
    }
    #[tokio::test]
    async fn account_hold_report_visible_chat_waits_until_unwatched_and_old() {
        use crate::assistant::requesting_device::{Client,Socket};
        struct Browser;
        impl Socket for Browser {fn send(&self,_: &str)->bool {true}}
        let dir=tempfile::tempdir().unwrap();let server=crate::test_server(dir.path());
        let sid={let db=server._db_anchor.lock().unwrap();
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)",[dir.path().to_string_lossy().as_ref()]).unwrap();
            crate::chat::sessions::insert_session(&db,"demo","test",false).unwrap().0};
        server.devices.connect(&sid,Client{id:1,client_id:Some("browser-tab".into()),non_viewer:false,socket:std::sync::Arc::new(Browser)});
        waiting(&server,"demo",&sid,"Startup timed out. Send now resumes.","error_startup_timeout").await.unwrap();
        let count=|| {let db=server._db_anchor.lock().unwrap();db.query_row("SELECT count(*) FROM assistant_cards WHERE session_id=?1",[&sid],|r|r.get::<_,i64>(0)).unwrap()};
        assert_eq!(count(),0);
        let generation={let mut holds=HOLDS.lock().unwrap();let h=holds.get_mut(&sid).unwrap();h.since=Instant::now()-GRACE;h.generation};
        assert!(!publish(&server,"demo",&sid,"held","error_startup_timeout",generation).await.unwrap());
        assert_eq!(count(),0);
        server.devices.disconnect(&sid,1);
        assert!(publish(&server,"demo",&sid,"held","error_startup_timeout",generation).await.unwrap());
        assert_eq!(count(),1);
        super::super::session_status::resumed(server.clone(),sid.clone()).await;
        assert!(!current(&sid,generation));
        // An old timer cannot recreate an incident after resume.
        assert!(publish(&server,"demo",&sid,"stale","error_startup_timeout",generation).await.unwrap());
        assert_eq!(count(),1);
    }

}
