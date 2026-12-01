use super::*;
use axum::body::Bytes;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::oneshot;

const GONE: &str = "This request is no longer waiting: it was answered, cancelled or timed out.";
struct Pending {
    session: String,
    allow_session: bool,
    answer: oneshot::Sender<String>,
}
#[derive(Clone, Default)]
pub(crate) struct Approvals(Arc<Mutex<HashMap<String, Pending>>>);

impl Approvals {
    pub(crate) fn cancel(&self,session:&str){
        self.0.lock().unwrap().retain(|_,entry|entry.session!=session);
    }
    pub(crate) fn has(&self, id: &str) -> bool {
        self.0.lock().unwrap().contains_key(id)
    }
    /// Settles a pending session-collab approval for `session`/`canonical` as `allow_once` or `deny`.
    pub(crate) fn settle_for_session(&self, session: &str, canonical: &str, id: &str, approved: bool) -> bool {
        let mut store = self.0.lock().unwrap();
        let matches = store.get(id).is_some_and(|entry| entry.session == session || entry.session == canonical);
        if !matches {
            return false;
        }
        let decision = if approved { "allow_once" } else { "deny" };
        store.remove(id).is_some_and(|entry| entry.answer.send(decision.into()).is_ok())
    }
}
struct Card {
    server: Server,
    project: String,
    session: String,
    id: String,
    answer: Option<String>,
}
impl Drop for Card {
    fn drop(&mut self) {
        self.server
            .collab_approvals
            .0
            .lock()
            .unwrap()
            .remove(&self.id);
        self.server.chats.clear_card(
            &self.project,
            &self.session,
            &self.id,
            self.answer.as_deref(),
        );
    }
}
pub(crate) async fn ask(
    s: &Server,
    project: &str,
    session: &str,
    input: Value,
    allow_session: bool,
) -> Result<String, String> {
    let id = uuid::Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel();
    {
        let mut store = s.collab_approvals.0.lock().unwrap();
        if store.values().any(|p| p.session == session) {
            return Err("Another request is already waiting for the user's answer in this chat; wait for it, then call again.".into());
        }
        store.insert(
            id.clone(),
            Pending {
                session: session.to_string(),
                allow_session,
                answer: tx,
            },
        );
    }
    let mut card = Card {
        server: s.clone(),
        project: project.into(),
        session: session.into(),
        id: id.clone(),
        answer: None,
    };
    let event =
        json!({"type":"approval_request","requestId":id,"tool":"ppm:session_collab","input":input});
    if !s.chats.offer_card(project, session, event) {
        return Err(
            "This chat is not open in PPM, so the user cannot be asked. Nothing was done.".into(),
        );
    }
    let answer = tokio::time::timeout(Duration::from_secs(3600), rx)
        .await
        .map_err(|_| "The request timed out before the user answered.")?
        .map_err(|_| "The request was cancelled.")?;
    card.answer = Some(answer.clone());
    if answer == "deny" {
        Err("The user said no, so nothing was done. Do not ask again in this turn.".into())
    } else {
        Ok(answer)
    }
}
pub(super) async fn answer(State(s): State<Server>, Path(id): Path<String>, body: Bytes) -> Reply {
    let mut store = s.collab_approvals.0.lock().unwrap();
    let entry = store
        .get(&id)
        .ok_or_else(|| Failure(StatusCode::NOT_FOUND, GONE.into()))?;
    let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let answer = value["answer"].as_str().unwrap_or("");
    if !(matches!(answer, "allow_once" | "deny")
        || entry.allow_session && answer == "allow_session")
    {
        let choices = if entry.allow_session {
            "allow_once, allow_session, deny"
        } else {
            "allow_once, deny"
        };
        return Err(api::bad(format!("answer must be one of: {choices}")));
    }
    store
        .remove(&id)
        .unwrap()
        .answer
        .send(answer.into())
        .map_err(|_| Failure(StatusCode::NOT_FOUND, GONE.into()))?;
    Ok(api::ok(json!({"answer":answer})))
}
