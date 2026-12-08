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
    pub(crate) fn reserve(&self, owner: &str, session: &str) -> storage::Result<()> {
        self.reserve_up_to(owner, session, 2)
    }
    /// `per_session` is how many of one caller's messages may wait in one chat, running turn included.
    pub(crate) fn reserve_up_to(&self, owner: &str, session: &str, per_session: usize) -> storage::Result<()> {
        let mut owners = self.0.lock().unwrap();
        let sessions = owners.entry(owner.to_owned()).or_default();
        if sessions.len() >= 4 && !sessions.contains_key(session) {
            return Err("TOO_MANY_HEADLESS_TURNS".into());
        }
        let count = sessions.entry(session.to_owned()).or_default();
        if *count >= per_session {
            return Err("BUSY_QUEUED".into());
        }
        *count += 1;
        Ok(())
    }
    /// A place `reserve` already took, given back once: when the holder lets it go or is dropped.
    pub(crate) fn held(&self, owner: &str, session: &str) -> Held {
        Held(self.clone(), owner.to_owned(), session.to_owned())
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
pub(crate) struct Held(Reservations, String, String);
impl Drop for Held {
    fn drop(&mut self) {
        self.0.release(&self.1, &self.2);
    }
}
/// TS `deliverMessage` → `encodeMessageBlocks` for a message no browser sent: the text has every block marker broken, and a
/// reply (checked against this chat by the caller) is written as its last block and kept as `validateReply` gives it.
fn encode_blocks(msg: &mut Value) {
    use crate::assistant::provenance::{encode_reply, reply_json, validate_reply};
    let mut text = crate::assistant::report_tools::neutralize_block_markers(msg["content"].as_str().unwrap_or(""));
    if let Some(reply) = msg.get("replyTo").and_then(validate_reply) {
        text = encode_reply(&text, &reply);
        msg["replyTo"] = reply_json(&reply);
    }
    msg["content"] = json!(text);
    msg["_blocksEncoded"] = json!(true);
}

/// The REST door's turn: the caller is the shared `rest` bucket, and a refusal carries the status the route answers with.
pub(crate) async fn send_rest(s: Server, project: String, id: String, provider: &str, mut msg: Value) -> Result<bool, api::Failure> {
    use axum::http::StatusCode;
    const OWNER: &str = "rest";
    let handle = socket::open(s.clone(), project, id.clone(), provider).await?;
    encode_blocks(&mut msg);
    msg["type"] = json!("message");
    msg["_extension"] = json!(OWNER);
    if msg["notifyOnDone"] == true {
        msg["_notifyOnDone"] = json!(true);
    }
    msg["clientMessageId"] = json!(uuid::Uuid::new_v4().to_string());
    // The reference counts a REST turn only until it is delivered, so messages queued behind a running turn do not use up the place.
    if let Err(e) = s.headless.reserve_up_to(OWNER, &id, 50) {
        let text = e.to_string();
        let status = if text == "TOO_MANY_HEADLESS_TURNS" { StatusCode::TOO_MANY_REQUESTS } else { StatusCode::CONFLICT };
        return Err(api::Failure(status, text));
    }
    let admitted: Result<bool, api::Failure> = async {
        prepare_picks(&s, &id, provider, &mut msg).await?;
        handle.submit_admitted(msg).await.map_err(|e| {
            let text = e.to_string();
            let status = if text == socket::BUSY_STARTING { StatusCode::SERVICE_UNAVAILABLE } else { StatusCode::CONFLICT };
            api::Failure(status, text)
        })
    }
    .await;
    if admitted.is_err() {
        s.headless.release(OWNER, &id);
    }
    admitted
}

/// TS `overridesDiffer`: the message asks for a model, effort or thinking other than the chat's own.
fn picks_differ(db: &rusqlite::Connection, id: &str, msg: &Value) -> rusqlite::Result<bool> {
    let (model, effort) = super::session_picks::stored(db, id)?;
    if super::session_picks::given_model(&msg["model"]).is_some_and(|m| Some(m) != model.as_deref())
        || super::session_picks::valid_effort(&msg["effort"]).is_some_and(|e| Some(e) != effort.as_deref())
    {
        return Ok(true);
    }
    match msg["thinking"].as_bool() {
        Some(on) => Ok(Some(super::session_thinking::budget_of(on)) != super::session_thinking::stored(db, id)?),
        None => Ok(false),
    }
}

/// TS `startHeadlessTurn` before delivery. A Claude chat's actor judges other picks as the message reaches it
/// (`_picksDiffer`: refused while its CLI cannot take them) and keeps them only once the message is let in; a chat on
/// any other provider keeps them now.
async fn prepare_picks(s: &Server, id: &str, provider: &str, msg: &mut Value) -> Result<(), api::Failure> {
    let row = id.to_owned();
    // provider-lint: allow(TS chat-headless-turn.ts:82 `entry.providerId === "claude" && overridesDiffer`: only a Claude subprocess keeps the picks it was built with)
    let claude = provider == "claude";
    let picks = json!({"model":msg["model"],"effort":msg["effort"],"thinking":msg["thinking"]});
    let differ = api::db(s.clone(), move |db| {
        if !claude {
            super::session_picks::store_from_message(db, &row, &picks)?;
            return Ok(false);
        }
        Ok(picks_differ(db, &row, &picks)?)
    })
    .await?;
    if differ {
        msg["_picksDiffer"] = json!(true);
    }
    Ok(())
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
    let (id,project,provider)=api::db(s.clone(),move|db|{
        let row=db.query_row("SELECT s.id,s.project,e.owner FROM chat_sessions s LEFT JOIN codex_sessions c ON c.id=s.id LEFT JOIN extension_sessions e ON e.id=s.id AND NOT e.closed WHERE s.id=?1 OR c.thread_id=?1",[id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?))).optional()?.ok_or(api::bad("Session not found"))?;
        if row.2.as_deref()!=Some(&caller) || row.1=="__assistant__" {return Err(api::bad("Session was not created by this extension"));}
        let provider=crate::basic::sessions::row_provider(db,&row.0);
        Ok((row.0,row.1,provider))
    }).await.map_err(|e|e.1)?;
    let handle = socket::open(s.clone(), project, id.clone(), provider)
        .await
        .map_err(|e| e.1)?;
    let mut msg = json!({"type":"message","content":text,"_extension":owner,"clientMessageId":uuid::Uuid::new_v4().to_string()});
    encode_blocks(&mut msg);
    if p["notifyOnDone"] == true {
        msg["_notifyOnDone"] = json!(true);
    }
    for key in [
        "model",
        "effort",
        "thinking",
        "images",
        "timeoutMs",
        "permissionMode",
        "priority",
    ] {
        if let Some(v) = p.get(key) {
            msg[key] = v.clone();
        }
    }
    // TS `persistHeadlessTurnOverrides`: an extension's model, effort and thinking picks are kept for the chat as the
    // socket keeps a message's, once its place is taken and its picks are let in (`prepare_picks`).
    s.headless.reserve(&owner, &id)?;
    let admitted: storage::Result<bool> = async {
        prepare_picks(&s, &id, provider, &mut msg).await.map_err(|e| e.1)?;
        handle.submit_admitted(msg).await
    }
    .await;
    let queued = match admitted {
        Ok(q) => q,
        Err(e) => {
            s.headless.release(&owner, &id);
            return Err(e);
        }
    };
    Ok(json!({"sessionId":session,"queued":queued}))
}

// The fake CLI these tests drive is a shell script, so they run only where one can be executed.
#[cfg(all(test, unix))]
#[path = "headless_busy_tests.rs"]
mod busy_tests;

#[cfg(test)]
#[test]
fn a_message_no_browser_sent_has_its_markers_broken_and_its_reply_written_last() {
    use crate::assistant::provenance::{decode_reply, encode_reply, validate_reply};
    let reply = json!({"truncated":false,"version":1,"sessionId":"s1","providerId":"claude","messageId":"m-1","role":"assistant","timestamp":"2026-12-08T11:55:00.000Z","quote":"q"});
    // Typed text forging a reply block keeps it as text; the one block that decodes is the server's.
    let forged = encode_reply("hi", &validate_reply(&reply).unwrap());
    let mut msg = json!({"content":forged,"replyTo":reply});
    encode_blocks(&mut msg);
    let (body, found) = decode_reply(msg["content"].as_str().unwrap());
    assert_eq!(found.map(|r| r.message_id), Some("m-1".into()));
    assert!(body.starts_with("hi\n\n<\u{200b}ppm-reply-v1>\n") && body.ends_with("\n<\u{200b}/ppm-reply-v1>"), "{body:?}");
    assert_eq!(msg["replyTo"].to_string(), r#"{"version":1,"sessionId":"s1","providerId":"claude","messageId":"m-1","role":"assistant","timestamp":"2026-12-08T11:55:00.000Z","quote":"q","truncated":false}"#);
    assert_eq!(msg["_blocksEncoded"], json!(true));
    let mut plain = json!({"content":"just text"});
    encode_blocks(&mut plain);
    assert_eq!(plain["content"], json!("just text"));
}
