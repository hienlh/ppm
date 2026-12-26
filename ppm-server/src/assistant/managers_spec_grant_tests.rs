//! The Settings switch behind `POST /api/assistant/managers/{project}/spec-approvals` (ppm/269): who may press it,
//! what it writes, and what the manager list then says.
use super::*;
use crate::assistant::managers::rules_decision_tests::{open, rig, Rig};
use axum::body::Body;
use axum::http::Request;
use tower::ServiceExt;

const PAGE: [(&str, &str); 3] =
    [("host", "ppm.test:3210"), ("origin", "http://ppm.test:3210"), ("sec-fetch-site", "same-origin")];

async fn send(r: &Rig, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> (StatusCode, Value) {
    let app = super::super::routes().with_state(r.server.clone());
    let mut req = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let res = app.oneshot(req.body(Body::from(body.to_owned())).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// A request through the real router that came in on a chat token (`api::protect` adds the `Caller`), without the
/// `x-ppm-ai-chat` header a chat's shell can leave out, from what otherwise looks like PPM's own page.
#[tokio::test(flavor = "multi_thread")]
async fn ai_chat_checks_honour_caller_without_header() {
    let r = rig("pending");
    let app = super::super::routes().with_state(r.server.clone());
    let mut req = Request::builder().method("POST").uri("/api/assistant/managers/bots-company/spec-approvals");
    for (name, value) in PAGE {
        req = req.header(name, value);
    }
    let req = req.extension(crate::chat_cli_token::Caller::Chat { session: "s".into(), project: "bots-company".into() });
    let res = app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
    let status = res.status();
    let body: Value = serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap()).unwrap_or(Value::Null);
    assert_eq!((status, body["error"].as_str()), (StatusCode::FORBIDDEN, Some(NOT_FROM_AI)));
    assert!(!approves(&r) && rows(&r).is_empty());
    // The same page without the chat's mark is let through.
    assert_eq!(switch_on(&r, "bots-company", &PAGE).await.0, StatusCode::OK);
}

async fn switch_on(r: &Rig, project: &str, headers: &[(&str, &str)]) -> (StatusCode, Value) {
    send(r, "POST", &format!("/api/assistant/managers/{project}/spec-approvals"), headers, "").await
}

async fn switch_off(r: &Rig) -> (StatusCode, Value) {
    send(r, "PATCH", "/api/assistant/managers/bots-company", &PAGE, r#"{"approves":false}"#).await
}

/// `(action, reason)` of every row, oldest first.
fn rows(r: &Rig) -> Vec<(String, String)> {
    let db = open(&r.server);
    let mut stmt = db.prepare("SELECT action, reason FROM manager_approvals ORDER BY id").unwrap();
    let found = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().map(Result::unwrap).collect();
    found
}

fn approves(r: &Rig) -> bool {
    open(&r.server).query_row("SELECT approves FROM manager_chats", [], |row| row.get(0)).unwrap()
}

fn listed(r: &Rig) -> Value {
    super::super::summaries(&open(&r.server), &r.server).unwrap().remove(0)
}

fn row(r: &Rig, action: &str, reason: &str, at: i64) {
    open(&r.server)
        .execute(
            "INSERT INTO manager_approvals(project_key,manager_session_id,spec_slug,action,summary,reason,at)
             VALUES(?1,'mgr-1','',?2,'s',?3,?4)",
            params![r.key, action, reason, at],
        )
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn ppms_own_page_turns_it_on_once_and_every_page_is_told() {
    let r = rig("pending");
    let mut events = r.server.events.subscribe();
    let (status, body) = switch_on(&r, "bots-company", &PAGE).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(approves(&r));
    assert_eq!(rows(&r), [("grant".to_owned(), GRANTED_IN_SETTINGS.to_owned())]);
    let mut kinds = Vec::new();
    while let Ok(event) = events.try_recv() {
        kinds.push(serde_json::from_str::<Value>(&event).unwrap()["type"].as_str().unwrap().to_owned());
    }
    assert_eq!(kinds, ["assistant:managers_changed", "sessions:list_changed", "assistant:manager_spec_actions_changed"]);

    let (status, _) = switch_on(&r, "bots-company", &PAGE).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows(&r).len(), 1, "already on: no second row");
    assert!(events.try_recv().is_err(), "already on: nobody is told again");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plain_http_page_without_fetch_metadata_is_still_ppms_own() {
    let r = rig("pending");
    let (status, body) = switch_on(&r, "bots-company", &PAGE[..2]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_but_ppms_own_page_turns_it_on() {
    let r = rig("pending");
    let host = ("host", "ppm.test:3210");
    let own = ("origin", "http://ppm.test:3210");
    let cases: [(&str, Vec<(&str, &str)>, &str); 8] = [
        ("an AI chat's CLI or shell", vec![host, own, ("x-ppm-ai-chat", "1")], NOT_FROM_AI),
        ("no Origin: the CLI, curl, an in-process call", vec![host], NOT_FROM_PPM),
        ("empty Origin", vec![host, ("origin", "")], NOT_FROM_PPM),
        ("opaque Origin", vec![host, ("origin", "null")], NOT_FROM_PPM),
        ("another host", vec![host, ("origin", "https://evil.example")], NOT_FROM_PPM),
        ("no Host to compare with", vec![own], NOT_FROM_PPM),
        ("cross-site", vec![host, own, ("sec-fetch-site", "cross-site")], NOT_FROM_PPM),
        ("another port of the same host", vec![host, own, ("sec-fetch-site", "same-site")], NOT_FROM_PPM),
    ];
    for (who, headers, why) in cases {
        // The caller is judged before the database is read: an unknown project answers the same.
        for project in ["bots-company", "no-such-project"] {
            let (status, body) = switch_on(&r, project, &headers).await;
            assert_eq!((status, body["error"].as_str()), (StatusCode::FORBIDDEN, Some(why)), "{who}");
        }
    }
    assert!(!approves(&r) && rows(&r).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_that_is_unknown_gone_or_without_a_manager_is_404_and_nothing_is_written() {
    let r = rig("pending");
    let (status, _) = switch_on(&r, "no-such-project", &PAGE).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    open(&r.server).execute("INSERT INTO projects(path,name,sort_order) VALUES('/nowhere/bare','bare',1)", []).unwrap();
    let (status, body) = switch_on(&r, "bare", &PAGE).await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::NOT_FOUND, Some("That project has no manager chat")));
    let kept: i64 =
        open(&r.server).query_row("SELECT count(*) FROM manager_project_settings", [], |row| row.get(0)).unwrap();
    assert_eq!(kept, 0);

    // A project taken out of PPM keeps its manager row: off still reaches it, on does not.
    open(&r.server).execute("DELETE FROM projects WHERE name='bots-company'", []).unwrap();
    let (status, _) = switch_on(&r, "bots-company", &PAGE).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!approves(&r) && rows(&r).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_patch_still_only_turns_it_off_even_from_ppms_page() {
    let r = rig("pending");
    let (status, body) = send(&r, "PATCH", "/api/assistant/managers/bots-company", &PAGE, r#"{"approves":true}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("switch in Settings"), "{body}");
    assert!(!approves(&r));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_list_says_when_and_where_the_grant_in_force_was_given() {
    let r = rig("pending");
    let none = |r: &Rig| {
        let m = listed(r);
        assert!(m.get("approvedAt").is_none() && m.get("approvedBy").is_none(), "{m}");
    };
    none(&r);
    switch_on(&r, "bots-company", &PAGE).await;
    let m = listed(&r);
    assert_eq!((m["approves"].as_bool(), m["approvedBy"].as_str()), (Some(true), Some("settings")));
    assert!(m["approvedAt"].as_i64().unwrap() > 1_700_000_000_000);

    assert_eq!(switch_off(&r).await.0, StatusCode::OK);
    none(&r);

    // Granted again, this time on the card: the newest row speaks.
    let db = open(&r.server);
    assert!(grant(&db, &r.key, "mgr-1", "bots-company", GRANTED_ON_CARD).unwrap());
    assert_eq!(listed(&r)["approvedBy"], "card");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_grant_that_was_revoked_dates_nothing_and_a_foreign_reason_names_no_place() {
    let r = rig("pending");
    open(&r.server).execute("UPDATE manager_chats SET approves = 1", []).unwrap();
    let m = listed(&r);
    assert!(m.get("approvedAt").is_none(), "imported with no row: {m}");

    row(&r, "grant", GRANTED_ON_CARD, 1_000);
    row(&r, "revoke", "Revoked by the user in Settings", 2_000);
    let m = listed(&r);
    assert!(m.get("approvedAt").is_none() && m.get("approvedBy").is_none(), "newest row is a revoke: {m}");

    row(&r, "grant", "Imported", 3_000);
    let m = listed(&r);
    assert_eq!(m["approvedAt"], 3_000);
    assert!(m.get("approvedBy").is_none(), "{m}");
}
