use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::mpsc::Sender;

struct Browser {
    id: String,
    seen: Instant,
    output: Sender<Value>,
}
#[derive(Clone, Default)]
pub struct Recent(Arc<Mutex<HashMap<String, Browser>>>);
impl Recent {
    pub fn remember(&self, owner: &str, id: &str, output: &Sender<Value>) {
        let mut map = self.0.lock().unwrap();
        map.retain(|_, b| b.seen.elapsed() <= Duration::from_secs(10) && !b.output.is_closed());
        map.insert(
            owner.into(),
            Browser {
                id: id.into(),
                seen: Instant::now(),
                output: output.clone(),
            },
        );
    }
    pub fn disconnect(&self, id: &str) {
        self.0.lock().unwrap().retain(|_, b| b.id != id);
    }
    pub fn open(
        &self,
        owner: &str,
        project: &str,
        id: &str,
        provider: &str,
        title: &str,
        placement: &Value,
    ) -> bool {
        let map = self.0.lock().unwrap();
        let Some(browser) = map
            .get(owner)
            .filter(|b| b.seen.elapsed() <= Duration::from_secs(10))
        else {
            return false;
        };
        let mut event = json!({"type":"tab:open","tabType":"chat","title":title,"projectId":project,"closable":true,"clientId":browser.id,"metadata":{"projectName":project,"sessionId":id,"providerId":provider}});
        if placement["preferWindow"] == true {
            event["placement"] = json!({"preferWindow":true});
            if let Some(panel) = placement["besidePanelId"].as_str().filter(|p| {
                !p.is_empty() && p.len() <= 256 && p.bytes().all(|b| b.is_ascii_graphic())
            }) {
                event["placement"]["besidePanelId"] = json!(panel);
            }
        }
        browser.output.try_send(event).is_ok()
    }
}

struct Session {
    id: String,
    project: String,
    path: String,
    provider: &'static str,
    provider_session: String,
    owner: Option<String>,
    title: String,
}
pub(super) fn request(
    db: &rusqlite::Connection,
    ctx: &super::notify::Context,
    method: &str,
    request: &Value,
) -> crate::storage::Result<Value> {
    use rusqlite::OptionalExtension;
    let id = request["sessionId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("sessionId is required")?;
    let owner = request["extensionId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("extensionId is required")?;
    let session=db.query_row("SELECT s.id,s.project,p.path,coalesce(c.thread_id,s.id),e.owner,s.title
        FROM chat_sessions s JOIN projects p ON p.name=s.project
        LEFT JOIN codex_sessions c ON s.id=c.id LEFT JOIN extension_sessions e ON s.id=e.id
        WHERE s.id=?1 OR c.thread_id=?1",[id],|r|Ok(Session{
            id:r.get(0)?,project:r.get(1)?,path:r.get(2)?,provider:"claude",provider_session:r.get(3)?,owner:r.get(4)?,title:r.get(5)?
        })).optional()?.ok_or("Session not found")?;
    let session=Session{provider:crate::basic::sessions::row_provider(db,&session.id),..session};
    let server = ctx.server.upgrade().ok_or("Server stopped")?;
    if method == "chat:openTab" {
        let opened = server.extension_browser.open(
            owner,
            &session.project,
            &session.provider_session,
            session.provider,
            if session.title.is_empty() {
                "Chat"
            } else {
                &session.title
            },
            &request["placement"],
        );
        return Ok(json!({"opened":opened}));
    }
    if session.owner.as_deref() != Some(owner) {
        return Err("Session was not created by this extension".into());
    }
    if method == "chat:cancel" {
        server.chats.cancel(&session.project,&session.id)?;
        return Ok(json!({"cancelled":true}));
    }
    if method == "chat:state" {
        return Ok(server.chats.phase(&session.project, &session.id));
    }
    crate::chat::history::last_assistant(
        &server,
        &session.path,
        &session.provider_session,
        session.provider,
    )
    .map_err(|e| e.1.into())
}
