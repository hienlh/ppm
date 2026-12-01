use super::*;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

#[derive(Default)]
struct Pending {
    writes: HashMap<String, (String, oneshot::Sender<bool>)>,
    failures: u8,
    lock_until: Option<Instant>,
}
#[derive(Clone, Default)]
pub(crate) struct Broker(Arc<Mutex<Pending>>);
struct Slot<'a> {
    s: &'a Server,
    project: &'a str,
    session: &'a str,
    id: String,
    approved: bool,
}
impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.s
            .db_approvals
            .0
            .lock()
            .unwrap()
            .writes
            .remove(&self.id);
        self.s
            .chats
            .finish_db_card(self.project, self.session, &self.id, self.approved);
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
) -> Result<(), Failure> {
    if reason.encode_utf16().count() > 2000 {
        return Err(bad(
            "`reason` is longer than 2000 characters; say it in a sentence or two.",
        ));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let (send, recv) = oneshot::channel();
    {
        let mut store = s.db_approvals.0.lock().unwrap();
        if store.writes.values().any(|(key, _)| key == session) {
            return Err(bad("Another change is already waiting for the user's approval in this chat; wait for its answer, then call again."));
        }
        store.writes.insert(id.clone(), (session.to_owned(), send));
    }
    let mut guard = Slot {
        approved: false,
        s,
        project,
        session,
        id: id.clone(),
    };
    let mut input = json!({"connectionId":conn["id"],"connectionName":conn["name"],"dbType":conn["type"],"group":conn["group_name"],"color":conn["color"],"readonly":conn["readonly"]==1,"sql":sql,"reason":reason,"passwordRequired":!s.token.is_empty()});
    if let Some(n) = expected {
        input["expectedRows"] = json!(n);
    }
    if !s.chats.show_db_card(
        project,
        session,
        json!({"type":"approval_request","requestId":id,"tool":"ppm:db_execute","input":input}),
    ) {
        return Err(bad("This chat is not open in PPM's web UI, so the user cannot be asked to approve the change. Nothing ran; give the user the SQL to run themselves."));
    }
    match tokio::time::timeout(Duration::from_secs(1800), recv).await {
        Ok(Ok(true)) => {
            guard.approved = true;
            Ok(())
        }
        Ok(Ok(false)) => Err(bad("The user declined the change, so nothing ran.")),
        Err(_) => Err(bad(
            "The user did not answer within 30 minutes, so nothing ran.",
        )),
        _ => Err(bad(
            "The call was cancelled before the user answered, so nothing ran.",
        )),
    }
}

pub(crate) async fn answer(
    State(s): State<Server>,
    axum::extract::Path(id): axum::extract::Path<String>,
    raw: axum::body::Bytes,
) -> Reply {
    let body = serde_json::from_slice::<Value>(&raw).unwrap_or_default();
    let mut store = s.db_approvals.0.lock().unwrap();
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
    if approved && !s.token.is_empty() {
        let now = Instant::now();
        let locked = |until: Instant| {
            Failure(
                StatusCode::TOO_MANY_REQUESTS,
                format!(
                    "Too many wrong PPM passwords. Try again in {} min.",
                    until.duration_since(now).as_secs().div_ceil(60).max(1)
                ),
            )
        };
        if let Some(until) = store.lock_until.filter(|x| *x > now) {
            return Err(locked(until));
        }
        use sha2::{Digest, Sha256};
        let correct = body["password"]
            .as_str()
            .filter(|p| !p.is_empty() && p.len() <= 1000)
            .is_some_and(|p| {
                let a = Sha256::digest(p);
                let b = Sha256::digest(s.token.as_bytes());
                a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
            });
        if !correct {
            store.failures += 1;
            if store.failures >= 5 {
                let until = now + Duration::from_secs(300);
                store.lock_until = Some(until);
                store.failures = 0;
                return Err(locked(until));
            }
            return Err(Failure(StatusCode::FORBIDDEN, "Wrong password".into()));
        }
        store.failures = 0;
    }
    let (_, reply) = store.writes.remove(&id).ok_or_else(gone)?;
    reply.send(approved).map_err(|_| gone())?;
    Ok(api::ok(json!({"approved":approved})))
}
pub(super) async fn open_tab(
    s: &Server,
    p: &str,
    session: &str,
    conn: &Value,
    sql: &str,
) -> Result<Value, Failure> {
    let id = uuid::Uuid::new_v4().to_string();
    let name = conn["name"].as_str().unwrap_or("");
    let event = json!({"type":"tab_open","requestId":id,"tool":"open_query","query":{"connectionId":conn["id"],"connectionName":name,"dbType":conn["type"],"connectionColor":conn["color"],"sql":sql}});
    let mut rx=s.chats.open_query_tab(p,session,event).ok_or_else(||bad(format!("No PPM window has this chat open, so nothing was shown. Give the user the SQL to run in a Query tab on {name} themselves.")))?;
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
    Ok(text_result(&format!("Opened a Query tab on {name} on the user's device, holding the SQL. Nothing ran: the user runs it from the tab."),false))
}
