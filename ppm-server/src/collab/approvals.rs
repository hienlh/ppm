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
    project: String,
    project_path: String,
    input: Value,
    allow_session: bool,
    /// When the card gives up on its own (milliseconds since the epoch): shown wherever the card is mirrored.
    expires_at: i64,
    answer: oneshot::Sender<String>,
}
#[derive(Clone, Default)]
pub(crate) struct Approvals(Arc<Mutex<HashMap<String, Pending>>>);

impl Approvals {
    /// When a waiting card gives up (`collabApprovalBroker.expiresAt`); None once it no longer waits.
    pub(crate) fn expires_at(&self, id: &str) -> Option<i64> {
        self.0.lock().unwrap().get(id).map(|p| p.expires_at)
    }
    pub(crate) fn cancel(&self,session:&str){
        self.0.lock().unwrap().retain(|_,entry|entry.session!=session);
    }
    pub(crate) fn has(&self, id: &str) -> bool {
        self.0.lock().unwrap().contains_key(id)
    }
    /// Settles a pending `ppm:session_collab` approval pressed on Telegram or an Assistant card
    /// (`chat-collab-approval-relay.ts`). Never allows AI (`"assistant"`) or WS to settle here,
    /// and never allows cards whose deciding input is incomplete (e.g., script schedules).
    pub(crate) fn settle_from_server(
        &self,
        s: &Server,
        session_ids: &[&str],
        request_id: &str,
        approved: bool,
        remember: bool,
        by: &'static str,
    ) -> bool {
        if !matches!(by, "telegram" | "assistant_card") {
            return false;
        }
        let entry = {
            let mut store = self.0.lock().unwrap();
            let Some(pending) = store.get(request_id) else {
                return false;
            };
            if !session_ids.iter().any(|sid| *sid == pending.session) {
                return false;
            }
            if approved
                && !crate::assistant::telegram::deciding_input::deciding_input(&json!({
                    "tool": "ppm:session_collab",
                    "input": pending.input,
                }))
                .complete
            {
                return false;
            }
            store.remove(request_id).unwrap()
        };
        let decision = if approved { "allow_once" } else { "deny" };
        if entry.answer.send(decision.into()).is_err() {
            return false;
        }
        crate::chat::remembered_approvals::record_answer_sync(
            s,
            "ppm:session_collab",
            &entry.input,
            &entry.project_path,
            &entry.project,
            approved,
            remember,
            by,
        );
        true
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
    if s.collab_approvals
        .0
        .lock()
        .unwrap()
        .values()
        .any(|p| p.session == session)
    {
        return Err("Another request is already waiting for the user's answer in this chat; wait for it, then call again.".into());
    }
    let project_path = if project == "__assistant__" {
        String::new()
    } else {
        let proj = project.to_owned();
        api::db(s.clone(), move |db| api::project_path(db, &proj))
            .await
            .unwrap_or_default()
    };
    if let Some(rule) = crate::chat::remembered_approvals::rule_for(
        s,
        "ppm:session_collab",
        &input,
        &project_path,
        project,
        false,
    )
    .await
    {
        let auto_id = format!("remembered-{}", uuid::Uuid::new_v4());
        s.chats
            .emit_auto_approved(project, session, &auto_id, "ppm:session_collab", &rule);
        return Ok("allow_once".into());
    }
    let remember = crate::chat::remembered_approvals::offer_for(
        s,
        "ppm:session_collab",
        &input,
        &project_path,
        project,
    )
    .await;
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
                project: project.to_string(),
                project_path,
                input: input.clone(),
                allow_session,
                expires_at: crate::assistant::startup::now_ms() + 3_600_000,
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
    let mut event = json!({"type":"approval_request","requestId":id,"tool":"ppm:session_collab","input":input,"origin":"ppm"});
    if let Some(rem) = remember {
        event["remember"] = rem;
    }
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
    let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let answer = value["answer"].as_str().unwrap_or("").to_owned();
    let remember = value["remember"] == true;
    let removed = {
        let mut store = s.collab_approvals.0.lock().unwrap();
        let entry = store
            .get(&id)
            .ok_or_else(|| Failure(StatusCode::NOT_FOUND, GONE.into()))?;
        if !(matches!(answer.as_str(), "allow_once" | "deny")
            || entry.allow_session && answer == "allow_session")
        {
            let choices = if entry.allow_session {
                "allow_once, allow_session, deny"
            } else {
                "allow_once, deny"
            };
            return Err(api::bad(format!("answer must be one of: {choices}")));
        }
        store.remove(&id).unwrap()
    };
    removed
        .answer
        .send(answer.clone())
        .map_err(|_| Failure(StatusCode::NOT_FOUND, GONE.into()))?;
    // The broker has the answer: remembering it is a task of its own, so a caller that goes away here cannot lose it;
    // the reply still waits for it.
    let (server, approved) = (s.clone(), answer != "deny");
    let _ = tokio::spawn(async move {
        crate::chat::remembered_approvals::record_answer(
            &server,
            "ppm:session_collab",
            &removed.input,
            &removed.project_path,
            &removed.project,
            approved,
            remember,
            "ws",
        )
        .await;
    })
    .await;
    Ok(api::ok(json!({"answer":answer})))
}
