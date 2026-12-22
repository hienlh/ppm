//! `create_session`'s `kind` through the real create path: where ordinary work asked for on Codex goes once the Codex
//! week is down to its reserve, what is stored for the chat and what the result says.
use super::*;

/// 2026-12-08 10:00Z, in a week that resets 2026-12-14.
const MID_WEEK: i64 = 1_796_724_000_000;
pub(super) const CALLER: &str = "22222222-2222-4222-8222-222222222222";

fn weekly(used: f64) -> Value {
    json!({"sevenDay":used,"weekly":{"utilization":used,"windowHours":168.0,"resetsAt":"2026-12-14T00:00:00Z"}})
}

/// `world_with` and a 30% reserve on `c0`, as the user's own setting gives it.
pub(super) fn world(dir: &std::path::Path, parent_provider: &str, used: f64) -> Server {
    world_with(dir, parent_provider, used, Some(30))
}

/// A project with a parent chat (`parent_provider`), asking before nothing, and a Codex account `c0` used at `used` of
/// its week with its daily guard off, so only the reserve can hold work back. `reserve` is the account's reserve
/// percent; `None` leaves it at the default.
fn world_with(dir: &std::path::Path, parent_provider: &str, used: f64, reserve: Option<u64>) -> Server {
    let home = dir.join("home");
    let proj = dir.join("proj");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&proj).unwrap();
    let server = crate::test_server(&home);
    server.account_codex.set_clock(MID_WEEK);
    crate::accounts::seed_codex_guarded(&server, "c0", std::path::Path::new("/homes/c0"), false);
    server.account_codex.set_quota("c0", weekly(used));
    let db = server._db_anchor.lock().unwrap();
    if let Some(percent) = reserve {
        let mut account = crate::accounts::store::account(&db, "codex", "c0").unwrap().unwrap();
        crate::accounts::codex_reserve::apply_patch(&mut account, &json!({"percent": percent})).unwrap();
        crate::accounts::store::update(&db, "codex", &account).unwrap();
    }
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

pub(super) async fn create(server: &Server, args: Value) -> Result<Value, Failure> {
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

/// No reserve set (the default): ordinary work asked for on Codex starts on Codex however full the week is, is not
/// rerouted and not refused, and still keeps the kind it declared.
#[tokio::test]
async fn with_no_reserve_set_ordinary_work_stays_on_codex_at_any_use_of_the_week() {
    let dir = tempfile::tempdir().unwrap();
    let server = world_with(dir.path(), "claude", 0.99, None);
    let created = create(&server, json!({"title":"Fix it","task":"fix the bug","provider":"codex","kind":"code"})).await.unwrap();
    assert_eq!(created["providerId"], "codex", "{created}");
    assert!(created.get("routed").is_none(), "{created}");
    assert_eq!(kind_row(&server, created["sessionId"].as_str().unwrap()).unwrap().0, "code");
    let dir_inherited = tempfile::tempdir().unwrap();
    let inherited = world_with(dir_inherited.path(), "codex", 0.99, None);
    let created = create(&inherited, json!({"title":"Anything","task":"do it"})).await.unwrap();
    assert_eq!(created["providerId"], "codex", "{created}");
    assert!(created.get("routed").is_none());
    // The same week with a reserve set on the account is held back as before.
    let dir = tempfile::tempdir().unwrap();
    let held = world_with(dir.path(), "claude", 0.99, Some(30));
    let created = create(&held, json!({"title":"Fix it","task":"fix the bug","provider":"codex","kind":"code"})).await.unwrap();
    assert_eq!(created["providerId"], "claude", "{created}");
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

fn chats_created(server: &Server) -> i64 {
    server._db_anchor.lock().unwrap().query_row("SELECT count(*) FROM chat_sessions WHERE id<>?", [CALLER], |r| r.get(0)).unwrap()
}

/// Every Claude account is used up (96% of its 5-hour window): a Claude chat would fail on its first turn, so the work
/// is not created there. The look at Claude moves nothing in its rotation.
#[tokio::test]
async fn it_is_refused_when_every_claude_account_is_used_up() {
    let dir = tempfile::tempdir().unwrap();
    let server = world(dir.path(), "claude", 0.75);
    crate::accounts::seed_claude_account(&server, "a1", "token");
    crate::accounts::seed_claude_usage(&server, "a1", 0.97, 0.5);
    let cursor = crate::accounts::round_robin_cursor(&server);
    let err = create(&server, json!({"title":"Fix it","task":"fix the bug","provider":"codex","kind":"test"})).await.unwrap_err();
    assert!(err.1.contains("Codex reserve reached") && err.1.contains("No Claude account can take it either"), "{}", err.1);
    assert_eq!(chats_created(&server), 0, "nothing was created");
    assert_eq!(crate::accounts::round_robin_cursor(&server), cursor, "the look consumed no rotation");
    // Work that may spend the reserve never asks Claude at all.
    let created = create(&server, json!({"title":"Pictures","task":"draw","provider":"codex","kind":"media"})).await.unwrap();
    assert_eq!(created["providerId"], "codex");
}

/// With room on one Claude account the work goes there, and an account no one has read yet counts as room.
#[tokio::test]
async fn it_goes_to_claude_when_an_account_has_room_or_has_not_been_read() {
    for usage in [Some((0.40, 0.30)), None] {
        let dir = tempfile::tempdir().unwrap();
        let server = world(dir.path(), "claude", 0.75);
        crate::accounts::seed_claude_account(&server, "a1", "token");
        if let Some((five_hour, weekly)) = usage {
            crate::accounts::seed_claude_usage(&server, "a1", five_hour, weekly);
        }
        let created = create(&server, json!({"title":"Fix it","task":"fix the bug","provider":"codex","kind":"code"})).await.unwrap();
        assert_eq!(created["providerId"], "claude", "{usage:?}: {created}");
    }
}

/// A disabled Claude account cannot take the work either; the same refusal.
#[tokio::test]
async fn it_is_refused_when_the_only_claude_account_is_switched_off() {
    let dir = tempfile::tempdir().unwrap();
    let server = world(dir.path(), "claude", 0.75);
    crate::accounts::seed_claude_account(&server, "a1", "token");
    server
        ._db_anchor
        .lock()
        .unwrap()
        .execute("UPDATE managed_accounts SET metadata=json_set(metadata,'$.status','disabled') WHERE provider='claude' AND id='a1'", [])
        .unwrap();
    let err = create(&server, json!({"title":"Fix it","task":"fix the bug","provider":"codex","kind":"test"})).await.unwrap_err();
    assert!(err.1.contains("No Claude account can take it either"), "{}", err.1);
}

/// Claude is not an enabled provider: the answer is the reserve's refusal, not "`provider` must be claude, codex...".
#[tokio::test]
async fn it_is_refused_in_the_reserves_words_when_claude_is_not_an_enabled_provider() {
    let dir = tempfile::tempdir().unwrap();
    let server = world(dir.path(), "codex", 0.75);
    let err = call_with_deliver(
        server.clone(),
        "demo".into(),
        CALLER.into(),
        json!({"title":"Fix it","task":"fix the bug","kind":"code"}),
        |p: &str| matches!(p, "codex" | "antigravity"),
        |_, _, _, _, _, _, _, _| async { Ok(()) },
    )
    .await
    .unwrap_err();
    assert!(err.1.contains("Codex reserve reached") && err.1.contains("No Claude account can take it either"), "{}", err.1);
}

/// A `provider` that is not text is refused as such, even when the work would otherwise have been routed.
#[tokio::test]
async fn a_provider_that_is_not_text_is_not_routed_around() {
    let dir = tempfile::tempdir().unwrap();
    let server = world(dir.path(), "codex", 0.75);
    let err = create(&server, json!({"title":"Fix it","task":"t","provider":5,"kind":"code"})).await.unwrap_err();
    assert!(err.1.contains("`provider` must be"), "{}", err.1);
    assert_eq!(chats_created(&server), 0);
}

/// A Codex account under a credit hold is not somewhere a new chat could run, so it does not keep the route on Codex.
#[tokio::test]
async fn an_account_under_a_credit_hold_does_not_keep_the_work_on_codex() {
    let dir = tempfile::tempdir().unwrap();
    let server = world(dir.path(), "claude", 0.75);
    crate::accounts::seed_codex_guarded(&server, "c1", std::path::Path::new("/homes/c1"), false);
    server.account_codex.set_quota("c1", weekly(0.10));
    {
        let db = server._db_anchor.lock().unwrap();
        let mut held = crate::accounts::store::account(&db, "codex", "c1").unwrap().unwrap();
        held["creditHold"] = json!({"reason":"workspace credits depleted","until": 4_102_444_800i64, "incidentId": "none"});
        crate::accounts::store::update(&db, "codex", &held).unwrap();
    }
    // c0 is at the line, c1 has room but is held: nothing can take ordinary Codex work, so it goes to Claude.
    let created = create(&server, json!({"title":"Fix it","task":"fix the bug","provider":"codex","kind":"code"})).await.unwrap();
    assert_eq!(created["providerId"], "claude", "{created}");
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
