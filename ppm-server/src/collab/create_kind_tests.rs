//! `create_session`'s `kind` through the real create path: where ordinary work asked for on Codex goes once the Codex
//! week is down to its reserve, what is stored for the chat and what the result says.
use super::*;

/// 2026-12-08 10:00Z, in a week that resets 2026-12-14.
const MID_WEEK: i64 = 1_796_724_000_000;
const CALLER: &str = "22222222-2222-4222-8222-222222222222";

fn weekly(used: f64) -> Value {
    json!({"sevenDay":used,"weekly":{"utilization":used,"windowHours":168.0,"resetsAt":"2026-12-14T00:00:00Z"}})
}

/// A project with a parent chat (`parent_provider`), asking before nothing, and a Codex account `c0` used at `used` of
/// its week with its daily guard off, so only the reserve can hold work back.
fn world(dir: &std::path::Path, parent_provider: &str, used: f64) -> Server {
    let home = dir.join("home");
    let proj = dir.join("proj");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&proj).unwrap();
    let server = crate::test_server(&home);
    server.account_codex.set_clock(MID_WEEK);
    crate::accounts::seed_codex_guarded(&server, "c0", std::path::Path::new("/homes/c0"), false);
    server.account_codex.set_quota("c0", weekly(used));
    let db = server._db_anchor.lock().unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?,0)", [proj.to_str().unwrap()]).unwrap();
    db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?,'demo','Parent','2026-12-01T00:00:00.000Z')", [CALLER]).unwrap();
    db.execute("INSERT INTO chat_permission_modes(id,mode) VALUES(?,'acceptEdits')", [CALLER]).unwrap();
    if parent_provider == "codex" {
        db.execute("INSERT INTO codex_sessions(id) VALUES(?)", [CALLER]).unwrap();
    }
    db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?)", [json!({"session_collab": {"askBeforeCreate": false}}).to_string()]).unwrap();
    drop(db);
    server
}

async fn create(server: &Server, args: Value) -> Result<Value, Failure> {
    let out = call_with_deliver(
        server.clone(),
        "demo".into(),
        CALLER.into(),
        args,
        |p: &str| matches!(p, "claude" | "codex" | "antigravity"),
        |_, _, _, _, _, _, _, _| async { Ok(()) },
    )
    .await?;
    assert_ne!(out["isError"], true, "{out}");
    Ok(serde_json::from_str(out["content"][0]["text"].as_str().unwrap()).unwrap())
}

fn kind_row(server: &Server, child: &str) -> Option<(String, String, Option<String>)> {
    let db = server._db_anchor.lock().unwrap();
    crate::accounts::chat_work_kind::of_session(&db, child).unwrap()
}

#[tokio::test]
async fn ordinary_work_asked_for_on_codex_runs_on_claude_once_the_week_is_at_the_reserve() {
    let dir = tempfile::tempdir().unwrap();
    let server = world(dir.path(), "claude", 0.75);
    let created = create(&server, json!({"title":"Fix it","task":"fix the bug","provider":"codex","model":"gpt-6-astra","kind":"code"})).await.unwrap();
    assert_eq!(created["providerId"], "claude", "{created}");
    assert_eq!(created["routed"]["from"], "codex");
    assert_eq!(created["routed"]["to"], "claude");
    assert!(created["routed"]["reason"].as_str().unwrap().contains("Codex reserve reached: 75%"), "{created}");
    assert_ne!(created["model"], "gpt-6-astra", "a Codex model name is not carried to Claude");
    let child = created["sessionId"].as_str().unwrap();
    assert_eq!(kind_row(&server, child), None, "only a Codex chat has a kind row");
    let db = server._db_anchor.lock().unwrap();
    let rows: i64 = db.query_row("SELECT count(*) FROM codex_sessions WHERE id=?", [child], |r| r.get(0)).unwrap();
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn work_with_no_kind_counts_as_code_and_an_inherited_codex_provider_is_routed_too() {
    let dir = tempfile::tempdir().unwrap();
    let server = world(dir.path(), "codex", 0.75);
    let created = create(&server, json!({"title":"Anything","task":"do it"})).await.unwrap();
    assert_eq!(created["providerId"], "claude", "{created}");
    assert!(created["routed"].is_object());
}

#[tokio::test]
async fn media_script_and_codex_only_stay_on_codex_and_are_stored_with_their_kind() {
    let dir = tempfile::tempdir().unwrap();
    let server = world(dir.path(), "claude", 0.75);
    for (kind, reason) in [("media", None), ("script", None), ("codex-only", Some("needs native video input"))] {
        let mut args = json!({"title": format!("{kind} work"), "task": "do it", "provider": "codex", "kind": kind});
        if let Some(reason) = reason {
            args["kindReason"] = json!(reason);
        }
        let created = create(&server, args).await.unwrap();
        assert_eq!(created["providerId"], "codex", "{created}");
        assert_eq!(created["kind"], kind);
        assert!(created.get("routed").is_none());
        let row = kind_row(&server, created["sessionId"].as_str().unwrap()).expect("a Codex chat keeps its kind");
        assert_eq!((row.0.as_str(), row.1.as_str(), row.2.as_deref()), (kind, "ai", reason));
    }
}

#[tokio::test]
async fn below_the_reserve_line_ordinary_work_stays_on_codex_and_keeps_its_kind() {
    let dir = tempfile::tempdir().unwrap();
    let server = world(dir.path(), "claude", 0.5);
    let created = create(&server, json!({"title":"Review","task":"review it","provider":"codex","kind":"review"})).await.unwrap();
    assert_eq!(created["providerId"], "codex");
    assert_eq!(created["kind"], "review");
    assert_eq!(kind_row(&server, created["sessionId"].as_str().unwrap()).unwrap().0, "review");
    let dflt = create(&server, json!({"title":"Plain","task":"do it","provider":"codex"})).await.unwrap();
    assert_eq!(kind_row(&server, dflt["sessionId"].as_str().unwrap()).unwrap().0, "code", "no kind is stored as code");
}

#[tokio::test]
async fn a_claude_chat_is_never_touched_by_the_reserve() {
    let dir = tempfile::tempdir().unwrap();
    let server = world(dir.path(), "claude", 0.99);
    let created = create(&server, json!({"title":"Claude work","task":"do it","provider":"claude","kind":"code"})).await.unwrap();
    assert_eq!(created["providerId"], "claude");
    assert!(created.get("routed").is_none());
}

/// No Claude account can be picked and the reserve holds Codex back: the chat is not created, in words that name both.
#[tokio::test]
async fn it_is_refused_when_claude_cannot_take_it_either() {
    let dir = tempfile::tempdir().unwrap();
    let server = world(dir.path(), "claude", 0.75);
    // A Claude account exists but is switched off, so none can be picked (one that is merely used up still is).
    crate::accounts::seed_claude_account(&server, "a1", "token");
    server
        ._db_anchor
        .lock()
        .unwrap()
        .execute("UPDATE managed_accounts SET metadata=json_set(metadata,'$.status','disabled') WHERE provider='claude' AND id='a1'", [])
        .unwrap();
    let before: i64 = server._db_anchor.lock().unwrap().query_row("SELECT count(*) FROM chat_sessions", [], |r| r.get(0)).unwrap();
    let err = create(&server, json!({"title":"Fix it","task":"fix the bug","provider":"codex","kind":"test"})).await.unwrap_err();
    assert!(err.1.contains("Codex reserve reached") && err.1.contains("No Claude account can take it either"), "{}", err.1);
    let after: i64 = server._db_anchor.lock().unwrap().query_row("SELECT count(*) FROM chat_sessions", [], |r| r.get(0)).unwrap();
    assert_eq!(before, after, "nothing was created");
    // The same refusal never touches work that may spend the reserve.
    let created = create(&server, json!({"title":"Pictures","task":"draw","provider":"codex","kind":"media"})).await.unwrap();
    assert_eq!(created["providerId"], "codex");
}

#[tokio::test]
async fn a_bad_kind_is_refused_before_anything_is_created() {
    let dir = tempfile::tempdir().unwrap();
    let server = world(dir.path(), "claude", 0.1);
    for args in [
        json!({"title":"x","task":"y","kind":"research"}),
        json!({"title":"x","task":"y","provider":"codex","kind":"codex-only"}),
    ] {
        assert!(create(&server, args).await.is_err());
    }
    let count: i64 = server._db_anchor.lock().unwrap().query_row("SELECT count(*) FROM chat_sessions WHERE id<>?", [CALLER], |r| r.get(0)).unwrap();
    assert_eq!(count, 0);
}
