//! ppm/39: the manager chat reviews every phase of a spec, the UI drawing included, and specs it
//! drives itself; a drawing that is ready wakes it like a submitted document.
use super::*;
use axum::body::Body;
use axum::http::Request;
use tower::ServiceExt;

struct Fixture {
    _tmp: tempfile::TempDir,
    s: Server,
    proj: std::path::PathBuf,
    proj_str: String,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let proj = tmp.path().join("proj");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&proj).unwrap();
    let s = crate::test_server(&home);
    let proj_str = proj.to_string_lossy().into_owned();
    let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [&proj_str])
        .unwrap();
    db.execute(
        "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,digest,telegram_detail,approves,assigned_by,assigned_at)
         VALUES(?1,?1,'mgr-1','claude',1,'title',1,'user',1)",
        [&proj_str],
    )
    .unwrap();
    s.spec_holds.set_hold_ms_for_test(60_000);
    Fixture { _tmp: tmp, s, proj, proj_str }
}

/// A spec whose requirements say `UI: yes`, driven by `driver`, with `design` drawn when given.
fn spec_with_drawing(f: &Fixture, slug: &str, driver: &str, design: Option<&str>) {
    let dir = f.proj.join("specs").join(slug);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("requirements.md"), "# Spec\n\nUI: yes\n").unwrap();
    let mut state = json!({
        "version": 1, "slug": slug, "title": slug, "kind": "feature",
        "workflow": "requirements-first", "checks": "standard",
        "createdAt": "2026-12-08T00:00:00.000Z", "updatedAt": "2026-12-08T00:00:00.000Z",
        "sessionId": driver, "approvals": {}, "tasks": {}
    });
    if let Some(d) = design {
        state["designSlug"] = json!(d);
    }
    let sd = state_dir(&f.s, &f.proj_str);
    std::fs::create_dir_all(&sd).unwrap();
    std::fs::write(sd.join(format!("{slug}.json")), state.to_string()).unwrap();
    let db = crate::storage::open_known(&f.s.home, Some(f.s.db_id)).unwrap();
    db.execute(
        "INSERT INTO spec_session_bindings(session_id,project,slug,task_id) VALUES(?1,'demo',?2,NULL)",
        rusqlite::params![driver, slug],
    )
    .unwrap();
}

fn draw(f: &Fixture, design: &str) {
    let d = f.proj.join("designs").join(design);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("index.html"), "<h1>Screens</h1>").unwrap();
}

async fn call_tool(s: &Server, sessions: bool, token: &str, name: &str, args: Value) -> (bool, String) {
    let app = if sessions {
        axum::Router::new().route("/mcp", axum::routing::post(mcp::sessions))
    } else {
        axum::Router::new().route("/mcp", axum::routing::post(mcp::handle))
    }
    .with_state(s.clone());
    let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}});
    let req = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    (
        v["result"]["isError"] == true,
        v["result"]["content"][0]["text"].as_str().unwrap_or_default().to_owned(),
    )
}

async fn wait_for_hold(s: &Server, slug: &str) -> Option<String> {
    for _ in 0..100 {
        if let Some(h) = s.spec_holds.held_snapshot().into_iter().find(|h| h.1 == slug) {
            return Some(h.2);
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    None
}

#[tokio::test(flavor = "multi_thread")]
async fn manager_reviews_the_drawing_of_a_spec_it_drives_and_status_says_it_waits() {
    let f = fixture();
    spec_with_drawing(&f, "own", "mgr-1", Some("own-screens"));
    draw(&f, "own-screens");
    f.s.sessions_tokens.insert_test("tok-mgr", "demo", "mgr-1");

    let (err, text) = call_tool(&f.s, true, "tok-mgr", "manager_spec_status", json!({"slug":"own"})).await;
    assert!(!err, "{text}");
    let data: Value = serde_json::from_str(text.split_once('\n').unwrap().1).unwrap();
    assert_eq!(data["spec"]["drawing"], "draft", "{text}");
    assert_eq!(data["spec"]["waitingForReview"], "drawing", "{text}");
    assert_eq!(data["spec"]["file"], "designs/own-screens/", "{text}");

    let (err, text) = call_tool(
        &f.s,
        true,
        "tok-mgr",
        "manager_spec_review",
        json!({"slug":"own","phase":"drawing","decision":"approve","reason":"The screens match the requirements."}),
    )
    .await;
    assert!(!err, "{text}");
    assert!(text.starts_with("Approved the UI drawing"), "{text}");
    let state: Value = serde_json::from_str(
        &std::fs::read_to_string(state_dir(&f.s, &f.proj_str).join("own.json")).unwrap(),
    )
    .unwrap();
    assert!(state["approvals"]["drawing"]["hash"].is_string(), "{state}");
    f.s.spec_holds.stop_all();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_ready_drawing_is_held_for_the_manager_and_wakes_it() {
    let f = fixture();
    // 1. The spec chat submits its drawing.
    spec_with_drawing(&f, "widget", "spec-1", Some("widget-screens"));
    draw(&f, "widget-screens");
    f.s.spec_tokens.insert_test("tok-spec", "demo", "spec-1");
    let (err, text) = call_tool(&f.s, false, "tok-spec", "spec_submit", json!({"phase":"drawing"})).await;
    assert!(!err, "{text}");
    assert_eq!(wait_for_hold(&f.s, "widget").await.as_deref(), Some("drawing"));

    // 2. Linking an existing drawing makes it ready at once.
    spec_with_drawing(&f, "gadget", "spec-2", None);
    draw(&f, "shared-screens");
    f.s.spec_tokens.insert_test("tok-spec-2", "demo", "spec-2");
    let (err, text) =
        call_tool(&f.s, false, "tok-spec-2", "spec_open_design", json!({"design":"shared-screens"})).await;
    assert!(!err, "{text}");
    assert!(text.contains("manager chat"), "{text}");
    assert_eq!(wait_for_hold(&f.s, "gadget").await.as_deref(), Some("drawing"));

    // 3. Nothing drawn yet: refused, nothing held.
    spec_with_drawing(&f, "empty", "spec-3", Some("empty-screens"));
    f.s.spec_tokens.insert_test("tok-spec-3", "demo", "spec-3");
    let (err, text) = call_tool(&f.s, false, "tok-spec-3", "spec_submit", json!({"phase":"drawing"})).await;
    assert!(err, "{text}");
    assert!(text.contains("no files yet"), "{text}");
    f.s.spec_holds.stop_all();
}

#[test]
fn spec_chat_is_told_the_manager_reviews_its_drawing() {
    let view = json!({
        "title": "Widget", "folder": "specs/widget", "kind": "feature", "checks": "standard",
        "order": ["requirements", "design", "tasks"], "current": "design",
        "needsDrawing": true, "drawing": "draft", "designSlug": "widget-screens",
        "changeRequests": [],
        "phases": {
            "requirements": { "file": "specs/widget/requirements.md", "status": "approved", "issues": [] },
            "design": { "file": "specs/widget/design.md", "status": "draft", "issues": [] }
        },
        "tasks": []
    });
    let user_only = crate::chat::shared_context::entries::build_spec_context(&view, "mcp", None);
    assert!(user_only.contains("waits for the user's approval"), "{user_only}");

    let mut with_manager = view.clone();
    with_manager["managerReviews"] = json!(true);
    let text = crate::chat::shared_context::entries::build_spec_context(&with_manager, "mcp", None);
    assert!(text.contains("spec_submit {\"phase\":\"drawing\"}"), "{text}");
    assert!(text.contains("the project's manager chat or the user approves it"), "{text}");
}

fn held_phases(s: &Server, slug: &str) -> Vec<String> {
    let mut phases: Vec<String> = s
        .spec_holds
        .held_snapshot()
        .into_iter()
        .filter(|h| h.1 == slug)
        .map(|h| h.2)
        .collect();
    phases.sort();
    phases
}

async fn wait_for_phases(s: &Server, slug: &str, want: &[&str]) -> Vec<String> {
    for _ in 0..100 {
        let got = held_phases(s, slug);
        if got == want {
            return got;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    held_phases(s, slug)
}

async fn spec_review_bodies(s: &Server, want: usize) -> Vec<String> {
    for _ in 0..100 {
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        crate::notifications::feed::ensure(&db).unwrap();
        let mut st = db
            .prepare("SELECT body FROM notification_feed WHERE kind='spec_review' ORDER BY id")
            .unwrap();
        let rows: Vec<String> = st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        if rows.len() >= want {
            return rows;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Vec::new()
}

/// A design.md submitted while the drawing is held, as the spec chat is told to write it meanwhile.
fn submit_design_doc(f: &Fixture, slug: &str, chat: &str) {
    manager_hold::on_spec_submitted(
        f.s.clone(),
        "demo".into(),
        f.proj_str.clone(),
        slug.into(),
        "design".into(),
        json!({"title": slug, "kind": "feature", "sessionId": chat}),
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_drawing_and_a_held_design_never_replace_each_other() {
    let f = fixture();
    {
        let db = crate::storage::open_known(&f.s.home, Some(f.s.db_id)).unwrap();
        crate::notifications::write(
            &db,
            "notifications",
            &json!({"events": {"spec_review": true}, "delay_seconds": 0, "telegram": false, "ntfy": false}),
        )
        .unwrap();
    }
    f.s.sessions_tokens.insert_test("tok-mgr", "demo", "mgr-1");

    // 1. Drawing submitted, then design.md: both stay held.
    spec_with_drawing(&f, "widget", "spec-1", Some("widget-screens"));
    draw(&f, "widget-screens");
    f.s.spec_tokens.insert_test("tok-spec", "demo", "spec-1");
    let (err, text) = call_tool(&f.s, false, "tok-spec", "spec_submit", json!({"phase":"drawing"})).await;
    assert!(!err, "{text}");
    assert_eq!(wait_for_phases(&f.s, "widget", &["drawing"]).await, ["drawing"]);
    submit_design_doc(&f, "widget", "spec-1");
    assert_eq!(wait_for_phases(&f.s, "widget", &["design", "drawing"]).await, ["design", "drawing"]);

    // 2. The manager approves the drawing: design.md's hold stands.
    let (err, text) = call_tool(
        &f.s,
        true,
        "tok-mgr",
        "manager_spec_review",
        json!({"slug":"widget","phase":"drawing","decision":"approve","reason":"Matches the requirements."}),
    )
    .await;
    assert!(!err, "{text}");
    assert_eq!(held_phases(&f.s, "widget"), ["design"]);

    // 3. Leaving the drawing to the user names the drawing, and design.md's hold stands.
    spec_with_drawing(&f, "gadget", "spec-2", Some("gadget-screens"));
    draw(&f, "gadget-screens");
    f.s.spec_tokens.insert_test("tok-spec-2", "demo", "spec-2");
    let (err, text) = call_tool(&f.s, false, "tok-spec-2", "spec_submit", json!({"phase":"drawing"})).await;
    assert!(!err, "{text}");
    assert_eq!(wait_for_phases(&f.s, "gadget", &["drawing"]).await, ["drawing"]);
    submit_design_doc(&f, "gadget", "spec-2");
    assert_eq!(wait_for_phases(&f.s, "gadget", &["design", "drawing"]).await, ["design", "drawing"]);
    let (err, text) = call_tool(
        &f.s,
        true,
        "tok-mgr",
        "manager_spec_review",
        json!({"slug":"gadget","phase":"drawing","decision":"leave_to_user","reason":"A visual choice for the user."}),
    )
    .await;
    assert!(!err, "{text}");
    let bodies = spec_review_bodies(&f.s, 1).await;
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    assert!(bodies[0].ends_with("the UI drawing (designs/gadget-screens/)"), "{bodies:?}");
    assert_eq!(held_phases(&f.s, "gadget"), ["design"]);
    f.s.spec_holds.stop_all();
}
