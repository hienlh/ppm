use super::*;
use std::time::Duration;
use tokio::sync::{broadcast, oneshot};

pub const DB_APPROVAL_WAIT_MS: u64 = 30 * 60_000;
pub const DB_APPROVAL_REMINDER_BEFORE_MS: u64 = 5 * 60_000;
pub const DB_LOGIN_NOTICE_WINDOW_MS: i64 = 30 * 60_000;

/// A test's shorter wait for one chat's card, so its timeout can be driven without waiting half an hour.
#[cfg(test)]
pub(crate) static TEST_WAIT_MS: std::sync::LazyLock<Mutex<HashMap<String, u64>>> = std::sync::LazyLock::new(Default::default);

/// How long a card of `session` waits for the user.
fn wait_ms(session: &str) -> u64 {
    #[cfg(test)]
    if let Some(ms) = TEST_WAIT_MS.lock().unwrap().get(session) {
        return *ms;
    }
    let _ = session;
    DB_APPROVAL_WAIT_MS
}

/// Moments when a chat's database tool waits on the user (`db-attention-events.ts`).
#[derive(Clone, Debug)]
pub(crate) enum DbAttentionEvent {
    ApprovalShown {
        session_id: String,
        request_id: String,
        input: Value,
        expires_at: i64,
    },
    ApprovalReminder {
        session_id: String,
        request_id: String,
        input: Value,
        expires_at: i64,
    },
    LoginNeeded {
        session_id: String,
        connection_id: i64,
        connection_name: String,
    },
}

/// How a waiting change ended for the tool call holding it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    Approved,
    Declined,
    /// Withdrawn because the user wrote to the chat (`chat::card_withdrawal`): nothing ran, and the AI reads why.
    Withdrawn(String),
}
struct Write {
    session: String,
    input: Value,
    /// Epoch ms the change stops waiting; the Waiting-on-you card says when.
    expires_at: i64,
    reply: oneshot::Sender<Decision>,
}
#[derive(Default)]
struct Pending {
    writes: HashMap<String, Write>,
    /// Requests whose answer came from the Waiting-on-you card, so the card's record says where it was answered.
    answered_in_waiting: std::collections::HashSet<String>,
    login_told: HashMap<String, i64>,
}
#[derive(Clone)]
pub(crate) struct Broker {
    pending: Arc<Mutex<Pending>>,
    attention: broadcast::Sender<DbAttentionEvent>,
}

impl Default for Broker {
    fn default() -> Self {
        Self {
            pending: Arc::default(),
            attention: broadcast::channel(64).0,
        }
    }
}

impl Broker {
    pub(crate) fn has(&self, id: &str) -> bool {
        self.pending.lock().unwrap().writes.contains_key(id)
    }
    pub(crate) fn cancel_session(&self, session: &str) {
        self.pending
            .lock()
            .unwrap()
            .writes
            .retain(|_, w| w.session != session);
    }
    /// Every change `session` waits on, as its card shows it: (request id, input).
    pub(crate) fn pending_cards(&self, session: &str) -> Vec<(String, Value)> {
        let store = self.pending.lock().unwrap();
        store.writes.iter().filter(|(_, w)| w.session == session).map(|(id, w)| (id.clone(), w.input.clone())).collect()
    }
    /// Settles the waiting change `id` as not allowed with `message` for the AI; false once it no longer waits.
    pub(crate) fn withdraw(&self, id: &str, message: &str) -> bool {
        let Some(w) = self.pending.lock().unwrap().writes.remove(id) else { return false };
        w.reply.send(Decision::Withdrawn(message.to_owned())).is_ok()
    }
    #[cfg(test)]
    pub(crate) fn register_for_test(&self, id: &str, session: &str, input: Value) -> oneshot::Receiver<Decision> {
        let (reply, rx) = oneshot::channel();
        self.pending.lock().unwrap().writes.insert(id.to_owned(), Write { session: session.to_owned(), input, expires_at: 0, reply });
        rx
    }
    pub(crate) fn subscribe_attention(&self) -> broadcast::Receiver<DbAttentionEvent> {
        self.attention.subscribe()
    }
    pub(crate) fn emit_attention(&self, event: DbAttentionEvent) {
        let _ = self.attention.send(event);
    }
    /// Deduplicates `login_needed` per connection and session within [`DB_LOGIN_NOTICE_WINDOW_MS`].
    pub(crate) fn notify_login_needed(
        &self,
        session_id: &str,
        connection_id: i64,
        connection_name: &str,
        now_ms: i64,
    ) -> bool {
        let key = format!("{connection_id}\0{session_id}");
        {
            let mut store = self.pending.lock().unwrap();
            store
                .login_told
                .retain(|_, when| now_ms - *when < DB_LOGIN_NOTICE_WINDOW_MS);
            if store.login_told.contains_key(&key) {
                return false;
            }
            store.login_told.insert(key, now_ms);
        }
        self.emit_attention(DbAttentionEvent::LoginNeeded {
            session_id: session_id.to_owned(),
            connection_id,
            connection_name: connection_name.to_owned(),
        });
        true
    }
}
struct Slot<'a> {
    s: &'a Server,
    project: &'a str,
    session: &'a str,
    id: String,
    /// How the card ended, recorded on its mirror; a call dropped before any answer ended it without one.
    end: crate::chat::card_withdrawal::CardEnd,
    reminder: Option<tokio::task::AbortHandle>,
}
impl Drop for Slot<'_> {
    fn drop(&mut self) {
        if let Some(h) = self.reminder.take() {
            h.abort();
        }
        let in_waiting = {
            let mut store = self.s.db_approvals.pending.lock().unwrap();
            store.writes.remove(&self.id);
            store.answered_in_waiting.remove(&self.id)
        };
        self.s
            .chats
            .finish_db_card(self.project, self.session, &self.id, self.end, in_waiting);
    }
}
pub(super) async fn ask(
    s: &Server,
    project: &str,
    session: &str,
    conn: &Value,
    sql: &str,
    reason: &str,
    expected: Option<u64>,
    params: &Value,
) -> Result<(), Failure> {
    if reason.encode_utf16().count() > 2000 {
        return Err(bad(
            "`reason` is longer than 2000 characters; say it in a sentence or two.",
        ));
    }
    // TS `db-approval-broker.ts` (0136cd5d1): a turn PPM opened with nobody in it (a watch report, a deferred
    // card's outcome) asks nobody, so the change is refused before any card, ahead of the one-card-per-chat check.
    if s.chats.turn_origin(project, session).is_some_and(crate::assistant::full_mode::TurnOrigin::is_unattended) {
        return Err(bad(crate::assistant::full_mode::UNATTENDED_REFUSAL));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let (send, recv) = oneshot::channel();
    let wait = wait_ms(session);
    let expires_at = crate::notifications::now_ms() + wait as i64;
    let mut input = json!({"connectionId":conn["id"],"connectionName":conn["name"],"dbType":conn["type"],"group":conn["group_name"],"color":conn["color"],"readonly":conn["readonly"]==1,"sql":sql,"reason":reason,"passwordRequired":!s.token.is_empty()});
    if let Some(database)=params.get("database") {input["database"]=database.clone();}
    if let Some(n) = expected {
        input["expectedRows"] = json!(n);
    }
    {
        let mut store = s.db_approvals.pending.lock().unwrap();
        if store.writes.values().any(|w| w.session == session) {
            return Err(bad("Another change is already waiting for the user's approval in this chat; wait for its answer, then call again."));
        }
        store.writes.insert(id.clone(), Write { session: session.to_owned(), input: input.clone(), expires_at, reply: send });
    }
    let mut guard = Slot {
        end: crate::chat::card_withdrawal::CardEnd::Ended,
        s,
        project,
        session,
        id: id.clone(),
        reminder: None,
    };
    // No screen on the chat is no reason to refuse: the change waits as a Waiting-on-you card in the PPM Assistant, which
    // is answered through this same broker. Still refused when no screen shows the chat and nobody would be told: a turn
    // whose cards the Assistant does not hear (an extension's, an internal one), or a chat with no card owner (a project
    // that is not registered, the Assistant's cards not started).
    let tells_assistant = s.chats.turn_origin(project, session).is_none_or(crate::assistant::full_mode::TurnOrigin::tells_assistant) && {
        let session = session.to_owned();
        tokio::task::spawn_blocking(move || crate::assistant::manager_signals::has_card_owner(&session)).await.unwrap_or(false)
    };
    if !s.chats.show_db_card(
        project,
        session,
        // PPM's own card says so (TS `ppmApprovalEvent`); a provider's card carries no origin.
        json!({"type":"approval_request","requestId":id,"tool":"ppm:db_execute","input":input,"origin":"ppm"}),
        tells_assistant,
    ) {
        return Err(bad("This chat is not open in PPM's web UI and nobody else can be asked, so the user cannot be asked to approve the change. Nothing ran; give the user the SQL to run themselves."));
    }
    s.db_approvals.emit_attention(DbAttentionEvent::ApprovalShown {
        session_id: session.to_owned(),
        request_id: id.clone(),
        input: input.clone(),
        expires_at,
    });
    if wait > DB_APPROVAL_REMINDER_BEFORE_MS {
        let s_rem = s.clone();
        let sess_rem = session.to_owned();
        let req_rem = id.clone();
        let inp_rem = input.clone();
        guard.reminder = Some(
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(
                    wait - DB_APPROVAL_REMINDER_BEFORE_MS,
                ))
                .await;
                if s_rem.db_approvals.has(&req_rem) {
                    s_rem
                        .db_approvals
                        .emit_attention(DbAttentionEvent::ApprovalReminder {
                            session_id: s_rem.chats.canonical_of(&sess_rem),
                            request_id: req_rem,
                            input: inp_rem,
                            expires_at,
                        });
                }
            })
            .abort_handle(),
        );
    }
    use crate::chat::card_withdrawal::CardEnd;
    let message: String = match tokio::time::timeout(Duration::from_millis(wait), recv).await {
        Ok(Ok(Decision::Approved)) => {
            guard.end = CardEnd::Answered { approved: true };
            return Ok(());
        }
        Ok(Ok(Decision::Declined)) => {
            guard.end = CardEnd::Answered { approved: false };
            "The user declined the change, so nothing ran.".into()
        }
        Ok(Ok(Decision::Withdrawn(why))) => {
            guard.end = CardEnd::Withdrawn;
            why
        }
        Err(_) => {
            guard.end = CardEnd::Expired;
            "The user did not answer within 30 minutes, so nothing ran.".into()
        }
        _ => return Err(bad(
            "The call was cancelled before the user answered, so nothing ran.",
        )),
    };
    let home = s.home.clone();
    let id = conn["id"].as_i64().unwrap();
    let name = conn["name"].as_str().unwrap().to_owned();
    let sql = sql.to_owned();
    let params = params.clone();
    let kind=conn["type"].as_str().unwrap().to_owned();
    let logged = message.clone();
    tokio::task::spawn_blocking(move || {
        if let Err(e) = audit::record_ai(&home,id,&name,&kind,audit::Entry {
            sql:&sql, source:"ai", operation:audit::operation(&sql), params:Some(params),
            status:"blocked", error:Some(&logged), count:None, duration:0, result:None,
        }) { plog!(Warn, "db-ai-tools", "", "Database tool audit write failed: {}",e.1); }
    }).await.map_err(|e| bad(e.to_string()))?;
    Err(bad(message))
}

pub(crate) async fn answer(
    State(s): State<Server>,
    axum::extract::Path(id): axum::extract::Path<String>,
    raw: axum::body::Bytes,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    match answer_write(&s, &id, &raw).await {
        // A late press on a card withdrawn when a message reached its chat (409, naming the card that replaced it).
        Err(Failure(StatusCode::NOT_FOUND, error)) => crate::chat::card_withdrawal::late_press(&s, &id)
            .unwrap_or_else(|| Failure(StatusCode::NOT_FOUND, error).into_response()),
        other => other.into_response(),
    }
}

async fn answer_write(s: &Server, id: &str, raw: &[u8]) -> Reply {
    let id = id.to_owned();
    let body = serde_json::from_slice::<Value>(&raw).unwrap_or_default();
    let required = crate::api::auth_enabled(&s).await;
    let mut store = s.db_approvals.pending.lock().unwrap();
    let gone = || {
        Failure(
            StatusCode::NOT_FOUND,
            "This approval is no longer waiting: it was answered, cancelled or timed out.".into(),
        )
    };
    if !store.writes.contains_key(&id) {
        return Err(gone());
    }
    let approved = body["approved"]
        .as_bool()
        .ok_or_else(|| bad("approved must be true or false"))?;
    let token = s.token.get();
    if approved && !token.is_empty() {
        if let Some((status, message)) =
            super::super::ppm_password::refusal_when(body.get("password"), &token, required)
        {
            return Err(if status == 403 {
                Failure(StatusCode::FORBIDDEN, "Wrong password".into())
            } else {
                Failure(StatusCode::TOO_MANY_REQUESTS, message)
            });
        }
    }
    let w = store.writes.remove(&id).ok_or_else(gone)?;
    if body["from"] == "waiting" {
        store.answered_in_waiting.insert(id.clone());
    }
    w.reply.send(if approved { Decision::Approved } else { Decision::Declined }).map_err(|_| gone())?;
    Ok(api::ok(json!({"approved":approved})))
}
/// What a waiting change shows on the PPM Assistant's Waiting-on-you card, read live from the broker: the SQL is never
/// copied into the card store, so it is not kept after the change ends and Telegram and the Assistant's own tools
/// never read it. Answered through `answer`, the same route the chat's card uses.
pub(crate) async fn details(State(s): State<Server>, axum::extract::Path(id): axum::extract::Path<String>) -> Reply {
    let store = s.db_approvals.pending.lock().unwrap();
    let w = store.writes.get(&id).ok_or_else(|| {
        Failure(StatusCode::NOT_FOUND, "This approval is no longer waiting: it was answered, cancelled or timed out.".into())
    })?;
    Ok(api::ok(json!({"requestId": id, "sessionId": w.session, "expiresAt": w.expires_at, "input": w.input})))
}
pub(super) async fn open_tab(
    s: &Server,
    p: &str,
    session: &str,
    conn: &Value,
    database: Option<&str>,
    sql: &str,
) -> Result<Value, Failure> {
    let id = uuid::Uuid::new_v4().to_string();
    let name = conn["name"].as_str().unwrap_or("");
    let target = database.map(|d|format!("{name} (database {d})")).unwrap_or_else(|| name.to_owned());
    let mut event = json!({"type":"tab_open","requestId":id,"tool":"open_query","query":{"connectionId":conn["id"],"connectionName":name,"dbType":conn["type"],"connectionColor":conn["color"],"sql":sql}});
    if let Some(d) = database { event["query"]["database"]=json!(d); }
    let mut rx=s.chats.open_query_tab(p,session,event).ok_or_else(||bad(format!("No PPM window has this chat open, so nothing was shown. Give the user the SQL to run in a Query tab on {target} themselves.")))?;
    let wait = async {
        while let Ok(result) = rx.recv().await {
            if result["requestId"] == id {
                return Some(result);
            }
        }
        None
    };
    let result = tokio::time::timeout(Duration::from_secs(8), wait)
        .await
        .ok()
        .flatten()
        .ok_or_else(|| {
            bad("The user's device did not confirm within 8 s; the tab may or may not have opened.")
        })?;
    if result["opened"] != true {
        return Err(bad(format!(
            "The user's device could not open the Query tab: {}",
            result["error"].as_str().unwrap_or("it gave no reason")
        )));
    }
    Ok(text_result(&format!("Opened a Query tab on {target} on the user's device, holding the SQL. Nothing ran: the user runs it from the tab."),false))
}

#[cfg(test)]
mod card_end_tests {
    use super::*;
    use crate::chat::card_withdrawal::{resolved_for_test, By};

    async fn pending(s: &Server, session: &str) -> String {
        for _ in 0..500 {
            if let Some((id, _)) = s.db_approvals.pending_cards(session).into_iter().next() {
                return id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("no database card appeared for {session}");
    }

    /// Real case (QL Nxsys, 23/12 10:48 UK): a database change card withdrawn by a message was recorded as the user's
    /// Deny ("Answered in the manager chat", denied). Only the user's answer is recorded as an answer; a card that ends
    /// otherwise is recorded as what happened. Another chat's message never withdraws it.
    #[tokio::test]
    async fn a_database_change_card_ends_as_what_happened_never_as_the_users_deny() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let target = "dddddddd-0000-4000-8000-000000000444";
        let path = proj.to_string_lossy().into_owned();
        crate::api::db(s.clone(), move |db| {
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('proj',?1,0)", [&path])?;
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'proj','Chat','2026-12-23T10:48:00Z')", [target])?;
            Ok(())
        })
        .await
        .unwrap();
        let _handle = s.chats.insert_test_handle(&s, "proj", proj.clone(), target, "thinking");
        // A PPM window has the chat open: the card can be shown.
        let chat = crate::chat::socket::open_for_delivery(s.clone(), "proj".into(), target.into()).await.unwrap();
        let _events = chat.events();
        let conn = json!({"id": 1, "name": "scratch", "type": "sqlite", "group_name": null, "color": null, "readonly": 0});
        let ask_once = |sql: &'static str| {
            let (s2, c2) = (s.clone(), conn.clone());
            tokio::spawn(async move { ask(&s2, "proj", target, &c2, sql, "tidy up", None, &json!({})).await })
        };

        // 1. Another chat's message waits behind the card; the user's own words withdraw it: recorded as withdrawn.
        let task = ask_once("DELETE FROM a");
        let id = pending(&s, target).await;
        let kept = s.card_withdrawals.withdraw_for_message(&s, &[target], By::Session, false);
        assert!(kept.withdrawn.is_empty(), "{kept:?}");
        assert!(s.db_approvals.has(&id), "an AI's message leaves the card waiting");
        assert_eq!(s.card_withdrawals.withdraw_for_message(&s, &[target], By::User, false).withdrawn, vec![id.clone()]);
        let why = task.await.unwrap().unwrap_err().1;
        assert!(why.starts_with("Interrupted: The user wrote to this chat"), "{why}");
        assert_eq!(resolved_for_test(&id), vec![("withdrawn", false)], "a withdrawn card is never the user's Deny");

        // 2. The user denies it: that one is an answer.
        let task = ask_once("DELETE FROM b");
        let id = pending(&s, target).await;
        assert!(answer_write(&s, &id, br#"{"approved":false}"#).await.is_ok());
        assert!(task.await.unwrap().unwrap_err().1.contains("declined"));
        assert_eq!(resolved_for_test(&id), vec![("answered", false)]);

        // 3. The call goes away before anyone answers (its chat stopped): no longer waiting, not denied.
        let task = ask_once("DELETE FROM c");
        let id = pending(&s, target).await;
        task.abort();
        let _ = task.await;
        assert_eq!(resolved_for_test(&id), vec![("request_ended", false)]);

        // 4. Nobody answers within the card's wait (shortened for this chat): expired, never the user's Deny.
        TEST_WAIT_MS.lock().unwrap().insert(target.to_owned(), 300);
        let task = ask_once("DELETE FROM d");
        let id = pending(&s, target).await;
        let why = task.await.unwrap().unwrap_err().1;
        TEST_WAIT_MS.lock().unwrap().remove(target);
        assert!(why.contains("did not answer"), "{why}");
        assert!(!s.db_approvals.has(&id));
        assert_eq!(resolved_for_test(&id), vec![("expired", false)]);

        // 5. The user types a reply instead of answering (a reply that supersedes the chat's approvals): withdrawn, as the
        //    user's words withdraw it anywhere; never "request ended".
        let task = ask_once("DELETE FROM e");
        let id = pending(&s, target).await;
        assert_eq!(crate::chat::card_withdrawal::withdraw_for_typed_reply(&s, &[target]).withdrawn, vec![id.clone()]);
        assert!(task.await.unwrap().unwrap_err().1.starts_with("Interrupted: The user wrote to this chat"));
        assert_eq!(resolved_for_test(&id), vec![("withdrawn", false)]);
    }
}

#[cfg(test)]
mod unattended_tests {
    use super::*;
    use crate::assistant::full_mode::{TurnOrigin, UNATTENDED_REFUSAL};

    const CONN: &str = r#"{"id":1,"name":"main","type":"sqlite","readonly":0}"#;

    /// `db_execute`'s approval in a chat whose running turn `origin` opened, with a browser watching it.
    async fn ask_in(origin: TurnOrigin) -> (tokio::task::JoinHandle<Result<(), Failure>>, broadcast::Receiver<Value>, tempfile::TempDir) {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        s.chats.set_test_origin("demo", "chat-1", Some(origin));
        let rx = s.chats.test_watch("demo", "chat-1");
        let conn: Value = serde_json::from_str(CONN).unwrap();
        let task = tokio::spawn(async move { ask(&s, "demo", "chat-1", &conn, "DELETE FROM users", "tidy up", None, &json!({})).await });
        (task, rx, tmp)
    }

    #[tokio::test]
    async fn a_turn_ppm_opened_with_nobody_in_it_is_refused_with_no_card() {
        for origin in [TurnOrigin::Unattended, TurnOrigin::Watch] {
            let (task, mut rx, _tmp) = ask_in(origin).await;
            let refused = tokio::time::timeout(Duration::from_secs(5), task).await.expect("answered at once").unwrap();
            assert_eq!(refused.unwrap_err().1, UNATTENDED_REFUSAL, "{origin:?}");
            assert!(rx.try_recv().is_err(), "{origin:?}: no card was shown");
        }
    }

    #[tokio::test]
    async fn a_turn_the_user_opened_still_shows_the_card() {
        for origin in [TurnOrigin::Ws, TurnOrigin::Telegram, TurnOrigin::PpmUi] {
            let (task, mut rx, _tmp) = ask_in(origin).await;
            let card = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("a card").unwrap();
            assert_eq!(card["type"], "approval_request", "{origin:?}");
            assert_eq!(card["tool"], "ppm:db_execute", "{origin:?}");
            assert!(!task.is_finished(), "{origin:?}: the call waits for the user's answer");
            task.abort();
        }
    }
}

/// A change asked in a chat that no screen shows: it waits as a Waiting-on-you card in the PPM Assistant and is answered
/// through the broker's one route, so the chat's own card and the Assistant's card can never both take an answer.
#[cfg(test)]
mod no_screen_tests {
    use super::*;
    use crate::assistant::full_mode::{TurnOrigin, UNATTENDED_REFUSAL};
    use crate::database::ppm_password::{reset_for_tests, TEST_LOCK};

    const CONN: &str = r#"{"id":1,"name":"main","type":"sqlite","readonly":0,"group_name":"Staging"}"#;
    const SESSION: &str = "chat-1";

    /// A server whose chat `chat-1` runs a turn `origin` opened, with no screen on it.
    fn rig(origin: TurnOrigin) -> (Server, tempfile::TempDir) {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        s.chats.set_test_origin("demo", SESSION, Some(origin));
        (s, tmp)
    }

    fn ask_sql(s: &Server, sql: &'static str) -> tokio::task::JoinHandle<Result<(), Failure>> {
        let (s, conn) = (s.clone(), serde_json::from_str::<Value>(CONN).unwrap());
        tokio::spawn(async move { ask(&s, "demo", SESSION, &conn, sql, "tidy up", Some(2), &json!({})).await })
    }

    async fn waiting(s: &Server) -> String {
        for _ in 0..500 {
            if let Some((id, _)) = s.db_approvals.pending_cards(SESSION).into_iter().next() {
                return id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("no database card was filed");
    }

    async fn answered(task: tokio::task::JoinHandle<Result<(), Failure>>) -> Result<(), Failure> {
        tokio::time::timeout(Duration::from_secs(5), task).await.expect("the call ended").unwrap()
    }

    #[tokio::test]
    async fn a_change_waits_with_no_screen_and_runs_only_with_the_right_password() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_tests();
        let (s, _tmp) = rig(TurnOrigin::Ws);
        let task = ask_sql(&s, "UPDATE t SET a = 1");
        let id = waiting(&s).await;
        assert!(!task.is_finished(), "the call waits for the user instead of being refused");

        // The chat holds the card as its pending approval, so a screen that opens later shows this one.
        let (_, card) = s.chats.find_pending_card(SESSION, &id).expect("the chat is live");
        let card = card.expect("the card is the chat's pending approval");
        assert_eq!(card["tool"], "ppm:db_execute");
        assert_eq!(card["input"]["sql"], "UPDATE t SET a = 1");

        // What the Waiting-on-you card reads: the whole change, live from the broker.
        let live = details(State(s.clone()), axum::extract::Path(id.clone())).await.unwrap().0["data"].clone();
        assert_eq!(live["input"]["sql"], "UPDATE t SET a = 1");
        assert_eq!(live["input"]["group"], "Staging");
        assert_eq!(live["input"]["expectedRows"], 2);
        assert_eq!(live["input"]["passwordRequired"], true);
        assert!(live["expiresAt"].as_i64().unwrap() > crate::notifications::now_ms());
        assert_eq!(live["sessionId"], SESSION);

        // A missing or wrong password is refused on the server and the change keeps waiting.
        for body in [&br#"{"approved":true}"#[..], br#"{"approved":true,"password":"nope"}"#] {
            assert_eq!(answer_write(&s, &id, body).await.unwrap_err().0, StatusCode::FORBIDDEN);
        }
        assert!(s.db_approvals.has(&id) && !task.is_finished());

        assert!(answer_write(&s, &id, br#"{"approved":true,"password":"test-token"}"#).await.is_ok());
        assert!(answered(task).await.is_ok(), "approved with the right password: the change may run");
        // One request, one answer.
        assert_eq!(answer_write(&s, &id, br#"{"approved":false}"#).await.unwrap_err().0, StatusCode::NOT_FOUND);
        assert_eq!(details(State(s.clone()), axum::extract::Path(id)).await.unwrap_err().0, StatusCode::NOT_FOUND);
        reset_for_tests();
    }

    #[tokio::test]
    async fn declining_or_nobody_answering_refuses_the_change() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_tests();
        let (s, _tmp) = rig(TurnOrigin::Telegram);
        let task = ask_sql(&s, "DELETE FROM t");
        let id = waiting(&s).await;
        assert!(answer_write(&s, &id, br#"{"approved":false}"#).await.is_ok(), "a decline needs no password");
        assert!(answered(task).await.unwrap_err().1.contains("declined"));

        TEST_WAIT_MS.lock().unwrap().insert(SESSION.to_owned(), 300);
        let task = ask_sql(&s, "DELETE FROM u");
        let id = waiting(&s).await;
        let why = answered(task).await.unwrap_err().1;
        TEST_WAIT_MS.lock().unwrap().remove(SESSION);
        assert!(why.contains("did not answer"), "{why}");
        assert!(!s.db_approvals.has(&id), "an expired change takes no answer");
    }

    #[tokio::test]
    async fn a_screen_opening_later_gets_the_same_card_and_no_second_answer() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_tests();
        let (s, _tmp) = rig(TurnOrigin::Ws);
        let task = ask_sql(&s, "DELETE FROM t");
        let id = waiting(&s).await;
        // Only one change may wait per chat, with or without a screen.
        let second = answered(ask_sql(&s, "DELETE FROM other")).await.unwrap_err().1;
        assert!(second.contains("Another change is already waiting"), "{second}");

        let mut screen = s.chats.test_watch("demo", SESSION);
        let (_, card) = s.chats.find_pending_card(SESSION, &id).unwrap();
        assert_eq!(card.expect("the screen reads the pending card")["requestId"], id.as_str());
        assert!(screen.try_recv().is_err(), "no second card was sent to the screen");
        assert_eq!(s.db_approvals.pending_cards(SESSION).len(), 1, "still one request");

        // The first answer, from either card, settles it; the other card's press finds nothing waiting.
        assert!(answer_write(&s, &id, br#"{"approved":false}"#).await.is_ok());
        assert_eq!(answer_write(&s, &id, br#"{"approved":true,"password":"test-token"}"#).await.unwrap_err().0, StatusCode::NOT_FOUND);
        assert!(answered(task).await.unwrap_err().1.contains("declined"));
    }

    #[tokio::test]
    async fn a_turn_nobody_is_in_is_still_refused_with_no_screen() {
        for origin in [TurnOrigin::Unattended, TurnOrigin::Watch] {
            let (s, _tmp) = rig(origin);
            let why = answered(ask_sql(&s, "DELETE FROM t")).await.unwrap_err().1;
            assert_eq!(why, UNATTENDED_REFUSAL, "{origin:?}");
            assert!(s.db_approvals.pending_cards(SESSION).is_empty(), "{origin:?}: nothing was filed");
        }
    }

    /// A chat of no registered project has nobody to show a Waiting-on-you card: with no screen it is refused, and with a
    /// screen the chat's own card is shown as ever. (Its own session id: the owner list is shared by parallel tests.)
    #[tokio::test]
    async fn a_chat_with_no_card_owner_is_refused_with_no_screen_and_asked_with_one() {
        const LONER: &str = "chat-ownerless";
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        s.chats.set_test_origin("demo", LONER, Some(TurnOrigin::Ws));
        crate::assistant::manager_signals::TEST_OWNERLESS.lock().unwrap().insert(LONER.to_owned());
        let ask_loner = || {
            let (s, conn) = (s.clone(), serde_json::from_str::<Value>(CONN).unwrap());
            tokio::spawn(async move { ask(&s, "demo", LONER, &conn, "DELETE FROM t", "tidy up", None, &json!({})).await })
        };
        let why = answered(ask_loner()).await.unwrap_err().1;
        assert!(why.contains("not open in PPM's web UI"), "{why}");
        assert!(s.db_approvals.pending_cards(LONER).is_empty(), "nothing was filed");

        let _screen = s.chats.test_watch("demo", LONER);
        let task = ask_loner();
        for _ in 0..500 {
            if !s.db_approvals.pending_cards(LONER).is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(s.db_approvals.pending_cards(LONER).len(), 1, "a screen on the chat is asked as ever");
        task.abort();
        crate::assistant::manager_signals::TEST_OWNERLESS.lock().unwrap().remove(LONER);
    }

    /// Nobody is told of an extension's or an internal turn's card, so with no screen it is refused as before.
    #[tokio::test]
    async fn a_turn_whose_cards_nobody_is_told_of_is_refused_with_no_screen() {
        for origin in [TurnOrigin::Extension, TurnOrigin::Internal] {
            let (s, _tmp) = rig(origin);
            let why = answered(ask_sql(&s, "DELETE FROM t")).await.unwrap_err().1;
            assert!(why.contains("not open in PPM's web UI"), "{origin:?}: {why}");
            assert!(s.db_approvals.pending_cards(SESSION).is_empty(), "{origin:?}: nothing was filed");
        }
    }
}
