//! Turn-end "while you were away" Assistant card for unattended task changes
//! (`ppm-task-unattended-card.ts`).
//!
//! Task and project-settings changes made by the PPM Assistant during an unattended turn
//! (`TurnOrigin::Watch`) are collected per Assistant session and flushed as a single open `done`
//! Assistant card when that turn ends (`turn_still_running == false`), then announced to live
//! screens and card listeners (Telegram relay).
use crate::{assistant::card_store, Server};
use rusqlite::{params, TransactionBehavior};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
};

pub(crate) const MAX_LISTED: usize = 25;
const MAX_SESSIONS: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UnattendedChange {
    /// The history row that undoes it; `None` for a project settings change.
    pub(crate) history_id: Option<i64>,
    pub(crate) project_key: String,
    /// Already cleaned for display (e.g. `alpha/1 "Fix login": updated`).
    pub(crate) summary: String,
    pub(crate) task_id: Option<String>,
    pub(crate) task_ref: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UnattendedCard {
    pub(crate) title: String,
    pub(crate) body: String,
    pub(crate) task_changes: Vec<Value>,
    pub(crate) task_changes_more: usize,
}

/// Builds the card title, body, and payload fields for a turn's unattended changes (`unattendedCard`).
pub(crate) fn build_card(changes: &[UnattendedChange]) -> UnattendedCard {
    let n = changes.len();
    let mut listed: Vec<String> = changes
        .iter()
        .take(MAX_LISTED)
        .map(|c| match c.history_id {
            Some(hid) => format!("- {} · undo #{hid}", c.summary),
            None => format!("- {} (a settings change: cannot be undone)", c.summary),
        })
        .collect();
    if n > MAX_LISTED {
        listed.push(format!(
            "- …and {} more (see each task's History in PPM)",
            n - MAX_LISTED
        ));
    }
    let example = changes.iter().find_map(|c| c.history_id);
    let mut body_lines = Vec::with_capacity(listed.len() + 3);
    body_lines.push("Made in a turn PPM started, not one you wrote in:".to_owned());
    body_lines.extend(listed);
    if let Some(ex) = example {
        body_lines.push(String::new());
        body_lines.push(format!(
            "To undo one, tell the Assistant (for example \"undo #{ex}\") or press Undo on it in the task's History in PPM."
        ));
    }
    let task_changes: Vec<Value> = changes
        .iter()
        .take(MAX_LISTED)
        .map(|c| {
            json!({
                "historyId": c.history_id,
                "taskId": c.task_id,
                "ref": c.task_ref,
                "summary": c.summary,
                "projectKey": c.project_key,
            })
        })
        .collect();
    UnattendedCard {
        title: format!(
            "PPM Assistant made {n} task change{} while you were away",
            if n == 1 { "" } else { "s" }
        ),
        body: body_lines.join("\n"),
        task_changes,
        task_changes_more: n.saturating_sub(MAX_LISTED),
    }
}

#[derive(Default)]
struct Inner {
    pending: HashMap<String, Vec<UnattendedChange>>,
    order: VecDeque<String>,
}

/// Per-session accumulator for unattended Assistant task changes, flushed at turn end.
#[derive(Clone, Default)]
pub(crate) struct UnattendedCards(Arc<Mutex<Inner>>);

impl UnattendedCards {
    /// Remembers one committed change from an unattended Assistant turn (`noteUnattendedChange`).
    pub(crate) fn note(&self, session_id: &str, change: UnattendedChange) {
        if session_id.is_empty() {
            return;
        }
        let mut inner = self.0.lock().unwrap();
        inner.pending.entry(session_id.to_owned()).or_default().push(change);
        inner.order.retain(|k| k != session_id);
        inner.order.push_back(session_id.to_owned());
        while inner.pending.len() > MAX_SESSIONS {
            if let Some(oldest) = inner.order.pop_front() {
                inner.pending.remove(&oldest);
            } else {
                break;
            }
        }
    }

    /// Moves pending changes when an Assistant session migrates to a provider thread id.
    pub(crate) fn migrated(&self, old_id: &str, new_id: &str) {
        if old_id.is_empty() || new_id.is_empty() || old_id == new_id {
            return;
        }
        let mut inner = self.0.lock().unwrap();
        let Some(old_list) = inner.pending.remove(old_id) else {
            return;
        };
        inner.order.retain(|k| k != old_id);
        inner.pending.entry(new_id.to_owned()).or_default().extend(old_list);
        inner.order.retain(|k| k != new_id);
        inner.order.push_back(new_id.to_owned());
    }

    fn take(&self, session_id: &str, alt_id: Option<&str>) -> Vec<UnattendedChange> {
        let mut inner = self.0.lock().unwrap();
        let mut out = inner.pending.remove(session_id).unwrap_or_default();
        inner.order.retain(|k| k != session_id);
        if let Some(alt) = alt_id.filter(|a| !a.is_empty() && *a != session_id) {
            if let Some(extra) = inner.pending.remove(alt) {
                out.extend(extra);
            }
            inner.order.retain(|k| k != alt);
        }
        out
    }

    /// Persists and announces the turn's card if any unattended changes were recorded (`flushUnattendedChanges`).
    /// Commits the card synchronously before returning so callers awaiting `done` see the card immediately.
    pub(crate) fn flush(&self, s: &Server, session_id: &str, alt_id: Option<&str>) -> Option<Value> {
        let changes = self.take(session_id, alt_id);
        if changes.is_empty() {
            return None;
        }
        let card = build_card(&changes);
        let mut payload = json!({
            "byAssistant": true,
            "taskChanges": card.task_changes,
        });
        if card.task_changes_more > 0 {
            payload["taskChangesMore"] = json!(card.task_changes_more);
        }
        let now = jiff::Timestamp::now().as_millisecond();
        let id = uuid::Uuid::new_v4().to_string();
        let mut db = match super::store::open_db(s) {
            Ok(db) => db,
            Err(_) => return None,
        };
        let rendered = (|| -> rusqlite::Result<Option<Value>> {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,outbound,wake,created_at,updated_at)
                 VALUES(?1,'done',NULL,NULL,?2,?3,?4,'open','pending','none',?5,?5)",
                params![id, card.title, card.body, payload.to_string(), now],
            )?;
            let row = card_store::read(&tx, &id)?;
            tx.commit()?;
            Ok(row)
        })()
        .ok()
        .flatten()?;

        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let s_clone = s.clone();
            let card_clone = rendered.clone();
            rt.spawn(async move {
                card_store::announce(&s_clone, &card_clone, false, "created").await;
            });
        }
        Some(rendered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        assistant::{full_mode::TurnOrigin, sessions::PROJECT as ASSISTANT_PROJECT},
        specs::mcp,
        tasks,
    };
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
        routing::post,
        Router,
    };
    use tower::ServiceExt;

    #[test]
    fn build_card_formats_single_multi_settings_only_and_overflow_like_ts() {
        // 1. Settings-only change: singular title, no undo example footer.
        let settings_only = build_card(&[UnattendedChange {
            history_id: None,
            project_key: "/p/alpha".into(),
            summary: "alpha settings: check interval 20 min".into(),
            task_id: None,
            task_ref: None,
        }]);
        assert_eq!(
            settings_only.title,
            "PPM Assistant made 1 task change while you were away"
        );
        assert_eq!(
            settings_only.body,
            "Made in a turn PPM started, not one you wrote in:\n- alpha settings: check interval 20 min (a settings change: cannot be undone)"
        );
        assert_eq!(settings_only.task_changes_more, 0);

        // 2. Mixed task + settings changes: plural title, undo footer using first history_id.
        let mixed = build_card(&[
            UnattendedChange {
                history_id: Some(14),
                project_key: "/p/alpha".into(),
                summary: "alpha/2 \"Ship docs\": updated".into(),
                task_id: Some("tid-2".into()),
                task_ref: Some("alpha/2".into()),
            },
            UnattendedChange {
                history_id: None,
                project_key: "/p/alpha".into(),
                summary: "alpha settings: check interval 20 min".into(),
                task_id: None,
                task_ref: None,
            },
        ]);
        assert_eq!(
            mixed.title,
            "PPM Assistant made 2 task changes while you were away"
        );
        assert!(mixed.body.contains("- alpha/2 \"Ship docs\": updated · undo #14"));
        assert!(mixed.body.contains("- alpha settings: check interval 20 min (a settings change: cannot be undone)"));
        assert!(mixed.body.contains("for example \"undo #14\""));

        // 3. Overflow past MAX_LISTED (25).
        let many: Vec<UnattendedChange> = (1..=28)
            .map(|i| UnattendedChange {
                history_id: Some(i),
                project_key: "/p/alpha".into(),
                summary: format!("alpha/{i} \"T{i}\": created"),
                task_id: Some(format!("tid-{i}")),
                task_ref: Some(format!("alpha/{i}")),
            })
            .collect();
        let over = build_card(&many);
        assert_eq!(over.task_changes.len(), 25);
        assert_eq!(over.task_changes_more, 3);
        assert!(over.body.contains("- …and 3 more (see each task's History in PPM)"));
    }

    #[test]
    fn migrated_moves_pending_changes_under_new_session_id() {
        let tracker = UnattendedCards::default();
        tracker.note(
            "old-sid",
            UnattendedChange {
                history_id: Some(7),
                project_key: "/p/alpha".into(),
                summary: "alpha/1 \"Fix\": updated".into(),
                task_id: Some("t1".into()),
                task_ref: Some("alpha/1".into()),
            },
        );
        tracker.migrated("old-sid", "new-sid");
        assert!(tracker.take("old-sid", None).is_empty());
        let moved = tracker.take("new-sid", None);
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].history_id, Some(7));
    }

    #[tokio::test]
    async fn unattended_writes_flush_one_visible_card_with_all_changes_at_turn_end() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let alpha_path = server.home.join("alpha").to_string_lossy().into_owned();
        {
            let db = super::super::store::open_db(&server).unwrap();
            db.execute(
                "INSERT INTO projects(name,path,sort_order) VALUES('alpha',?,0)",
                [&alpha_path],
            )
            .unwrap();
            db.execute(
                "INSERT INTO task_projects(project_key,project_path,enabled) VALUES(?,?,1)",
                params![&alpha_path, &alpha_path],
            )
            .unwrap();
            super::super::config::seed(&db, &alpha_path).unwrap();
        }
        let asst_sid = "asst-unatt-card-1";
        let tok = "tok-unatt-card-1";
        server.sessions_tokens.insert_test(tok, ASSISTANT_PROJECT, asst_sid);
        server
            .chats
            .set_test_origin(ASSISTANT_PROJECT, asst_sid, Some(TurnOrigin::Watch));

        let app = tasks::routes()
            .merge(crate::assistant::cards::routes())
            .route("/api/sessions-mcp", post(mcp::sessions))
            .with_state(server.clone());

        let post_mcp = |app: &Router, body: Value| {
            let app = app.clone();
            async move {
                let req = Request::builder()
                    .method("POST")
                    .uri("/api/sessions-mcp")
                    .header("authorization", format!("Bearer {tok}"))
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap();
                let resp = app.oneshot(req).await.unwrap();
                assert_eq!(resp.status(), StatusCode::OK);
                let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
                serde_json::from_slice::<Value>(&bytes).unwrap()
            }
        };

        // 1. Unattended create + update + project_update during one watch turn.
        let r1 = post_mcp(
            &app,
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ppm_task_create","arguments":{"project":"alpha","title":"Away task"}}}),
        )
        .await;
        assert_ne!(r1["result"]["isError"], true, "{r1}");

        let r2 = post_mcp(
            &app,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ppm_task_update","arguments":{"project":"alpha","task":"alpha/1","revision":1,"reason":"Watch note","notes":"Noted"}}}),
        )
        .await;
        assert_ne!(r2["result"]["isError"], true, "{r2}");

        let r3 = post_mcp(
            &app,
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ppm_task_project_update","arguments":{"project":"alpha","check_interval_min":20}}}),
        )
        .await;
        assert_ne!(r3["result"]["isError"], true, "{r3}");

        // Before turn end, no card has been posted yet.
        let cards_before = {
            let req = Request::builder()
                .method("GET")
                .uri("/api/assistant/cards")
                .body(Body::empty())
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        };
        assert_eq!(cards_before["data"]["cards"].as_array().unwrap().len(), 0);

        // 2. Subscribe to card broadcasts + card_store::changes and simulate turn end flush.
        let mut ws_rx = server.events.subscribe();
        let mut change_rx = card_store::changes().subscribe();
        let flushed = server
            .task_unattended
            .flush(&server, asst_sid, None)
            .expect("flush must create a card");
        assert_eq!(flushed["kind"], "done");
        assert_eq!(flushed["status"], "open");
        assert_eq!(flushed["provenance"], "Written by the PPM Assistant");
        assert_eq!(
            flushed["title"],
            "PPM Assistant made 3 task changes while you were away"
        );
        assert_eq!(flushed["payload"]["byAssistant"], true);
        let changes = flushed["payload"]["taskChanges"].as_array().unwrap();
        assert_eq!(changes.len(), 3);
        assert_eq!(changes[0]["summary"], "alpha/1 \"Away task\": created");
        assert!(changes[0]["historyId"].as_i64().is_some());
        assert_eq!(changes[1]["summary"], "alpha/1 \"Away task\": updated");
        assert!(changes[1]["historyId"].as_i64().is_some());
        assert_eq!(changes[2]["summary"], "alpha settings: check interval 20 min");
        assert!(changes[2]["historyId"].is_null());

        // Visible via GET /api/assistant/cards.
        let cards_after = {
            let req = Request::builder()
                .method("GET")
                .uri("/api/assistant/cards")
                .body(Body::empty())
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        };
        let list = cards_after["data"]["cards"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["id"], flushed["id"]);

        // Announce broadcasts assistant:card and card_store::changes("created").
        let ev = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if let Ok(raw) = ws_rx.recv().await {
                    if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                        if v["type"] == "assistant:card" {
                            return v;
                        }
                    }
                }
            }
        })
        .await
        .expect("assistant:card event");
        assert_eq!(ev["card"]["id"], flushed["id"]);

        // `card_store::changes()` is one channel for the whole process, so a card another test files while this one
        // runs arrives here too: wait for this card's own event.
        let card_ev = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if let Ok(ev) = change_rx.recv().await {
                    if ev.card["id"] == flushed["id"] {
                        return ev;
                    }
                }
            }
        })
        .await
        .expect("card_store change");
        assert_eq!(card_ev.change, "created");
        assert_eq!(card_ev.card["id"], flushed["id"]);

        // Second flush is a no-op (changes were drained).
        assert!(server.task_unattended.flush(&server, asst_sid, None).is_none());
    }
}
