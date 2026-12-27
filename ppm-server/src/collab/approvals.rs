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
/// How long a card waits for the user (TS `COLLAB_APPROVAL_WAIT_MS`).
pub(crate) const APPROVAL_WAIT: Duration = Duration::from_secs(3600);
/// What the AI reads when its card gave up because Antigravity was about to end the call (TS
/// `CALLER_DEADLINE_CARD_EXPIRED`).
pub(crate) const CALLER_DEADLINE_CARD_EXPIRED: &str = "The user did not answer in time: Antigravity ends a tool call after 3 minutes, so the card was withdrawn before that and nothing was done. This is not a refusal. Call the tool again to ask the user again, or ask them in your reply first.";
struct Pending {
    session: String,
    project: String,
    project_path: String,
    input: Value,
    allow_session: bool,
    /// When the card gives up on its own (milliseconds since the epoch): shown wherever the card is mirrored.
    expires_at: i64,
    /// `Err` carries why the card was withdrawn (`chat::card_withdrawal`): nothing was done, and the AI reads that.
    answer: oneshot::Sender<Result<String, String>>,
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
    /// Every card `session` waits on, as each shows it: (request id, input).
    pub(crate) fn pending_cards(&self, session: &str) -> Vec<(String, Value)> {
        self.0.lock().unwrap().iter().filter(|(_, p)| p.session == session).map(|(id, p)| (id.clone(), p.input.clone())).collect()
    }
    /// Settles the waiting card `id` as not allowed with `message` for the AI; false once it no longer waits.
    pub(crate) fn withdraw(&self, id: &str, message: &str) -> bool {
        let Some(p) = self.0.lock().unwrap().remove(id) else { return false };
        p.answer.send(Err(message.to_owned())).is_ok()
    }
    #[cfg(test)]
    pub(crate) fn pending_id_for(&self, session: &str) -> Option<String> {
        self.0.lock().unwrap().iter().find(|(_, p)| p.session == session).map(|(id, _)| id.clone())
    }
    #[cfg(test)]
    pub(crate) fn pending_input(&self, id: &str) -> Option<Value> {
        self.0.lock().unwrap().get(id).map(|p| p.input.clone())
    }
    #[cfg(test)]
    pub(crate) fn settle_test(&self, id: &str, answer: &str) -> bool {
        self.0.lock().unwrap().remove(id).is_some_and(|p| p.answer.send(Ok(answer.into())).is_ok())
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
        until_task_closes: bool,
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
        // "Allow until <task> closes" is the pair-limit card's `allow_session`, and only a card that offered it takes it.
        let until_task = approved && until_task_closes && entry.allow_session && entry.input["kind"] == "pair_limit" && entry.input["task"].is_object();
        let decision = if until_task { "allow_session" } else if approved { "allow_once" } else { "deny" };
        if entry.answer.send(Ok(decision.into())).is_err() {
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
    /// How it ended when nobody answered it (withdrawn, expired), recorded on its mirror.
    end: crate::chat::card_withdrawal::CardEnd,
}
impl Drop for Card {
    fn drop(&mut self) {
        self.server
            .collab_approvals
            .0
            .lock()
            .unwrap()
            .remove(&self.id);
        self.server.chats.clear_card_as(
            &self.project,
            &self.session,
            &self.id,
            self.answer.as_deref(),
            self.end,
        );
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    Allowed(String),
    Refused { reason: &'static str, message: String },
}

/// Maps an Assistant `ppm:session_collab` approval payload to the Full-mode session tool name
/// (`FULL_MODE_SESSION_TOOLS` in `assistant-full-mode.ts`, `assistantFullModeAllows` in `collab-env.ts`).
/// `create` and `message` cards are answered by Full mode; an escalation card (a message to a chat with more permissions)
/// too when the user turned `full_mode_escalation` on (off by default); pair-limit and schedule cards keep asking.
fn full_mode_session_tool(input: &Value, escalation: bool) -> Option<&'static str> {
    match input["kind"].as_str() {
        Some("create") => Some("create_session"),
        Some("message") => Some("send_to_session"),
        Some("escalation") if escalation => Some("send_to_session"),
        _ => None,
    }
}

pub(crate) async fn request(
    s: &Server,
    project: &str,
    session: &str,
    input: Value,
    allow_session: bool,
) -> Outcome {
    request_with_paper(s, project, session, input, allow_session).await.0
}

/// [`request`], with the signed paper that answered it when one did: the caller writes in its book how the message
/// it allowed ended (`papers::gate::finish`).
pub(crate) async fn request_with_paper(
    s: &Server,
    project: &str,
    session: &str,
    input: Value,
    allow_session: bool,
) -> (Outcome, Option<crate::papers::gate::Spent>) {
    // A signed paper this chat presented for exactly this message (`paper_use`): sent without a card, and without the
    // refusal a turn PPM opened on its own gets. Only a message or escalation card with its text can match one.
    if let Some(spent) = crate::papers::gate::spend_and_announce(s, project, session, &input).await {
        return (Outcome::Allowed("allow_once".into()), Some(spent));
    }
    // A paper the chat held and did not use here says in its book what stopped the call (found before asking: the
    // turn may end while the card waits).
    let held = crate::papers::gate::held_for_refusal(s, session, crate::papers::gate::SESSION_TOOL);
    let outcome = ask_without_paper(s, project, session, &input, allow_session).await;
    if let (Some(held), Outcome::Refused { message, .. }) = (held, &outcome) {
        crate::papers::gate::record_refusal(s, held, crate::papers::gate::SESSION_TOOL, &input, message).await;
    }
    (outcome, None)
}

async fn ask_without_paper(
    s: &Server,
    project: &str,
    session: &str,
    input: &Value,
    allow_session: bool,
) -> Outcome {
    let input = input.clone();
    if s.chats.any_turn_origin(session).is_some_and(crate::assistant::full_mode::TurnOrigin::is_unattended) {
        return Outcome::Refused {
            reason: "unattended",
            message: crate::assistant::full_mode::UNATTENDED_REFUSAL.into(),
        };
    }
    if project == crate::assistant::sessions::PROJECT {
        let escalation = input["kind"] == "escalation"
            && crate::assistant::full_mode_options::on_now(s, crate::assistant::full_mode_options::ESCALATION).await;
        if let Some(tool) = full_mode_session_tool(&input, escalation) {
            let mut rest = input.clone();
            if let Some(map) = rest.as_object_mut() {
                map.remove("kind");
            }
            let origin = s.chats.turn_origin(project, session);
            let action = crate::assistant::full_mode::FullModeAction {
                tool,
                input: &rest,
                connection_id: None,
                touches_private: false,
                always_ask: None,
            };
            if crate::assistant::approval_broker::try_full_mode(s, session, origin, &action).await {
                return Outcome::Allowed("allow_once".into());
            }
        }
    }
    if s.collab_approvals
        .0
        .lock()
        .unwrap()
        .values()
        .any(|p| p.session == session)
    {
        return Outcome::Refused {
            reason: "busy",
            message: "Another request is already waiting for the user's answer in this chat; wait for it, then call again.".into(),
        };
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
        return Outcome::Allowed("allow_once".into());
    }
    let remember = crate::chat::remembered_approvals::offer_for(
        s,
        "ppm:session_collab",
        &input,
        &project_path,
        project,
    )
    .await;
    // An Antigravity caller's card gives up before agy ends the call (TS `askUser`), so it can never be
    // approved after the tool has already answered; with no time left it is never shown.
    let wait = super::capped_wait(APPROVAL_WAIT);
    let caller_deadline = wait < APPROVAL_WAIT;
    if wait.is_zero() {
        return Outcome::Refused {
            reason: "timeout",
            message: CALLER_DEADLINE_CARD_EXPIRED.into(),
        };
    }
    let id = uuid::Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel();
    {
        let mut store = s.collab_approvals.0.lock().unwrap();
        if store.values().any(|p| p.session == session) {
            return Outcome::Refused {
                reason: "busy",
                message: "Another request is already waiting for the user's answer in this chat; wait for it, then call again.".into(),
            };
        }
        store.insert(
            id.clone(),
            Pending {
                session: session.to_string(),
                project: project.to_string(),
                project_path,
                input: input.clone(),
                allow_session,
                expires_at: crate::assistant::startup::now_ms() + wait.as_millis() as i64,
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
        end: crate::chat::card_withdrawal::CardEnd::Ended,
    };
    let mut event = json!({"type":"approval_request","requestId":id,"tool":"ppm:session_collab","input":input,"origin":"ppm"});
    if let Some(rem) = remember {
        event["remember"] = rem;
    }
    if !s.chats.offer_card(project, session, event) {
        return Outcome::Refused {
            reason: "no-chat",
            message: "This chat is not open in PPM, so the user cannot be asked. Nothing was done.".into(),
        };
    }
    use crate::chat::card_withdrawal::CardEnd;
    let answer = match tokio::time::timeout(wait, rx).await {
        Err(_) if caller_deadline => {
            card.end = CardEnd::Expired;
            return Outcome::Refused {
                reason: "timeout",
                message: CALLER_DEADLINE_CARD_EXPIRED.into(),
            }
        }
        Err(_) => {
            card.end = CardEnd::Expired;
            return Outcome::Refused {
                reason: "timeout",
                message: "The user did not answer within 60 minutes, so nothing was done.".into(),
            }
        }
        Ok(Err(_)) => {
            return Outcome::Refused {
                reason: "cancelled",
                message: "The call was cancelled before the user answered.".into(),
            }
        }
        Ok(Ok(Err(withdrawn))) => {
            card.end = CardEnd::Withdrawn;
            return Outcome::Refused {
                reason: "withdrawn",
                message: withdrawn,
            }
        }
        Ok(Ok(Ok(a))) => a,
    };
    card.answer = Some(answer.clone());
    if answer == "deny" {
        Outcome::Refused {
            reason: "denied",
            message: "The user said no, so nothing was done. Do not ask again in this turn.".into(),
        }
    } else {
        Outcome::Allowed(answer)
    }
}

pub(crate) async fn ask(
    s: &Server,
    project: &str,
    session: &str,
    input: Value,
    allow_session: bool,
) -> Result<String, String> {
    ask_with_paper(s, project, session, input, allow_session).await.0
}

/// [`ask`], with the signed paper that answered it when one did (see [`request_with_paper`]).
pub(crate) async fn ask_with_paper(
    s: &Server,
    project: &str,
    session: &str,
    input: Value,
    allow_session: bool,
) -> (Result<String, String>, Option<crate::papers::gate::Spent>) {
    match request_with_paper(s, project, session, input, allow_session).await {
        (Outcome::Allowed(answer), spent) => (Ok(answer), spent),
        (Outcome::Refused { message, .. }, spent) => (Err(message), spent),
    }
}
pub(super) async fn answer(State(s): State<Server>, Path(id): Path<String>, body: Bytes) -> axum::response::Response {
    use axum::response::IntoResponse;
    match answer_card(&s, &id, &body).await {
        // A late press on a card withdrawn when a message reached its chat: nothing is done, and the card asking the
        // same thing now, if any, is named.
        Err(Failure(StatusCode::NOT_FOUND, error)) => crate::chat::card_withdrawal::late_press(&s, &id)
            .unwrap_or_else(|| Failure(StatusCode::NOT_FOUND, error).into_response()),
        other => other.into_response(),
    }
}

async fn answer_card(s: &Server, id: &str, body: &[u8]) -> Reply {
    let (s, id) = (s.clone(), id.to_owned());
    let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    // A deferred card (a script schedule): nothing waits on it, so it is answered here and carried out now; the asking
    // chat hears the outcome as a message from PPM.
    if super::deferred::is_deferred_id(&id) {
        return super::deferred_live::answer(&s, &id, &value).await;
    }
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
        .send(Ok(answer.clone()))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_mode_session_tool_matches_only_create_and_message() {
        assert_eq!(full_mode_session_tool(&json!({"kind": "create"}), false), Some("create_session"));
        assert_eq!(full_mode_session_tool(&json!({"kind": "message"}), false), Some("send_to_session"));
        for kind in ["escalation", "pair_limit", "schedule", "other"] {
            assert_eq!(full_mode_session_tool(&json!({"kind": kind}), false), None, "{kind}");
        }
        assert_eq!(full_mode_session_tool(&json!({}), false), None);
        // The user's `full_mode_escalation` switch adds the escalation card, and only it.
        assert_eq!(full_mode_session_tool(&json!({"kind": "escalation"}), true), Some("send_to_session"));
        for kind in ["pair_limit", "schedule", "other"] {
            assert_eq!(full_mode_session_tool(&json!({"kind": kind}), true), None, "{kind}");
        }
    }

    async fn first_pending(s: &Server, session: &str) -> String {
        for _ in 0..500 {
            if let Some(id) = s.collab_approvals.pending_id_for(session) {
                return id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("no card appeared for {session}");
    }

    /// ppm/88 (hienlh's review of PR #104): agy ends every MCP call after 3 minutes, so a card asked
    /// by an Antigravity caller gives up before that, is withdrawn (a late answer finds nothing), and
    /// the AI reads why; with no time left no card is shown at all. Any other caller waits the full hour.
    #[tokio::test]
    async fn an_antigravity_callers_card_gives_up_at_its_deadline_and_is_withdrawn() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let _agy = s.chats.insert_test_handle(&s, "proj", proj.clone(), "agy-1", "thinking");
        let _claude = s.chats.insert_test_handle(&s, "proj", proj.clone(), "claude-1", "thinking");
        let card = json!({"kind": "pair_limit", "target": "other"});

        // 1. A deadline 1.5 s away: the card is shown, then withdrawn when the deadline comes.
        let (s2, input) = (s.clone(), card.clone());
        let by = tokio::time::Instant::now() + Duration::from_millis(1500);
        let task = tokio::spawn(super::super::ANSWER_BY.scope(Some(by), async move {
            request(&s2, "proj", "agy-1", input, false).await
        }));
        let id = first_pending(&s, "agy-1").await;
        let expires = s.collab_approvals.expires_at(&id).unwrap();
        assert!(expires <= crate::assistant::startup::now_ms() + 2_000, "card waits past the deadline: {expires}");
        assert_eq!(
            task.await.unwrap(),
            Outcome::Refused { reason: "timeout", message: CALLER_DEADLINE_CARD_EXPIRED.into() }
        );
        assert!(!s.collab_approvals.has(&id), "the card is withdrawn");
        assert!(!s.collab_approvals.settle_test(&id, "allow_once"), "a late answer finds nothing");
        // Nobody answered it in time: recorded as expired, never as "No longer waiting" or a Deny.
        assert_eq!(crate::chat::card_withdrawal::resolved_for_test(&id), vec![("expired", false)]);

        // 2. No time left: refused at once, and no card is ever shown.
        let outcome = super::super::ANSWER_BY
            .scope(Some(tokio::time::Instant::now()), request(&s, "proj", "agy-1", card.clone(), false))
            .await;
        assert_eq!(outcome, Outcome::Refused { reason: "timeout", message: CALLER_DEADLINE_CARD_EXPIRED.into() });
        assert_eq!(s.collab_approvals.pending_id_for("agy-1"), None);

        // 3. Any other caller's card waits the full hour and is answered as before.
        let (s2, input) = (s.clone(), card.clone());
        let task = tokio::spawn(async move { request(&s2, "proj", "claude-1", input, false).await });
        let id = first_pending(&s, "claude-1").await;
        let expires = s.collab_approvals.expires_at(&id).unwrap();
        assert!(expires >= crate::assistant::startup::now_ms() + 3_500_000, "{expires}");
        assert!(s.collab_approvals.settle_test(&id, "allow_once"));
        assert_eq!(task.await.unwrap(), Outcome::Allowed("allow_once".into()));
    }

    /// A late press on a card withdrawn when a message reached its chat answers 409 (TS `session-collab.ts`), and a card
    /// PPM never knew still answers 404.
    #[tokio::test]
    async fn a_late_press_on_a_withdrawn_card_is_a_409_and_an_unknown_card_a_404() {
        use axum::extract::{Path, State};
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let _chat = s.chats.insert_test_handle(&s, "proj", proj.clone(), "chat-9", "thinking");
        let (s2, input) = (s.clone(), json!({"kind": "pair_limit", "target": "other"}));
        let task = tokio::spawn(async move { request(&s2, "proj", "chat-9", input, false).await });
        let id = first_pending(&s, "chat-9").await;
        let by = crate::chat::card_withdrawal::By::User;
        assert_eq!(s.card_withdrawals.withdraw_for_message(&s, &["chat-9"], by, false).withdrawn, vec![id.clone()]);
        assert!(matches!(task.await.unwrap(), Outcome::Refused { reason: "withdrawn", .. }));
        // The user's words withdrew it: recorded as withdrawn, as a database or vault card is.
        assert_eq!(crate::chat::card_withdrawal::resolved_for_test(&id), vec![("withdrawn", false)]);
        let press = || Bytes::from_static(br#"{"answer":"allow_once"}"#);
        let late = answer(State(s.clone()), Path(id.clone()), press()).await;
        assert_eq!(late.status(), StatusCode::CONFLICT);
        let body: Value = serde_json::from_slice(&axum::body::to_bytes(late.into_body(), 1 << 16).await.unwrap()).unwrap();
        assert!(body["error"].as_str().unwrap().starts_with("This card was withdrawn when the user wrote to the chat"), "{body}");
        assert!(body.get("replacedBy").is_none());
        let unknown = answer(State(s.clone()), Path("not-a-card".into()), press()).await;
        assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    }

    /// Telegram's "Allow until <task> closes" settles a pair-limit card that offered it as `allow_session`; on any other
    /// card, or one that did not offer it, the same press is a plain Allow.
    #[tokio::test]
    async fn a_telegram_press_can_allow_a_pair_until_its_task_closes() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let _chat = s.chats.insert_test_handle(&s, "proj", proj.clone(), "mgr-1", "thinking");
        let with_task = json!({"kind":"pair_limit","targetSessionId":"t1","targetTitle":"DR","sent":20,"limit":20,"grant":20,"task":{"id":"t-1","ref":"nx/464","title":"DR"}});
        for (input, offered, until, expect) in [
            (with_task.clone(), true, true, "allow_session"),
            (with_task.clone(), true, false, "allow_once"),
            (json!({"kind":"pair_limit","targetSessionId":"t1","targetTitle":"DR","sent":20,"limit":20,"grant":20}), false, true, "allow_once"),
        ] {
            let s2 = s.clone();
            let task = tokio::spawn(async move { request(&s2, "proj", "mgr-1", input, offered).await });
            let id = first_pending(&s, "mgr-1").await;
            assert!(!s.collab_approvals.settle_from_server(&s, &["mgr-1"], &id, true, false, until, "assistant"), "never an AI");
            assert!(s.collab_approvals.settle_from_server(&s, &["mgr-1"], &id, true, false, until, "telegram"));
            assert_eq!(task.await.unwrap(), Outcome::Allowed(expect.into()), "offered={offered} until={until}");
        }
    }

    /// ppm/479: the browser card is a grant the browser call makes itself on any Allow. Nothing here widens
    /// `allow_session`: no other kind (a browser, create, message or escalation card) turns into it from Telegram or an
    /// Assistant card, even when the press asks for "until the task closes", and a card that did not offer it refuses it.
    #[tokio::test]
    async fn only_a_pair_limit_card_with_a_task_ever_becomes_allow_session() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let _chat = s.chats.insert_test_handle(&s, "proj", proj.clone(), "chat-3", "thinking");
        let task = json!({"id":"t-1","ref":"nx/464","title":"DR"});
        let cards = [
            json!({"kind":"browser","url":"https://example.com","grantHours":4}),
            json!({"kind":"create","title":"x","task":"y","projectName":"proj"}),
            json!({"kind":"message","targetSessionId":"t1","targetTitle":"DR","message":"hi","task":task.clone(),"projectName":"proj"}),
            json!({"kind":"escalation","targetSessionId":"t1","targetTitle":"DR","message":"hi","task":task}),
        ];
        for input in cards {
            for by in ["telegram", "assistant_card"] {
                let (s2, i2) = (s.clone(), input.clone());
                // The caller offers allow_session = true: even then these kinds keep a plain Allow.
                let call = tokio::spawn(async move { request(&s2, "proj", "chat-3", i2, true).await });
                let id = first_pending(&s, "chat-3").await;
                if !s.collab_approvals.settle_from_server(&s, &["chat-3"], &id, true, false, true, by) {
                    // A card whose deciding input is incomplete cannot be allowed from outside PPM at all.
                    assert!(s.collab_approvals.settle_test(&id, "allow_once"));
                }
                assert_eq!(call.await.unwrap(), Outcome::Allowed("allow_once".into()), "{} by {by}", input["kind"]);
            }
        }
        // The browser card does not offer allow_session: pressing it in PPM is refused, not remembered.
        let (s2, input) = (s.clone(), json!({"kind":"browser","url":null,"grantHours":4}));
        let call = tokio::spawn(async move { request(&s2, "proj", "chat-3", input, false).await });
        let id = first_pending(&s, "chat-3").await;
        let refused = answer(State(s.clone()), Path(id.clone()), Bytes::from_static(br#"{"answer":"allow_session"}"#)).await;
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        assert!(s.collab_approvals.has(&id), "the card still waits");
        let ok = answer(State(s.clone()), Path(id), Bytes::from_static(br#"{"answer":"allow_once"}"#)).await;
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(call.await.unwrap(), Outcome::Allowed("allow_once".into()));
    }
}
