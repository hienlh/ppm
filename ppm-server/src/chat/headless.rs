use super::socket;
use crate::{api, storage, Server};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

// Count a turn before handing it to the actor, including while it waits in the queue.
#[derive(Clone, Default)]
pub struct Reservations(Arc<Mutex<HashMap<String, HashMap<String, usize>>>>);
impl Reservations {
    fn reserve(&self, owner: &str, session: &str) -> storage::Result<()> {
        let mut owners = self.0.lock().unwrap();
        let sessions = owners.entry(owner.to_owned()).or_default();
        if sessions.len() >= 4 && !sessions.contains_key(session) {
            return Err("TOO_MANY_HEADLESS_TURNS".into());
        }
        let count = sessions.entry(session.to_owned()).or_default();
        if *count >= 2 {
            return Err("BUSY_QUEUED".into());
        }
        *count += 1;
        Ok(())
    }
    pub fn release(&self, owner: &str, session: &str) {
        let mut owners = self.0.lock().unwrap();
        if let Some(sessions) = owners.get_mut(owner) {
            if let Some(count) = sessions.get_mut(session) {
                *count -= 1;
                if *count == 0 {
                    sessions.remove(session);
                }
            }
            if sessions.is_empty() {
                owners.remove(owner);
            }
        }
    }
}
pub async fn send(s: Server, p: &Value) -> storage::Result<Value> {
    let owner = p["extensionId"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or("extensionId is required")?
        .to_owned();
    let session = p["sessionId"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or("sessionId is required")?
        .to_owned();
    let text = p["content"].as_str().ok_or("content is required")?;
    if text.trim().is_empty() && !p["images"].as_array().is_some_and(|imgs| !imgs.is_empty()) {
        return Err("content is required".into());
    }
    if text.encode_utf16().count() > 1_000_000 {
        return Err("content too large (max 1000000 chars)".into());
    }
    if p.get("timeoutMs")
        .is_some_and(|n| !n.as_u64().is_some_and(|n| (1000..=86_400_000).contains(&n)))
    {
        return Err("timeoutMs must be an integer between 1000 and 86400000".into());
    }
    if p.get("permissionMode").is_some_and(|v| {
        !matches!(
            v.as_str(),
            Some("default" | "plan" | "acceptEdits" | "bypassPermissions")
        )
    }) {
        return Err("Invalid permission mode".into());
    }
    if let Some(images) = p.get("images") {
        let images = images.as_array().ok_or("images must be an array")?;
        if images.len() > 5 {
            return Err("Max 5 images per message".into());
        }
        for image in images {
            let data = image["data"]
                .as_str()
                .ok_or("Each image needs data and mediaType")?;
            let mime = image["mediaType"]
                .as_str()
                .ok_or("Each image needs data and mediaType")?;
            if data.len() > 7_000_000 {
                return Err("Image too large (max 5MB)".into());
            }
            if !matches!(
                mime,
                "image/png" | "image/jpeg" | "image/gif" | "image/webp"
            ) {
                return Err(format!("Unsupported image type: {mime}").into());
            }
        }
    }
    let id = session.clone();
    let caller = owner.clone();
    let (id,project,codex)=api::db(s.clone(),move|db|{
        let row=db.query_row("SELECT s.id,s.project,c.id IS NOT NULL,e.owner FROM chat_sessions s LEFT JOIN codex_sessions c ON c.id=s.id LEFT JOIN extension_sessions e ON e.id=s.id AND NOT e.closed WHERE s.id=?1 OR c.thread_id=?1",[id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,bool>(2)?,r.get::<_,Option<String>>(3)?))).optional()?.ok_or(api::bad("Session not found"))?;
        if row.3.as_deref()!=Some(&caller) || row.1=="__assistant__" {return Err(api::bad("Session was not created by this extension"));}
        Ok((row.0,row.1,row.2))
    }).await.map_err(|e|e.1)?;
    let handle = socket::open(s.clone(), project, id.clone(), codex)
        .await
        .map_err(|e| e.1)?;
    let mut msg = json!({"type":"message","content":text,"_extension":owner,"clientMessageId":uuid::Uuid::new_v4().to_string()});
    for key in [
        "model",
        "effort",
        "thinking",
        "images",
        "timeoutMs",
        "permissionMode",
    ] {
        if let Some(v) = p.get(key) {
            msg[key] = v.clone();
        }
    }
    s.headless.reserve(&owner, &id)?;
    let queued = match handle.submit(msg) {
        Ok(q) => q,
        Err(e) => {
            s.headless.release(&owner, &id);
            return Err(e);
        }
    };
    Ok(json!({"sessionId":session,"queued":queued}))
}
