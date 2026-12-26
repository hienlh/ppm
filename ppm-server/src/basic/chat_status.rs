//! Chat routes that are not scoped to one project: every chat with a turn in flight, and every recent chat's status.
//!
//! Exact port of pinned TS (`b22b8718`):
//! - `src/server/routes/chat-global.ts` (`GET /api/chat/sessions/running`, `GET /api/chat/sessions/status`)
//! - `src/services/chat-session-status.service.ts` (`listChatSessionStatus`, `OTHER_PROCESS_GRACE_MS`)
//! - `src/services/chat-session-status-sources.ts` (`chatSessionStatusSources`)
//!
//! Assembled from `session-trace.db` (recent traces + turn outcome/timestamps), `ppm.db` (session
//! project/provider/title/unread metadata + migration links), and in-memory live chat handles + active
//! trace runs. Never reads a transcript file and never marks anything read.
use super::query_first;
use super::settings_config::js_number;
use crate::api::{bad, ok, Failure, Reply};
use crate::chat::socket::LiveSessionState;
use crate::session_trace::{self, RecentTrace, TraceTurnOutcome, TraceTurnStatus};
use crate::Server;
use axum::{
    extract::{RawQuery, State},
    routing::get,
    Router,
};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/chat/sessions/running", get(running))
        .route("/api/chat/sessions/status", get(status))
}

async fn running(State(s): State<Server>) -> Reply {
    Ok(ok(json!(s.chats.running(None))))
}

const DEFAULT_HOURS: f64 = 336.0;
const MAX_HOURS: f64 = 2160.0;

/// A turn whose rows stop mid-turn with nothing in this process running it is still called
/// running for this long after its newest row (`ppm chat` and other processes write to the same trace).
pub(crate) const OTHER_PROCESS_GRACE_MS: i64 = 2 * 60_000;

fn iso(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms)
        .map(|t| t.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .unwrap_or_default()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SessionMetaRow {
    pub session_id: String,
    pub project_name: Option<String>,
    pub provider_id: Option<String>,
    pub unread_type: Option<String>,
    pub title: Option<String>,
}

pub(crate) trait ChatSessionStatusDeps {
    fn now(&self) -> i64;
    fn recent_traces(&self, since_ms: i64) -> Vec<RecentTrace>;
    fn turn_status(&self, trace_id: &str) -> TraceTurnStatus;
    fn current_session_id(&self, trace_id: &str) -> String;
    fn metadata(&self, session_ids: &[String]) -> HashMap<String, SessionMetaRow>;
    fn registered_projects(&self) -> HashSet<String>;
    fn live_state(&self) -> HashMap<String, LiveSessionState>;
    fn is_turn_running(&self, id: &str) -> bool;
}

fn last_turn_of(
    status: &TraceTurnStatus,
    running: bool,
    now: i64,
    updated_at: i64,
) -> Option<Value> {
    if running {
        let at = status.last.as_ref().map_or(updated_at, TraceTurnOutcome::at);
        return Some(json!({"outcome": "running", "at": iso(at)}));
    }
    let last = status.last.as_ref()?;
    match last {
        TraceTurnOutcome::Unfinished { at } if now - updated_at < OTHER_PROCESS_GRACE_MS => {
            Some(json!({"outcome": "running", "at": iso(*at)}))
        }
        TraceTurnOutcome::Done { at } => Some(json!({"outcome": "done", "at": iso(*at)})),
        TraceTurnOutcome::Cancelled { at } => Some(json!({"outcome": "cancelled", "at": iso(*at)})),
        TraceTurnOutcome::Error { at, message, subtype } => {
            let mut m = Map::new();
            m.insert("outcome".into(), json!("error"));
            m.insert("at".into(), json!(iso(*at)));
            m.insert("message".into(), json!(message));
            if let Some(sub) = subtype.as_deref().filter(|s| !s.is_empty()) {
                m.insert("subtype".into(), json!(sub));
            }
            Some(Value::Object(m))
        }
        TraceTurnOutcome::MaxTurns { at, message, subtype } => {
            let mut m = Map::new();
            m.insert("outcome".into(), json!("max_turns"));
            m.insert("at".into(), json!(iso(*at)));
            m.insert("message".into(), json!(message));
            if let Some(sub) = subtype.as_deref().filter(|s| !s.is_empty()) {
                m.insert("subtype".into(), json!(sub));
            }
            Some(Value::Object(m))
        }
        TraceTurnOutcome::Unfinished { at } => Some(json!({
            "outcome": "error",
            "at": iso(*at),
            "message": "The turn ended without finishing",
        })),
    }
}

/// Pure status assembler matching TS `chat-session-status.service.ts::listChatSessionStatus`.
pub(crate) fn list_chat_session_status(
    deps: &dyn ChatSessionStatusDeps,
    since_hours: i64,
    project_filter: Option<&str>,
) -> Value {
    let now = deps.now();
    let traces = deps.recent_traces(now - since_hours * 3_600_000);

    // One conversation, one row: a trace and the id it migrated to are the same session.
    // TS uses a `Map`: a key keeps its first-seen position when a newer trace replaces its value,
    // and the final sort is stable, so sessions with equal `updatedAt` stay in that order.
    let mut by_id: HashMap<String, (String, i64, Option<String>)> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for t in traces {
        let session_id = deps.current_session_id(&t.trace_id);
        match by_id.get(&session_id) {
            Some((_, prev_updated, _)) if t.updated_at <= *prev_updated => {}
            Some(_) => {
                by_id.insert(session_id, (t.trace_id, t.updated_at, t.provider_id));
            }
            None => {
                order.push(session_id.clone());
                by_id.insert(session_id, (t.trace_id, t.updated_at, t.provider_id));
            }
        }
    }

    let mut all_ids_set: HashSet<String> = HashSet::with_capacity(by_id.len() * 2);
    for (sid, (tid, _, _)) in &by_id {
        all_ids_set.insert(sid.clone());
        all_ids_set.insert(tid.clone());
    }
    let all_ids: Vec<String> = all_ids_set.into_iter().collect();
    let meta = deps.metadata(&all_ids);
    let projects = deps.registered_projects();
    let live = deps.live_state();

    let mut sessions: Vec<(String, Value)> = Vec::new();
    for session_id in order {
        let Some((trace_id, updated_at, trace_provider)) = by_id.remove(&session_id) else {
            continue;
        };
        // Written under either id: the row the session goes by now wins, the original fills gaps.
        let current = meta.get(&session_id);
        let original = (trace_id != session_id).then(|| meta.get(&trace_id)).flatten();
        if current.is_none() && original.is_none() {
            continue;
        }
        let project_name = current
            .and_then(|m| m.project_name.as_deref())
            .or_else(|| original.and_then(|m| m.project_name.as_deref()));
        let Some(project_name) = project_name else { continue };
        if !projects.contains(project_name) {
            continue;
        }
        if let Some(wanted) = project_filter {
            if project_name != wanted {
                continue;
            }
        }

        let entry = live.get(&session_id).or_else(|| live.get(&trace_id));
        let phase = entry.map(|e| e.phase.as_str()).unwrap_or("idle");
        let turn_status = deps.turn_status(&trace_id);
        let pending = entry.and_then(|e| e.pending.as_ref()).map(|p| {
            json!({
                "kind": if p.tool == "AskUserQuestion" { "question" } else { "approval" },
                "tool": p.tool,
                "requestId": p.request_id,
                "since": iso(p.since),
            })
        });
        let provider_id = current
            .and_then(|m| m.provider_id.as_deref())
            .or_else(|| entry.map(|e| e.provider_id.as_str()))
            .or_else(|| original.and_then(|m| m.provider_id.as_deref()))
            .or(trace_provider.as_deref())
            .unwrap_or("claude");
        let title = current
            .and_then(|m| m.title.as_deref())
            .or_else(|| original.and_then(|m| m.title.as_deref()));
        let unread_type = current
            .and_then(|m| m.unread_type.as_deref())
            .or_else(|| original.and_then(|m| m.unread_type.as_deref()));
        let own_turn = entry.is_some_and(|e| e.own_turn);
        let background_tasks = entry.map_or(0, |e| e.background_tasks);
        let running = phase != "idle"
            || own_turn
            || deps.is_turn_running(&session_id)
            || deps.is_turn_running(&trace_id);
        let updated_iso = iso(updated_at);
        let last_turn = last_turn_of(&turn_status, running, now, updated_at);
        let user_replied = matches!(
            (turn_status.last_user_message_at, turn_status.last_answer_at),
            (Some(u), Some(a)) if u > a
        );

        let mut row = json!({
            "sessionId": session_id,
            "providerId": provider_id,
            "projectName": project_name,
            "title": title,
            "updatedAt": updated_iso,
            "phase": phase,
            "pending": pending,
            "lastTurn": last_turn,
            "lastAnswerAt": turn_status.last_answer_at.map(iso),
            "lastUserMessageAt": turn_status.last_user_message_at.map(iso),
            "userRepliedSinceAnswer": user_replied,
            "unreadType": unread_type,
        });
        // What a restart would cut or stop though `phase` says idle (ppm/300). Not in the reference's row, so only when set.
        if own_turn {
            row["ownTurn"] = json!(true);
        }
        if background_tasks > 0 {
            row["backgroundTasks"] = json!(background_tasks);
        }
        sessions.push((updated_iso, row));
    }

    sessions.sort_by(|a, b| b.0.cmp(&a.0));
    json!({
        "generatedAt": iso(now),
        "sessions": sessions.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
    })
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.filter(|v| !v.is_empty())
}

/// Load `SessionMetaRow` for each requested id from Rust's `ppm.db` tables (`chat_sessions`,
/// `codex_sessions`, `antigravity_sessions`, `cursor_sessions`, `other_chat_providers`,
/// `session_titles`, `session_unread`).
pub(crate) fn load_metadata(c: &Connection, ids: &[String]) -> rusqlite::Result<HashMap<String, SessionMetaRow>> {
    let id_set: HashSet<&str> = ids.iter().map(String::as_str).collect();
    let mut out = HashMap::new();
    for id in ids {
        let direct: Option<(Option<String>, Option<String>, Option<String>)> = c
            .query_row(
                "SELECT s.project, s.title,
                        s.id
                   FROM chat_sessions s
                  WHERE s.id = ?1 AND s.id NOT IN (SELECT id FROM internal_chats)",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            // The third column is the row id: the provider is the one PPM recorded for it, as recorded.
            .map(|(project, title, row): (Option<String>, Option<String>, Option<String>)| {
                row.map(|row| super::sessions::recorded_provider(c, &row)).transpose().map(|provider| (project, title, provider))
            })
            .transpose()?;

        let via_provider = if direct.is_none() {
            super::sessions::row_of_provider_id(c, id).and_then(|orig_id| {
                c.query_row(
                    "SELECT s.project, s.title,
                            s.id
                       FROM chat_sessions s
                      WHERE s.id = ?1 AND s.id NOT IN (SELECT id FROM internal_chats)",
                    [&orig_id],
                    |r| {
                        Ok((
                            orig_id.clone(),
                            r.get::<_, Option<String>>(0)?,
                            r.get::<_, Option<String>>(1)?,
                            r.get::<_, Option<String>>(2)?,
                        ))
                    },
                )
                .optional()
                .ok()
                .flatten()
                .and_then(|(orig, project, title, row): (String, Option<String>, Option<String>, Option<String>)| {
                    let provider = row.map(|row| super::sessions::recorded_provider(c, &row)).transpose().ok()?;
                    Some((orig, project, title, provider))
                })
            })
        } else {
            None
        };

        if direct.is_none() && via_provider.is_none() {
            continue;
        }

        let st_title: Option<String> = c
            .query_row("SELECT title FROM session_titles WHERE session_id = ?1", [id], |r| r.get(0))
            .optional()?
            .and_then(non_empty);
        let unread_row: Option<(Option<String>, Option<String>, Option<String>)> = c
            .query_row(
                "SELECT type, project, title FROM session_unread WHERE session_id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let (unread_type, unread_project, unread_title) = match unread_row {
            Some((t, p, ti)) => (non_empty(t), non_empty(p), non_empty(ti)),
            None => (None, None, None),
        };

        let (project_name, provider_id, title) = if let Some((proj, cs_title, prov)) = direct {
            (
                non_empty(proj).or(unread_project),
                non_empty(prov),
                st_title.or(unread_title).or_else(|| non_empty(cs_title)),
            )
        } else {
            let (orig_id, orig_proj, orig_title, orig_prov) = via_provider.unwrap();
            // If the original pre-migration id is also being queried alongside this current id,
            // only set `title` here when explicitly renamed on the current id so `current.title ?? original.title`
            // still lets a pre-migration `session_titles` rename win over a generic `session_unread.title`.
            let title = if st_title.is_some() {
                st_title
            } else if id_set.contains(orig_id.as_str()) {
                None
            } else {
                let orig_st: Option<String> = c
                    .query_row(
                        "SELECT title FROM session_titles WHERE session_id = ?1",
                        [&orig_id],
                        |r| r.get(0),
                    )
                    .optional()?
                    .and_then(non_empty);
                orig_st.or(unread_title).or_else(|| non_empty(orig_title))
            };
            (non_empty(orig_proj).or(unread_project), non_empty(orig_prov), title)
        };

        out.insert(
            id.clone(),
            SessionMetaRow {
                session_id: id.clone(),
                project_name,
                provider_id,
                unread_type,
                title,
            },
        );
    }
    Ok(out)
}

struct LiveDeps<'a> {
    home: &'a std::path::Path,
    main_db: &'a Connection,
    trace_db: &'a Connection,
    now_ms: i64,
    live: HashMap<String, LiveSessionState>,
}

impl ChatSessionStatusDeps for LiveDeps<'_> {
    fn now(&self) -> i64 {
        self.now_ms
    }

    fn recent_traces(&self, since_ms: i64) -> Vec<RecentTrace> {
        session_trace::recent_traces(self.trace_db, since_ms).unwrap_or_default()
    }

    fn turn_status(&self, trace_id: &str) -> TraceTurnStatus {
        session_trace::read_turn_status_for_trace(self.trace_db, trace_id).unwrap_or_default()
    }

    fn current_session_id(&self, trace_id: &str) -> String {
        super::sessions::live_id(self.main_db, trace_id)
    }

    fn metadata(&self, session_ids: &[String]) -> HashMap<String, SessionMetaRow> {
        load_metadata(self.main_db, session_ids).unwrap_or_default()
    }

    fn registered_projects(&self) -> HashSet<String> {
        let Ok(mut stmt) = self.main_db.prepare("SELECT name FROM projects") else {
            return HashSet::new();
        };
        stmt.query_map([], |r| r.get::<_, String>(0))
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .collect()
    }

    fn live_state(&self) -> HashMap<String, LiveSessionState> {
        self.live.clone()
    }

    fn is_turn_running(&self, id: &str) -> bool {
        session_trace::is_turn_running(self.home, id)
    }
}

async fn status(State(s): State<Server>, RawQuery(raw): RawQuery) -> Reply {
    let q = query_first(raw.as_deref());
    let hours = match q.get("sinceHours") {
        None => DEFAULT_HOURS,
        Some(text) if super::appearance::js_trim(text).is_empty() => 0.0,
        Some(text) => js_number(text).unwrap_or(f64::NAN),
    };
    if !hours.is_finite() || hours.fract() != 0.0 || hours < 1.0 || hours > MAX_HOURS {
        return Err(bad(format!(
            "sinceHours must be a whole number from 1 to {}",
            MAX_HOURS as i64
        )));
    }
    let since_hours = hours as i64;
    let project = q.get("project").filter(|p| !p.is_empty()).cloned();
    s.unread_order.flush().await;

    let home = s.home.clone();
    let db_id = s.db_id;
    let chats = s.chats.clone();
    let payload = tokio::task::spawn_blocking(move || -> Result<Value, Failure> {
        session_trace::flush_sync();
        let main_db = crate::storage::open_known(&home, Some(db_id))
            .map_err(|e| Failure(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let trace_db = session_trace::open(&home)?;
        let now_ms = jiff::Timestamp::now().as_millisecond();
        let live = chats.list_live_status();
        let deps = LiveDeps {
            home: &home,
            main_db: &main_db,
            trace_db: &trace_db,
            now_ms,
            live,
        };
        Ok(list_chat_session_status(&deps, since_hours, project.as_deref()))
    })
    .await
    .map_err(|e| Failure(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(ok(payload))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::socket::PendingCardState;
    use std::cell::RefCell;

    const NOW: i64 = 1_793_016_000_000; // 2026-10-26T12:00:00.000Z
    const H: i64 = 3_600_000;

    #[derive(Default)]
    struct FakeDeps {
        traces: Vec<RecentTrace>,
        status: HashMap<String, TraceTurnStatus>,
        migrated: HashMap<String, String>,
        meta: Vec<SessionMetaRow>,
        projects: Option<Vec<String>>,
        live: HashMap<String, LiveSessionState>,
        running: HashSet<String>,
        asked_since: RefCell<Vec<i64>>,
    }

    impl ChatSessionStatusDeps for FakeDeps {
        fn now(&self) -> i64 {
            NOW
        }
        fn recent_traces(&self, since_ms: i64) -> Vec<RecentTrace> {
            self.asked_since.borrow_mut().push(since_ms);
            self.traces.clone()
        }
        fn turn_status(&self, trace_id: &str) -> TraceTurnStatus {
            self.status.get(trace_id).cloned().unwrap_or_default()
        }
        fn current_session_id(&self, trace_id: &str) -> String {
            self.migrated.get(trace_id).cloned().unwrap_or_else(|| trace_id.to_owned())
        }
        fn metadata(&self, session_ids: &[String]) -> HashMap<String, SessionMetaRow> {
            self.meta
                .iter()
                .filter(|m| session_ids.iter().any(|id| id == &m.session_id))
                .map(|m| (m.session_id.clone(), m.clone()))
                .collect()
        }
        fn registered_projects(&self) -> HashSet<String> {
            self.projects
                .clone()
                .unwrap_or_else(|| vec!["ppm".into()])
                .into_iter()
                .collect()
        }
        fn live_state(&self) -> HashMap<String, LiveSessionState> {
            self.live.clone()
        }
        fn is_turn_running(&self, id: &str) -> bool {
            self.running.contains(id)
        }
    }

    fn meta(id: &str) -> SessionMetaRow {
        SessionMetaRow {
            session_id: id.into(),
            project_name: Some("ppm".into()),
            provider_id: Some("claude".into()),
            unread_type: None,
            title: Some(format!("Title {id}")),
        }
    }

    fn trace(id: &str, updated_at: i64, provider: Option<&str>) -> RecentTrace {
        RecentTrace {
            trace_id: id.into(),
            updated_at,
            provider_id: provider.map(str::to_owned),
        }
    }

    #[test]
    fn finished_unanswered_session_and_window_calculation() {
        let mut m = meta("s1");
        m.unread_type = Some("done".into());
        let deps = FakeDeps {
            traces: vec![trace("s1", NOW - 2 * H, None)],
            status: HashMap::from([(
                "s1".into(),
                TraceTurnStatus {
                    last: Some(TraceTurnOutcome::Done { at: NOW - 2 * H }),
                    last_answer_at: Some(NOW - 2 * H),
                    last_user_message_at: Some(NOW - 3 * H),
                },
            )]),
            meta: vec![m],
            ..Default::default()
        };
        let out = list_chat_session_status(&deps, 336, None);
        assert_eq!(*deps.asked_since.borrow(), vec![NOW - 336 * H]);
        assert_eq!(out["generatedAt"], "2026-10-26T12:00:00.000Z");
        assert_eq!(
            out["sessions"],
            json!([{
                "sessionId": "s1",
                "providerId": "claude",
                "projectName": "ppm",
                "title": "Title s1",
                "updatedAt": iso(NOW - 2 * H),
                "phase": "idle",
                "pending": null,
                "lastTurn": { "outcome": "done", "at": iso(NOW - 2 * H) },
                "lastAnswerAt": iso(NOW - 2 * H),
                "lastUserMessageAt": iso(NOW - 3 * H),
                "userRepliedSinceAnswer": false,
                "unreadType": "done",
            }])
        );
    }

    fn ids_of(out: &Value) -> Vec<String> {
        out["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["sessionId"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn sessions_updated_in_the_same_millisecond_keep_first_seen_order() {
        // TS keeps `Map` insertion order on ties; a HashMap walk would shuffle 20 ids at random.
        let names: Vec<String> = (0..20).map(|i| format!("tie-{i:02}")).collect();
        let deps = FakeDeps {
            traces: names.iter().map(|n| trace(n, NOW - H, None)).collect(),
            meta: names.iter().map(|n| meta(n)).collect(),
            ..Default::default()
        };
        for _ in 0..5 {
            assert_eq!(ids_of(&list_chat_session_status(&deps, 24, None)), names);
        }
    }

    #[test]
    fn newer_trace_replacing_an_older_one_keeps_the_sessions_first_seen_slot() {
        // `a` is seen first at T-2h, then again at T-1h (replacing its row); `b` is seen between
        // at T-1h. TS's `Map.set` on an existing key does not move it, so the tie lists `a` first.
        let deps = FakeDeps {
            traces: vec![
                trace("a", NOW - 2 * H, None),
                trace("b", NOW - H, None),
                trace("a", NOW - H, None),
                trace("c", NOW - H, None),
            ],
            meta: vec![meta("a"), meta("b"), meta("c")],
            ..Default::default()
        };
        for _ in 0..5 {
            assert_eq!(ids_of(&list_chat_session_status(&deps, 24, None)), ["a", "b", "c"]);
        }
    }

    #[test]
    fn pending_question_approval_and_running_while_not_idle() {
        let deps = FakeDeps {
            traces: vec![trace("s1", NOW - 1000, None)],
            meta: vec![meta("s1")],
            live: HashMap::from([(
                "s1".into(),
                LiveSessionState {
                    phase: "streaming".into(),
                    provider_id: "codex".into(),
                    pending: Some(PendingCardState {
                        tool: "AskUserQuestion".into(),
                        request_id: "r-9".into(),
                        since: NOW - 500,
                    }),
                    own_turn: false,
                    background_tasks: 0,
                },
            )]),
            ..Default::default()
        };
        let out = list_chat_session_status(&deps, 1, None);
        let s = &out["sessions"][0];
        assert_eq!(s["phase"], "streaming");
        assert_eq!(
            s["pending"],
            json!({
                "kind": "question",
                "tool": "AskUserQuestion",
                "requestId": "r-9",
                "since": iso(NOW - 500),
            })
        );
        assert_eq!(s["lastTurn"]["outcome"], "running");

        let deps2 = FakeDeps {
            traces: vec![trace("s1", NOW, None)],
            meta: vec![meta("s1")],
            live: HashMap::from([(
                "s1".into(),
                LiveSessionState {
                    phase: "idle".into(),
                    provider_id: "claude".into(),
                    pending: Some(PendingCardState {
                        tool: "Bash".into(),
                        request_id: "r1".into(),
                        since: NOW - 250,
                    }),
                    own_turn: false,
                    background_tasks: 0,
                },
            )]),
            ..Default::default()
        };
        let out2 = list_chat_session_status(&deps2, 1, None);
        assert_eq!(out2["sessions"][0]["pending"]["kind"], "approval");
        assert_eq!(out2["sessions"][0]["pending"]["since"], iso(NOW - 250));
    }

    #[test]
    fn a_turn_the_cli_opened_by_itself_runs_though_the_phase_is_idle() {
        let row = |own_turn, background_tasks| {
            let deps = FakeDeps {
                traces: vec![trace("s1", NOW - 10 * 60_000, None)],
                status: HashMap::from([("s1".into(), TraceTurnStatus { last: Some(TraceTurnOutcome::Unfinished { at: NOW - 10 * 60_000 }), ..Default::default() })]),
                meta: vec![meta("s1")],
                live: HashMap::from([("s1".into(), LiveSessionState { phase: "idle".into(), provider_id: "claude".into(), pending: None, own_turn, background_tasks })]),
                ..Default::default()
            };
            list_chat_session_status(&deps, 1, None)["sessions"][0].clone()
        };
        let own = row(true, 2);
        assert_eq!((&own["phase"], &own["ownTurn"], &own["backgroundTasks"]), (&json!("idle"), &json!(true), &json!(2)));
        assert_eq!(own["lastTurn"]["outcome"], "running");
        let idle = row(false, 0);
        assert!(idle.get("ownTurn").is_none() && idle.get("backgroundTasks").is_none(), "{idle}");
        assert_eq!(idle["lastTurn"]["outcome"], "error");
    }

    #[test]
    fn maps_cancelled_max_turns_died_mid_turn_and_sorts_newest_first() {
        let dead = NOW - 10 * 60_000;
        let deps = FakeDeps {
            traces: vec![
                trace("a", NOW - 3, None),
                trace("b", NOW - 2, None),
                trace("c", dead, None),
            ],
            status: HashMap::from([
                (
                    "a".into(),
                    TraceTurnStatus {
                        last: Some(TraceTurnOutcome::Cancelled { at: NOW - 3 }),
                        last_answer_at: None,
                        last_user_message_at: Some(NOW - 4),
                    },
                ),
                (
                    "b".into(),
                    TraceTurnStatus {
                        last: Some(TraceTurnOutcome::MaxTurns {
                            at: NOW - 2,
                            message: "limit".into(),
                            subtype: Some("error_max_turns".into()),
                        }),
                        last_answer_at: Some(NOW - 2),
                        last_user_message_at: Some(NOW - 9),
                    },
                ),
                (
                    "c".into(),
                    TraceTurnStatus {
                        last: Some(TraceTurnOutcome::Unfinished { at: dead }),
                        last_answer_at: None,
                        last_user_message_at: Some(dead - 5),
                    },
                ),
            ]),
            meta: vec![meta("a"), meta("b"), meta("c")],
            ..Default::default()
        };
        let out = list_chat_session_status(&deps, 1, None);
        let sessions = out["sessions"].as_array().unwrap();
        let order: Vec<&str> = sessions.iter().map(|s| s["sessionId"].as_str().unwrap()).collect();
        assert_eq!(order, vec!["b", "a", "c"]);
        let by_id: HashMap<&str, &Value> = sessions
            .iter()
            .map(|s| (s["sessionId"].as_str().unwrap(), &s["lastTurn"]))
            .collect();
        assert_eq!(*by_id["a"], json!({"outcome": "cancelled", "at": iso(NOW - 3)}));
        assert_eq!(
            *by_id["b"],
            json!({"outcome": "max_turns", "at": iso(NOW - 2), "message": "limit", "subtype": "error_max_turns"})
        );
        assert_eq!(
            *by_id["c"],
            json!({"outcome": "error", "at": iso(dead), "message": "The turn ended without finishing"})
        );
    }

    #[test]
    fn non_socket_running_grace_window_user_replied_migrated_and_filters() {
        // 1. Scheduler/Jira/bot running without a chat socket
        let deps = FakeDeps {
            traces: vec![trace("sched", NOW - 10 * 60_000, None)],
            status: HashMap::from([(
                "sched".into(),
                TraceTurnStatus {
                    last: Some(TraceTurnOutcome::Unfinished { at: NOW - 10 * 60_000 }),
                    last_answer_at: None,
                    last_user_message_at: Some(NOW - 11 * 60_000),
                },
            )]),
            meta: vec![meta("sched")],
            running: HashSet::from(["sched".into()]),
            ..Default::default()
        };
        let out = list_chat_session_status(&deps, 1, None);
        assert_eq!(out["sessions"][0]["phase"], "idle");
        assert_eq!(out["sessions"][0]["lastTurn"]["outcome"], "running");

        // 2. Another process writing (two-minute grace)
        let deps2 = FakeDeps {
            traces: vec![trace("cli", NOW - 30_000, None)],
            status: HashMap::from([(
                "cli".into(),
                TraceTurnStatus {
                    last: Some(TraceTurnOutcome::Unfinished { at: NOW - 30_000 }),
                    last_answer_at: None,
                    last_user_message_at: Some(NOW - 40_000),
                },
            )]),
            meta: vec![meta("cli")],
            ..Default::default()
        };
        let out2 = list_chat_session_status(&deps2, 1, None);
        assert_eq!(
            out2["sessions"][0]["lastTurn"],
            json!({"outcome": "running", "at": iso(NOW - 30_000)})
        );

        // 3. userRepliedSinceAnswer = true
        let deps3 = FakeDeps {
            traces: vec![trace("s1", NOW, None)],
            meta: vec![meta("s1")],
            status: HashMap::from([(
                "s1".into(),
                TraceTurnStatus {
                    last: Some(TraceTurnOutcome::Done { at: NOW - 10 }),
                    last_answer_at: Some(NOW - 10),
                    last_user_message_at: Some(NOW - 5),
                },
            )]),
            ..Default::default()
        };
        assert_eq!(list_chat_session_status(&deps3, 1, None)["sessions"][0]["userRepliedSinceAnswer"], true);

        // 4. Migrated session merges metadata from current + original and trace provider
        let deps4 = FakeDeps {
            traces: vec![trace("old", NOW, Some("codex"))],
            migrated: HashMap::from([("old".into(), "new".into())]),
            meta: vec![
                SessionMetaRow {
                    session_id: "old".into(),
                    project_name: Some("ppm".into()),
                    provider_id: None,
                    unread_type: None,
                    title: Some("Kept title".into()),
                },
                SessionMetaRow {
                    session_id: "new".into(),
                    project_name: None,
                    provider_id: None,
                    unread_type: None,
                    title: None,
                },
            ],
            ..Default::default()
        };
        let out4 = list_chat_session_status(&deps4, 1, None);
        assert_eq!(out4["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(out4["sessions"][0]["sessionId"], "new");
        assert_eq!(out4["sessions"][0]["projectName"], "ppm");
        assert_eq!(out4["sessions"][0]["title"], "Kept title");
        assert_eq!(out4["sessions"][0]["providerId"], "codex");

        // 5. Filtering: drops ghost, unregistered project, and non-matching ?project=
        let mut gone = meta("gone");
        gone.project_name = Some("deleted".into());
        let mut other = meta("other");
        other.project_name = Some("web".into());
        let deps5 = FakeDeps {
            traces: vec![
                trace("ghost", NOW, None),
                trace("gone", NOW, None),
                trace("mine", NOW, None),
                trace("other", NOW, None),
            ],
            meta: vec![gone, meta("mine"), other],
            projects: Some(vec!["ppm".into(), "web".into()]),
            ..Default::default()
        };
        let mut all_ids: Vec<String> = list_chat_session_status(&deps5, 1, None)["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["sessionId"].as_str().unwrap().to_owned())
            .collect();
        all_ids.sort();
        assert_eq!(all_ids, vec!["mine", "other"]);
        let filtered: Vec<String> = list_chat_session_status(&deps5, 1, Some("web"))["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["sessionId"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(filtered, vec!["other"]);
    }

    #[test]
    fn live_deps_resolves_migrated_codex_session_and_active_recorder_from_sqlite() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let main_db = crate::storage::open(home).unwrap();
        main_db
            .execute("INSERT INTO projects(name,path,sort_order) VALUES('demo','/tmp/demo',0)", [])
            .unwrap();
        main_db
            .execute(
                "INSERT INTO chat_sessions(id,project,title,created) VALUES('orig-cx','demo','Fixture','2026-11-01T00:00:00.000Z')",
                [],
            )
            .unwrap();
        main_db
            .execute("INSERT INTO codex_sessions(id,thread_id) VALUES('orig-cx','thread-cx-1')", [])
            .unwrap();
        main_db
            .execute("INSERT INTO session_titles(session_id,title) VALUES('orig-cx','Renamed Before')", [])
            .unwrap();
        main_db
            .execute(
                "INSERT INTO session_unread(session_id,count,type,project,title) VALUES('thread-cx-1',1,'done','demo','Fixture')",
                [],
            )
            .unwrap();

        let mut trace = session_trace::Recorder::new(
            home.to_path_buf(),
            "orig-cx".into(),
            "codex",
            Default::default(),
            Box::new(Vec::new),
        );
        trace.user_message(&json!({"content": "hi codex"}), "ws");
        trace.observe(&json!({"type": "session_migrated", "oldSessionId": "orig-cx", "newSessionId": "thread-cx-1"}));
        trace.observe(&json!({"type": "text", "content": "working"}));
        session_trace::flush_sync();

        let trace_db = session_trace::open(home).unwrap();
        let now_ms = jiff::Timestamp::now().as_millisecond();

        // While turn is active (no chat socket entry, only Recorder), outcome must be "running".
        let live_running = LiveDeps {
            home,
            main_db: &main_db,
            trace_db: &trace_db,
            now_ms,
            live: HashMap::new(),
        };
        let during = list_chat_session_status(&live_running, 24, Some("demo"));
        assert_eq!(during["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(during["sessions"][0]["sessionId"], "thread-cx-1");
        assert_eq!(during["sessions"][0]["providerId"], "codex");
        assert_eq!(during["sessions"][0]["title"], "Renamed Before");
        assert_eq!(during["sessions"][0]["unreadType"], "done");
        assert_eq!(during["sessions"][0]["lastTurn"]["outcome"], "running");

        // After turn finishes, outcome becomes "done".
        trace.observe(&json!({"type": "done", "sessionId": "thread-cx-1"}));
        session_trace::flush_sync();
        let after = list_chat_session_status(&live_running, 24, Some("demo"));
        assert_eq!(after["sessions"][0]["lastTurn"]["outcome"], "done");
        assert!(after["sessions"][0]["lastAnswerAt"].is_string());
        assert!(after["sessions"][0]["lastUserMessageAt"].is_string());
        assert_eq!(after["sessions"][0]["userRepliedSinceAnswer"], false);

        // Post-migration rename on canonical id overrides pre-migration title.
        main_db
            .execute("INSERT INTO session_titles(session_id,title) VALUES('thread-cx-1','Renamed After')", [])
            .unwrap();
        let renamed = list_chat_session_status(&live_running, 24, Some("demo"));
        assert_eq!(renamed["sessions"][0]["title"], "Renamed After");
    }
}
