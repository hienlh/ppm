//! The live wiring of deferred cards (`deferred.rs`, TS `deferred-approvals-live.ts`, `deferred-script-proposal.ts`):
//!
//! - kept in the file beside the database the server runs on;
//! - shown: every device showing the chat refreshes its list (`deferred-approvals:changed` on `/ws/global`), and the
//!   chat's server listeners hear `PpmOnlyCardShown` with kind `review_in_ppm` — the PPM Assistant and Telegram then carry
//!   it as a card answered only in PPM, with a link to the chat;
//! - left: `ApprovalResolved`, which takes that card off the Assistant and Telegram;
//! - told: the outcome goes into the asking chat as PPM's own message, which waits for a running turn to end and opens
//!   its own. That turn is unattended (`TurnOrigin::Unattended`, TS `markTurnUnattended`): nothing in it may ask the user
//!   for anything, since nobody may be there.

use super::deferred::{self, Answered, BoxFut, Env, Execution, FileStore, NewCard, Proposed, Record, Status, Store};
use crate::{
    api::{self, Failure, Reply},
    assistant::telegram::ports::{self, Lifecycle},
    chat::socket,
    schedules::{proposals, view},
    Server,
};
use axum::{
    extract::{Query, State},
    http::StatusCode,
};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};

/// Client ids of the outcome messages, so a trace or a test can tell them apart.
const RESULT_ID_PREFIX: &str = "deferred-result-";

pub(crate) struct LiveEnv {
    s: Server,
    store: FileStore,
}

impl LiveEnv {
    pub(crate) fn arc(s: &Server) -> Arc<dyn Env> {
        let db_file = crate::storage::db_file_name(s.profile_name()).unwrap_or_else(|_| "ppm-rs.db".into());
        Arc::new(Self { s: s.clone(), store: FileStore(deferred::file_for(&s.home, &db_file)) })
    }
}

fn broadcast(s: &Server, r: &Record) {
    let _ = s.events.send(
        json!({"type": deferred::CHANGED_EVENT, "projectName": r.project_name, "sessionId": r.session_id}).to_string(),
    );
}

/// A deferred card as an ordinary approval card of its chat: the server's own summary without `reviewInPpm`, so it can
/// be allowed away from PPM (only when the user chose that).
fn approval_card(r: &Record) -> Value {
    let mut summary = r.input["summary"].clone();
    if let Some(map) = summary.as_object_mut() {
        map.remove("reviewInPpm");
    }
    json!({"requestId": r.id, "tool": "ppm:schedule_script", "input": {}, "summary": summary})
}

/// Whether a press away from PPM (Telegram) in chat `session_id` may answer deferred card `id`: the card still waits, it
/// belongs to that chat, and an Allow needs a card that shows all that runs. The same checks an ordinary approval card
/// gets in `chat_control`, so this answer does not rest on the showing surface alone.
pub(crate) fn may_answer_away(s: &Server, session_id: &str, id: &str, approved: bool) -> bool {
    let env = LiveEnv::arc(s);
    s.deferred.waiting_record(env.as_ref(), id).is_some_and(|r| {
        env.canonical(&r.session_id) == env.canonical(session_id)
            && (!approved || crate::assistant::telegram::deciding_input::deciding_input(&approval_card(&r)).complete)
    })
}

/// What the card asked for, as the chat is reminded of it.
fn what(r: &Record) -> String {
    match (r.kind.as_str(), r.payload["proposal"]["name"].as_str()) {
        ("create_script", Some(name)) => format!("the script schedule \"{name}\" you proposed"),
        ("create_script", None) => "the script schedule you proposed".into(),
        _ => "the request you made".into(),
    }
}


impl Env for LiveEnv {
    fn store(&self) -> &dyn Store {
        &self.store
    }
    fn now(&self) -> i64 {
        crate::notifications::now_ms()
    }
    fn canonical(&self, session_id: &str) -> String {
        let assistant = self.s.chats.assistant_canonical(session_id);
        if assistant != session_id {
            return assistant;
        }
        self.s.chats.canonical_of(session_id)
    }
    fn execute(&self, r: Record) -> BoxFut<Execution> {
        let s = self.s.clone();
        Box::pin(async move {
            if r.kind != "create_script" {
                return Execution { status: Status::Failed, message: format!("PPM does not know how to carry out a \"{}\" card.", r.kind) };
            }
            execute_script(&s, &r).await
        })
    }
    fn shown(&self, r: &Record) {
        broadcast(&self.s, r);
        if let Some(p) = ports::get() {
            // The user chose to allow script schedules from Telegram too (`full_mode_options::TELEGRAM_SCRIPTS`, off by
            // default): the card goes out as an ordinary approval with its whole summary, so Telegram offers Allow.
            use crate::assistant::full_mode_options::{on_now_blocking, TELEGRAM_SCRIPTS};
            if on_now_blocking(&self.s, TELEGRAM_SCRIPTS) {
                let _ = p.lifecycle.send(Lifecycle::ApprovalShown {
                    session_id: r.session_id.clone(),
                    request_id: r.id.clone(),
                    card: approval_card(r),
                });
                return;
            }
            let title = r.input["summary"]["headline"].as_str().map(str::to_owned);
            let _ = p.lifecycle.send(Lifecycle::PpmOnlyCardShown {
                session_id: r.session_id.clone(),
                request_id: r.id.clone(),
                kind: "review_in_ppm",
                title,
            });
        }
    }
    fn resolved(&self, r: &Record, approved: bool, reason: &str) {
        broadcast(&self.s, r);
        if let Some(p) = ports::get() {
            let _ = p.lifecycle.send(Lifecycle::ApprovalResolved {
                session_id: r.session_id.clone(),
                request_id: r.id.clone(),
                approved,
                reason: if reason == "expired" { "expired" } else { "answered" }.into(),
                by: None,
                answers: None,
            });
        }
    }
    fn tell(&self, r: Record, text: String) -> BoxFut<Result<(), String>> {
        let s = self.s.clone();
        Box::pin(async move {
            let message = format!("PPM, about {} (its card was shown at {}): {text}", what(&r), crate::design_crud::jsdate::iso(r.created_at));
            send_ppm_notice(&s, &r.project_name, &r.session_id, &r.provider_id, &message).await
        })
    }
}

/// Tells a chat, as a message from PPM, how one of its deferred cards ended. The turn it opens is PPM's, with nobody in it.
async fn send_ppm_notice(s: &Server, project: &str, session: &str, provider: &str, message: &str) -> Result<(), String> {
    let chat = if project == crate::assistant::sessions::PROJECT {
        socket::open_assistant(s.clone(), session.to_owned(), provider).await
    } else {
        // The chat's own row id: a provider may have renamed it since the card was made.
        let (p, id) = (project.to_owned(), session.to_owned());
        let original = api::db(s.clone(), move |db| super::original(db, &p, &id)).await.ok().flatten().unwrap_or_else(|| session.to_owned());
        socket::open_for_delivery_provider(s.clone(), project.to_owned(), original, provider).await
    }
    .map_err(|e| e.1)?;
    chat.submit(json!({
        "type": "message",
        "clientMessageId": format!("{RESULT_ID_PREFIX}{}", uuid::Uuid::new_v4()),
        "content": message,
        "priority": "later",
        "_systemTurn": true,
        "_unattendedTurn": true,
    }))
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// The same schedule proposed again while its card waits gets that card, not a second: everything the card shows
/// counts, the folder included (TS `scriptProposalDedupeKey`).
pub(crate) fn dedupe_key(p: &proposals::ScriptScheduleProposal, provider_id: &str) -> String {
    let shown = json!({
        "name": p.name, "mode": p.mode, "cron": p.cron, "timezone": p.timezone, "script": p.script, "inputs": p.inputs,
        "inputValues": p.input_values, "timeoutMs": p.timeout_ms, "permissionMode": p.permission_mode,
        "folder": p.project.path, "file": p.file, "providerId": provider_id,
    });
    proposals::sha256_of(shown.to_string().as_bytes())
}

/// Keeps a script schedule proposal as a deferred card and answers at once (TS `deferredApprovals.propose`).
pub(crate) fn propose_script(
    s: &Server,
    session: &str,
    project_name: &str,
    project_path: &str,
    provider_id: &str,
    card: Value,
    proposal: &proposals::ScriptScheduleProposal,
    default_provider: &str,
) -> Proposed {
    s.deferred.propose(
        LiveEnv::arc(s),
        NewCard {
            session_id: session.to_owned(),
            project_name: project_name.to_owned(),
            project_path: project_path.to_owned(),
            provider_id: provider_id.to_owned(),
            kind: "create_script".into(),
            input: card,
            payload: json!({"proposal": proposal, "providerId": default_provider}),
            dedupe_key: dedupe_key(proposal, default_provider),
        },
    )
}

/// Carries out an allowed `create_script` card. Allowing re-checks everything the card was built on, as the held call used
/// to right after the answer: the project folder must still be registered, the file it came from and the default
/// provider unchanged. Only then is the very proposal the card showed saved.
async fn execute_script(s: &Server, r: &Record) -> Execution {
    let parsed = serde_json::from_value::<proposals::ScriptScheduleProposal>(r.payload["proposal"].clone());
    let (Ok(proposal), Some(shown_provider)) = (parsed, r.payload["providerId"].as_str().map(str::to_owned)) else {
        return Execution { status: Status::Failed, message: "The stored proposal is unreadable, so nothing was created. Propose it again.".into() };
    };
    let name = format!("\"{}\"", proposal.name);
    let folder = proposal.project.path.clone();
    let (registered, now_provider) = api::db(s.clone(), move |db| {
        let mut q = db.prepare("SELECT path FROM projects")?;
        let paths = q.query_map([], |row| row.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
        Ok((paths.iter().any(|p| same_folder(p, &folder)), view::default_provider(db)))
    })
    .await
    .unwrap_or((false, String::new()));
    if !registered {
        return Execution {
            status: Status::Stale,
            message: format!("The user allowed the script schedule {name}, but its project folder is no longer registered in PPM, so nothing was created."),
        };
    }
    if let Some(stale) = proposals::proposal_stale_reason_in(&proposal, &shown_provider, &now_provider, &[proposal.project.path.clone()]) {
        return Execution {
            status: Status::Stale,
            message: format!("The user allowed the script schedule {name}, but it no longer matches what the card showed: {stale} Nothing was created; propose it again if it is still wanted."),
        };
    }
    let (home, created_by, for_db) = (s.home.clone(), r.session_id.clone(), proposal.clone());
    let saved = api::db(s.clone(), move |db| Ok(proposals::create_proposed_schedule(db, &home, &for_db, &shown_provider, Some(&created_by))))
        .await
        .unwrap_or_else(|e| Err(e.1));
    let row = match saved {
        Ok(row) => row,
        Err(e) => return Execution { status: Status::Failed, message: format!("The user allowed the script schedule {name}, but it could not be saved: {e}") },
    };
    crate::schedules::announce(s);
    s.schedules.rearm();
    let when = if row["mode"] == "always-on" {
        "it runs always on".to_owned()
    } else {
        let zone = row["timezone"].as_str().filter(|z| !z.is_empty()).map(|z| format!(" ({z})")).unwrap_or_default();
        let next = row["next_fire_at"].as_str().unwrap_or("not scheduled yet");
        format!("cron {}{zone}, next run {next}", row["cron_expr"].as_str().unwrap_or(""))
    };
    Execution {
        status: Status::Allowed,
        message: format!(
            "The user allowed the script schedule {name}. It was created as schedule #{} in project \"{}\" and is on: {when}. Its log is in Settings → Schedules. Pause it with session_schedule_set_enabled, never by deleting and creating it again.",
            row["id"], proposal.project.name
        ),
    }
}

fn same_folder(a: &str, b: &str) -> bool {
    let norm = |p: &str| std::fs::canonicalize(p).unwrap_or_else(|_| std::path::PathBuf::from(p.trim_end_matches('/')));
    if cfg!(windows) {
        norm(a).to_string_lossy().to_lowercase() == norm(b).to_string_lossy().to_lowercase()
    } else {
        norm(a) == norm(b)
    }
}

/// `POST /api/sessions-collab/approvals/:id` for a deferred card: nothing waits on it, so it is answered here and carried
/// out now; the asking chat hears the outcome as a message from PPM.
pub(crate) async fn answer(s: &Server, id: &str, body: &Value) -> Reply {
    let answer = body["answer"].as_str().unwrap_or("");
    if !matches!(answer, "allow_once" | "deny") {
        return Err(api::bad("answer must be one of: allow_once, deny"));
    }
    match s.deferred.answer(LiveEnv::arc(s), id, answer == "allow_once").await {
        Answered::Done { status, message } => Ok(api::ok(json!({"answer": answer, "status": status.as_str(), "message": message}))),
        Answered::Refused { status, error } => Err(Failure(StatusCode::from_u16(status).unwrap_or(StatusCode::CONFLICT), error)),
    }
}

/// `GET /api/sessions-collab/deferred?session=<id>`: the deferred cards waiting in one chat, oldest first, for the bar
/// above its composer.
pub(crate) async fn list(State(s): State<Server>, Query(q): Query<HashMap<String, String>>) -> Reply {
    let session = q.get("session").map(String::as_str).unwrap_or("");
    let valid = (8..=64).contains(&session.len()) && session.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b));
    if !valid {
        return Err(api::bad("session must be a session id"));
    }
    let asked = session.to_owned();
    let ids = api::db(s.clone(), move |db| Ok(view::chat_ids(db, &asked)?)).await?;
    let env = LiveEnv::arc(&s);
    Ok(api::ok(json!({"cards": s.deferred.list_for_ids(env.as_ref(), &ids)})))
}

/// What a chat is told when the record of its deferred card is gone (the file lost, restored or unreadable).
pub(crate) const LOST_CARD_NOTICE: &str = "its record was lost (PPM could not read it back), so it no longer waits and nothing will be created from it. Propose it again if it is still wanted.";

/// A chat whose deferred card lost its record, and what it is told.
#[derive(Debug, PartialEq)]
struct LostCard {
    project: String,
    session: String,
    provider: String,
    message: String,
}

/// Server start: deferred cards are armed again (overdue ones expire, and their chats are told), then the Assistant's
/// mirrors of cards that no longer wait are closed (TS `startDeferredApprovals`).
pub(crate) fn start(s: &Server) {
    let env = LiveEnv::arc(s);
    s.deferred.start(env.clone());
    let server = s.clone();
    close_stale_mirrors(s, |id| s.deferred.known(env.as_ref(), id), move |lost| {
        let s = server.clone();
        tokio::spawn(async move {
            if let Err(e) = send_ppm_notice(&s, &lost.project, &lost.session, &lost.provider, &lost.message).await {
                plog!(Warn, "deferred-approvals", "", "session {}: could not be told its deferred card's record is gone: {e}", lost.session);
            }
        });
    });
}

/// TS `startDeferredApprovals` (847114cfa, cdd6ad077). The cards file is not in `ppm backup` and an unreadable one is set
/// aside, so a card can be lost; its Assistant mirror would then wait forever on the desk. Each mirror of a deferred card
/// that no longer waits is closed: one the store knows as decided was told already and just closes, while one it no
/// longer knows lost its record, and the chat that proposed it was promised a message, so `tell` hears of it. A mirror
/// moves from `open` by compare-and-set, so a second start finds it closed and tells nobody again.
///
/// Two cases are not a lost record. A store that could not be read says nothing about any card, so every mirror stays
/// open for the next start to check. And a record is cleared a week after its card was decided
/// ([`deferred::KEEP_DECIDED_MS`]), never sooner, so a mirror that old whose record is gone belongs to a card decided
/// long ago: it closes with no message (its chat was told when it was decided). Past that week a record lost before
/// its card was decided looks the same, and is treated the same way; that card stopped waiting days ago either way.
fn close_stale_mirrors(s: &Server, known: impl Fn(&str) -> Result<Option<bool>, String>, tell: impl Fn(LostCard)) {
    let closed = crate::storage::open_known(&s.home, Some(s.db_id))
        .map_err(|e| e.to_string())
        .and_then(|mut db| close_stale_mirrors_in(&mut db, crate::notifications::now_ms(), known).map_err(|e| e.to_string()));
    let (closed, lost) = match closed {
        Ok(found) => found,
        Err(e) => {
            plog!(Warn, "deferred-approvals", "", "mirrors of lost deferred cards not checked: {e}");
            return;
        }
    };
    for (card, waiting_moved) in closed {
        let s = s.clone();
        tokio::spawn(async move { crate::assistant::card_store::announce(&s, &card, waiting_moved, "changed").await });
    }
    lost.into_iter().for_each(tell);
}

fn close_stale_mirrors_in(
    db: &mut rusqlite::Connection,
    now: i64,
    known: impl Fn(&str) -> Result<Option<bool>, String>,
) -> rusqlite::Result<(Vec<(Value, bool)>, Vec<LostCard>)> {
    let rows: Vec<(String, Option<String>, String, Option<String>, i64)> = {
        let mut q = db.prepare("SELECT id, session_id, title, payload_json, created_at FROM assistant_cards WHERE status='open' AND kind='approval' ORDER BY created_at, rowid")?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let (mut closed, mut lost_cards) = (Vec::new(), Vec::new());
    for (id, session, title, payload, created_at) in rows {
        let payload: Value = payload.and_then(|p| serde_json::from_str(&p).ok()).unwrap_or(Value::Null);
        let Some(request) = payload["requestId"].as_str().filter(|r| !r.is_empty()) else { continue };
        if payload["answerInPpm"] != "review_in_ppm" {
            continue;
        }
        let (lost, note) = match known(request) {
            Err(e) => {
                plog!(Warn, "deferred-approvals", "", "card {id}: mirror of deferred card {request} left open, its store was not read: {e}");
                continue;
            }
            Ok(Some(true)) => continue,
            Ok(Some(false)) => (false, "This card ended while PPM was down."),
            Ok(None) if now - created_at >= deferred::KEEP_DECIDED_MS => {
                (false, "This card was decided over a week ago and its record has since been cleared.")
            }
            Ok(None) => (true, "This card's record was lost, so it no longer waits and nothing will be created from it."),
        };
        let answer = json!({"by": "ppm", "channel": "ppm", "at": now, "note": note});
        let moved = crate::assistant::card_store::cas(db, &id, "open", "resolved", Some(&answer), now)?;
        if !moved.ok {
            continue;
        }
        plog!(Info, "deferred-approvals", "", "card {id}: mirror of {} deferred card {request} closed", if lost { "lost" } else { "ended" });
        if let Some(card) = moved.card {
            closed.push((card, moved.waiting_moved));
        }
        let Some(session) = session.filter(|s| !s.is_empty() && lost) else { continue };
        let provider = payload["chat"]["providerId"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| crate::notifications::dispatcher::provider_of(db, &session))
            .unwrap_or_else(|| "claude".into());
        lost_cards.push(LostCard {
            project: payload["projectName"].as_str().unwrap_or("").to_owned(),
            session,
            provider,
            message: format!("PPM, about the card you proposed earlier (\"{title}\"): {LOST_CARD_NOTICE}"),
        });
    }
    Ok((closed, lost_cards))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With "Allow script schedules from Telegram" on, a deferred card goes out as an ordinary approval: the server's own
    /// summary, whole script included, without `reviewInPpm`, under the card's own id, so a press can answer it.
    #[test]
    fn a_deferred_card_offered_off_ppm_carries_its_whole_summary_without_review_in_ppm() {
        let record: Record = serde_json::from_value(json!({
            "id": "deferred-1", "sessionId": "chat-1", "projectName": "web", "kind": "create_script",
            "input": {"summary": {"headline": "Create the script schedule \"Watch\"", "body": {"format": "code", "text": "echo hi"},
                "facts": [{"label": "Runs", "value": "every hour"}], "reviewInPpm": "only in PPM"}},
            "status": "waiting", "createdAt": 1, "expiresAt": 2
        }))
        .unwrap();
        let card = approval_card(&record);
        assert_eq!(card["requestId"], "deferred-1");
        assert!(card["summary"].get("reviewInPpm").is_none());
        assert_eq!(card["summary"]["body"]["text"], "echo hi");
        let deciding = crate::assistant::telegram::deciding_input::deciding_input(&card);
        assert!(deciding.complete, "nothing left that only PPM may allow");
        assert_eq!(deciding.text, "echo hi");
        // The record itself is untouched: PPM's own card still says it is allowed only in PPM.
        assert_eq!(record.input["summary"]["reviewInPpm"], "only in PPM");
    }

    /// A press away from PPM answers a deferred card only from the chat it belongs to, and only while it waits.
    #[tokio::test]
    async fn a_deferred_card_is_answered_away_only_from_its_own_chat_while_it_waits() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        let made = s.deferred.propose(
            LiveEnv::arc(&s),
            NewCard {
                session_id: "chat-1".into(),
                project_name: "web".into(),
                project_path: tmp.path().to_string_lossy().into_owned(),
                provider_id: "claude".into(),
                kind: "create_script".into(),
                input: json!({"summary": {"headline": "Create the script schedule \"Watch\"", "body": {"format": "code", "text": "echo hi"}, "reviewInPpm": "only in PPM"}}),
                payload: json!({}),
                dedupe_key: "watch".into(),
            },
        );
        let id = match &made {
            Proposed::Made { id, .. } => id.clone(),
            other => panic!("not made: {other:?}"),
        };
        assert!(may_answer_away(&s, "chat-1", &id, true), "its own chat may allow it: the card shows the whole script");
        assert!(may_answer_away(&s, "chat-1", &id, false));
        assert!(!may_answer_away(&s, "chat-2", &id, true), "another chat's press");
        assert!(!may_answer_away(&s, "chat-2", &id, false));
        assert!(!may_answer_away(&s, "", &id, false), "a press that names no chat");
        assert!(!may_answer_away(&s, "chat-1", "deferred-00000000-0000-0000-0000-000000000000", false), "a card PPM does not know");
    }

    fn mirror(db: &rusqlite::Connection, id: &str, request: &str, session: &str) {
        mirror_at(db, id, request, session, crate::notifications::now_ms() - 60_000);
    }
    fn mirror_at(db: &rusqlite::Connection, id: &str, request: &str, session: &str, created_at: i64) {
        let payload = json!({"requestId": request, "answerInPpm": "review_in_ppm", "projectName": "web", "chat": {"title": "Manager", "providerId": "codex"}});
        db.execute(
            "INSERT INTO assistant_cards(id,kind,session_id,title,body,payload_json,status,wake,created_at,updated_at) VALUES(?1,'approval',?2,'Create the script schedule \"Watch\"','',?3,'open','none',?4,?4)",
            rusqlite::params![id, session, payload.to_string(), created_at],
        )
        .unwrap();
    }
    fn status(db: &rusqlite::Connection, id: &str) -> (String, Value) {
        db.query_row("SELECT status, answer_json FROM assistant_cards WHERE id=?1", [id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?.map(|a| serde_json::from_str(&a).unwrap()).unwrap_or(Value::Null)))
        })
        .unwrap()
    }

    #[tokio::test]
    async fn a_lost_cards_chat_is_told_once_however_often_ppm_starts() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        mirror(&db, "card-lost", "deferred-lost", "chat-lost-1");
        mirror(&db, "card-ended", "deferred-ended", "chat-ended-1");
        mirror(&db, "card-waiting", "deferred-waiting", "chat-waiting-1");
        let known = |id: &str| match id {
            "deferred-ended" => Ok(Some(false)),
            "deferred-waiting" => Ok(Some(true)),
            _ => Ok(None),
        };
        let told = std::sync::Mutex::new(Vec::new());
        for _ in 0..2 {
            close_stale_mirrors(&s, known, |lost| told.lock().unwrap().push(lost));
        }
        let told = told.into_inner().unwrap();
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(told[0].session, "chat-lost-1");
        assert_eq!((told[0].project.as_str(), told[0].provider.as_str()), ("web", "codex"));
        assert_eq!(told[0].message, format!(r#"PPM, about the card you proposed earlier ("Create the script schedule "Watch""): {LOST_CARD_NOTICE}"#));
        let (lost, lost_answer) = status(&db, "card-lost");
        assert_eq!((lost.as_str(), lost_answer["note"].as_str()), ("resolved", Some("This card's record was lost, so it no longer waits and nothing will be created from it.")));
        let (ended, ended_answer) = status(&db, "card-ended");
        assert_eq!((ended.as_str(), ended_answer["note"].as_str()), ("resolved", Some("This card ended while PPM was down.")));
        assert_eq!(status(&db, "card-waiting").0, "open", "a card still waiting keeps its mirror");
    }

    #[tokio::test]
    async fn a_store_that_could_not_be_read_leaves_every_mirror_open_and_tells_nobody() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        mirror(&db, "card-a", "deferred-a", "chat-a");
        mirror_at(&db, "card-old", "deferred-old", "chat-old", 1);
        let told = std::sync::Mutex::new(Vec::new());
        close_stale_mirrors(&s, |_| Err("Input/output error (os error 5)".into()), |lost| told.lock().unwrap().push(lost));
        assert!(told.into_inner().unwrap().is_empty());
        assert_eq!(status(&db, "card-a").0, "open");
        assert_eq!(status(&db, "card-old").0, "open");
    }

    #[tokio::test]
    async fn a_mirror_older_than_a_decided_records_keep_closes_as_cleared_not_lost() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        let now = crate::notifications::now_ms();
        mirror_at(&db, "card-old", "deferred-old", "chat-old", now - deferred::KEEP_DECIDED_MS - 60_000);
        // Six days old: its record cannot have been cleared yet, so its absence is a loss.
        mirror_at(&db, "card-recent", "deferred-recent", "chat-recent", now - deferred::KEEP_DECIDED_MS + 24 * 60 * 60_000);
        let told = std::sync::Mutex::new(Vec::new());
        close_stale_mirrors(&s, |_| Ok(None), |lost| told.lock().unwrap().push(lost));
        let told = told.into_inner().unwrap();
        assert_eq!(told.iter().map(|t| t.session.as_str()).collect::<Vec<_>>(), vec!["chat-recent"]);
        let (old, old_answer) = status(&db, "card-old");
        assert_eq!((old.as_str(), old_answer["note"].as_str()), ("resolved", Some("This card was decided over a week ago and its record has since been cleared.")));
        let (recent, recent_answer) = status(&db, "card-recent");
        assert_eq!((recent.as_str(), recent_answer["note"].as_str()), ("resolved", Some("This card's record was lost, so it no longer waits and nothing will be created from it.")));
    }
}
