use super::*;
use crate::Server;

const DAY: i64 = 86_400_000;
const NOW: i64 = 1_900_000_000_000;

/// Project `p` with notes on: spec `widget` worked on by chat `spec-chat`, parent task `parent` with a child worked on by
/// `child-chat`, manager chat `boss`, and chat `outsider` in no batch.
fn rig() -> (tempfile::TempDir, Server) {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path());
    s._db_anchor.lock().unwrap().execute_batch(
        r#"INSERT INTO projects(name,path,sort_order) VALUES('p','/p',0);
        INSERT INTO project_settings(name,extra) VALUES('p','{"workNotes":true}');
        INSERT INTO spec_session_bindings(session_id,project,slug) VALUES('spec-chat','p','widget');
        INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES('/p','/p','boss','claude','user',1);
        INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,created_at,updated_at) VALUES('parent','/p',1,'Batch','x','today','must',1,1);
        INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,parent_id,working_session_id,created_at,updated_at) VALUES('child','/p',2,'Item','x','today','must','parent','child-chat',1,1);"#,
    )
    .unwrap();
    (dir, s)
}
fn who(session: &str) -> Who {
    Who { project: "p".into(), session: session.into() }
}
fn note(kind: &str, text: &str) -> Value {
    json!({"work_kind":"spec","work_ref":"widget","kind":kind,"text":text})
}
fn plain(text: &str) -> String {
    crate::memory::redact_secrets(text)
}
fn try_add(s: &Server, session: &str, args: Value, now: i64) -> Result<Value, Failure> {
    add(&mut s._db_anchor.lock().unwrap(), &plain, &who(session), &args, now)
}
fn texts(s: &Server, session: &str, args: Value) -> Vec<String> {
    let list = read(&s._db_anchor.lock().unwrap(), &who(session), &args).unwrap();
    list["notes"].as_array().unwrap().iter().map(|n| n["text"].as_str().unwrap().to_owned()).collect()
}
fn batch() -> Value {
    json!({"work_kind":"spec","work_ref":"widget"})
}

#[test]
fn a_chat_outside_the_batch_can_neither_write_nor_read() {
    let (_d, s) = rig();
    assert_eq!(try_add(&s, "outsider", note("finding", "x"), NOW).unwrap_err().0, StatusCode::FORBIDDEN);
    assert!(read(&s._db_anchor.lock().unwrap(), &who("outsider"), &batch()).is_err());
    try_add(&s, "spec-chat", note("finding", "found it"), NOW).unwrap();
    assert_eq!(texts(&s, "spec-chat", batch()), ["found it"]);
}

#[test]
fn only_the_manager_announces_and_announcements_are_read_first() {
    let (_d, s) = rig();
    assert_eq!(try_add(&s, "spec-chat", note("announce", "stop"), NOW).unwrap_err().0, StatusCode::FORBIDDEN);
    try_add(&s, "spec-chat", note("progress", "half"), NOW).unwrap();
    try_add(&s, "boss", note("announce", "use v2"), NOW).unwrap();
    assert_eq!(texts(&s, "spec-chat", batch()), ["use v2", "half"]);
}

#[test]
fn a_child_of_the_parent_task_is_in_the_task_batch() {
    let (_d, s) = rig();
    let args = json!({"work_kind":"task","work_ref":"#1","kind":"verdict","difficulty":"hard","item_ref":"#2","text":"ok"});
    try_add(&s, "child-chat", args.clone(), NOW).unwrap();
    assert!(try_add(&s, "spec-chat", args, NOW).is_err());
    // Stored under the task's id, however it was named.
    assert_eq!(texts(&s, "boss", json!({"work_kind":"task","work_ref":"parent"})), ["ok"]);
    // Named by the child, answered with the parent's code.
    assert_eq!(read(&s._db_anchor.lock().unwrap(), &who("boss"), &json!({"work_kind":"task","work_ref":"#2"})).unwrap()["task"], "p/1");
}

#[test]
fn the_assistant_reads_but_does_not_write() {
    let (_d, s) = rig();
    try_add(&s, "spec-chat", note("finding", "a"), NOW).unwrap();
    let assistant = Who { project: "__assistant__".into(), session: "a1".into() };
    let mut db = s._db_anchor.lock().unwrap();
    assert!(add(&mut db, &plain, &assistant, &note("finding", "b"), NOW).is_err());
    let list = read(&db, &assistant, &json!({"project":"p","work_kind":"spec","work_ref":"widget"})).unwrap();
    assert_eq!(list["notes"].as_array().unwrap().len(), 1);
}

#[test]
fn a_secret_is_redacted_before_it_is_stored() {
    let (_d, s) = rig();
    let secret = "ghp_0123456789abcdefghijklmnopqrstuvwxyz";
    try_add(&s, "spec-chat", note("finding", &format!("token {secret} works")), NOW).unwrap();
    let stored: String = s._db_anchor.lock().unwrap().query_row("SELECT text FROM work_notes", [], |r| r.get(0)).unwrap();
    assert!(!stored.contains(secret), "{stored}");
}

#[test]
fn length_row_cap_and_switch_are_enforced() {
    let (_d, s) = rig();
    assert!(try_add(&s, "spec-chat", note("finding", &"é".repeat(MAX_CHARS + 1)), NOW).is_err());
    for _ in 0..MAX_ROWS {
        try_add(&s, "spec-chat", note("progress", "n"), NOW).unwrap();
    }
    assert!(try_add(&s, "spec-chat", note("progress", "one too many"), NOW).is_err());
    s._db_anchor.lock().unwrap().execute("UPDATE project_settings SET extra='{}'", []).unwrap();
    assert!(read(&s._db_anchor.lock().unwrap(), &who("boss"), &batch()).is_err());
}

#[test]
fn a_spec_name_the_specs_rule_refuses_is_no_batch_even_with_a_folder() {
    let (d, s) = rig();
    std::fs::create_dir_all(d.path().join("specs/C:")).unwrap();
    s._db_anchor.lock().unwrap().execute("UPDATE projects SET path=?1 WHERE name='p'", [d.path().to_str().unwrap()]).unwrap();
    s._db_anchor.lock().unwrap().execute("UPDATE manager_chats SET project_path=?1", [d.path().to_str().unwrap()]).unwrap();
    let args = json!({"work_kind":"spec","work_ref":"C:","kind":"finding","text":"x"});
    assert_eq!(try_add(&s, "boss", args, NOW).unwrap_err().0, StatusCode::BAD_REQUEST);
}

fn prune(db: &rusqlite::Connection, spec_closed: Option<i64>, now: i64) {
    for batch in stored(db).unwrap() {
        drop_closed(db, &batch, spec_closed, now).unwrap();
    }
}

#[test]
fn a_note_added_while_the_prune_checks_keeps_its_batch() {
    let (_d, s) = rig();
    try_add(&s, "spec-chat", note("finding", "old"), NOW).unwrap();
    let listed = stored(&s._db_anchor.lock().unwrap()).unwrap();
    try_add(&s, "spec-chat", note("finding", "new"), NOW + 31 * DAY).unwrap();
    let removed = drop_closed(&s._db_anchor.lock().unwrap(), &listed[0], Some(NOW), NOW + 31 * DAY).unwrap();
    assert_eq!(removed, 0);
    assert_eq!(texts(&s, "spec-chat", batch()), ["old", "new"]);
}

#[test]
fn notes_go_thirty_days_after_their_batch_closed() {
    let (_d, s) = rig();
    try_add(&s, "spec-chat", note("finding", "spec"), NOW).unwrap();
    try_add(&s, "child-chat", json!({"work_kind":"task","work_ref":"#1","kind":"finding","text":"task"}), NOW).unwrap();
    let db = s._db_anchor.lock().unwrap();
    let count = || db.query_row("SELECT count(*) FROM work_notes", [], |r| r.get::<_, i64>(0)).unwrap();
    // Both batches still open: nothing goes, however old.
    prune(&db, None, NOW + 400 * DAY).unwrap();
    assert_eq!(count(), 2);
    db.execute("UPDATE tasks SET closed_at=?1 WHERE id='parent'", [NOW]).unwrap();
    prune(&db, Some(NOW), NOW + 29 * DAY).unwrap();
    assert_eq!(count(), 2);
    prune(&db, Some(NOW), NOW + 31 * DAY).unwrap();
    assert_eq!(count(), 0);
}

#[test]
fn two_chats_writing_at_once_lose_nothing() {
    let (d, s) = rig();
    let home = d.path();
    std::thread::scope(|scope| {
        for session in ["spec-chat", "boss"] {
            scope.spawn(move || {
                let mut db = crate::storage::open(home).unwrap();
                for _ in 0..50 {
                    add(&mut db, &plain, &who(session), &note("progress", "n"), NOW).unwrap();
                }
            });
        }
    });
    let count: i64 = s._db_anchor.lock().unwrap().query_row("SELECT count(*) FROM work_notes", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 100);
}

#[test]
fn an_old_database_gets_the_table_and_opens_again() {
    let dir = tempfile::tempdir().unwrap();
    {
        let db = crate::storage::open(dir.path()).unwrap();
        db.execute_batch("DROP TABLE work_notes; PRAGMA user_version=23;").unwrap();
    }
    for _ in 0..2 {
        let db = crate::storage::open(dir.path()).unwrap();
        db.query_row("SELECT count(*) FROM work_notes", [], |r| r.get::<_, i64>(0)).unwrap();
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, crate::storage::SCHEMA_VERSION);
    }
}

#[test]
fn the_user_announces_from_the_ui() {
    let (_d, s) = rig();
    let mut db = s._db_anchor.lock().unwrap();
    add(&mut db, &plain, &Who::user("p"), &note("announce", "from me"), NOW).unwrap();
    let list = read(&db, &Who::user("p"), &batch()).unwrap();
    assert_eq!(list["notes"][0]["author_kind"], "user");
}

#[test]
fn a_spec_is_closed_only_when_every_task_box_is_ticked() {
    use sha2::{Digest, Sha256};
    let (d, s) = rig();
    let project = d.path().join("proj");
    let spec = project.join("specs/widget");
    let state = s.home.join("specs").join(&format!("{:x}", Sha256::digest(project.to_str().unwrap().as_bytes()))[..16]);
    std::fs::create_dir_all(&spec).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("widget.json"), r#"{"updatedAt":"2026-01-02T00:00:00.000Z","tasks":{"1":{"status":"done"}}}"#).unwrap();
    std::fs::write(spec.join("tasks.md"), "- [x] 1. a\n- [ ] 2. b\n").unwrap();
    assert_eq!(crate::specs::closed_at(&s, project.to_str().unwrap(), "widget"), None);
    std::fs::write(spec.join("tasks.md"), "- [x] 1. a\n- [x] 2. b\n- [ ]* 3. optional\n").unwrap();
    assert_eq!(crate::specs::closed_at(&s, project.to_str().unwrap(), "widget"), Some(1_767_312_000_000));
}

/// `tools/list` or `tools/call` on `/api/sessions-mcp`, as a chat's MCP client sends it.
async fn mcp(s: &crate::Server, token: &str, method: &str, params: Value) -> Value {
    use tower::ServiceExt;
    let app = axum::Router::new().route("/mcp", axum::routing::post(crate::specs::mcp::sessions)).with_state(s.clone());
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(axum::body::Body::from(json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string()))
        .unwrap();
    let bytes = axum::body::to_bytes(app.oneshot(request).await.unwrap().into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice::<Value>(&bytes).unwrap()["result"].clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_endpoint_offers_the_tools_only_while_notes_are_on() {
    let (_d, s) = rig();
    s.sessions_tokens.insert_test("chat", "p", "spec-chat");
    s.sessions_tokens.insert_test("assistant", "__assistant__", "assistant-1");
    let names = |listed: &Value| listed["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).filter(|n| n.starts_with("work_note")).map(str::to_owned).collect::<Vec<_>>();
    assert_eq!(names(&mcp(&s, "chat", "tools/list", json!({})).await), ["work_note_add", "work_notes_read"]);
    assert_eq!(names(&mcp(&s, "assistant", "tools/list", json!({})).await), ["work_notes_read"]);

    let add = json!({"name":"work_note_add","arguments":note("finding", "the build needs --locked")});
    assert_eq!(mcp(&s, "chat", "tools/call", add.clone()).await["isError"], false);
    let read = mcp(&s, "chat", "tools/call", json!({"name":"work_notes_read","arguments":batch()})).await;
    assert!(read["content"][0]["text"].as_str().unwrap().contains("the build needs --locked"));

    s._db_anchor.lock().unwrap().execute("UPDATE project_settings SET extra='{}'", []).unwrap();
    assert!(names(&mcp(&s, "chat", "tools/list", json!({})).await).is_empty());
    assert_eq!(mcp(&s, "chat", "tools/call", add).await["isError"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_ui_turns_notes_on_announces_and_reads_them() {
    use tower::ServiceExt;
    let (_d, s) = rig();
    s._db_anchor.lock().unwrap().execute("DELETE FROM project_settings", []).unwrap();
    let app = crate::work_notes::routes::routes().with_state(s.clone());
    let call = |method: &str, uri: &str, body: Value| {
        let request = axum::http::Request::builder().method(method).uri(uri).header("Content-Type", "application/json").body(axum::body::Body::from(body.to_string())).unwrap();
        let app = app.clone();
        async move {
            let response = app.oneshot(request).await.unwrap();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        }
    };
    let list = "/api/project/p/work-notes?work_kind=spec&work_ref=widget";
    assert_eq!(call("GET", list, json!({})).await["data"]["on"], false);
    let announce = json!({"work_kind":"spec","work_ref":"widget","text":"freeze the schema"});
    assert_eq!(call("POST", "/api/project/p/work-notes", announce.clone()).await["ok"], false);
    assert_eq!(call("PUT", "/api/project/p/work-notes/switch", json!({"on":true})).await["ok"], true);
    assert_eq!(call("POST", "/api/project/p/work-notes", announce).await["ok"], true);
    let read = call("GET", list, json!({})).await;
    assert_eq!(read["data"]["notes"][0]["text"], "freeze the schema");
    assert_eq!(read["data"]["notes"][0]["kind"], "announce");
}

fn task_note(work_ref: &str, text: &str) -> Value {
    json!({"work_kind":"task","work_ref":work_ref,"kind":"finding","text":text})
}

#[test]
fn a_task_ref_that_names_another_project_is_refused() {
    let (_d, s) = rig();
    for good in ["p/1", "P/#1", "#1", "1", "parent"] {
        try_add(&s, "child-chat", task_note(good, good), NOW).unwrap_or_else(|e| panic!("{good}: {}", e.1));
    }
    for bad in ["other/1", "a/p/1", "other/#1"] {
        assert!(try_add(&s, "child-chat", task_note(bad, bad), NOW).is_err(), "{bad} was accepted");
    }
}

#[test]
fn a_child_task_ref_lands_in_the_parents_batch() {
    let (_d, s) = rig();
    s._db_anchor.lock().unwrap().execute_batch(
        "INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,parent_id,working_session_id,created_at,updated_at) VALUES('sibling','/p',3,'Item 2','x','today','must','parent','sibling-chat',1,1);",
    ).unwrap();
    try_add(&s, "child-chat", task_note("#2", "from the child"), NOW).unwrap();
    assert_eq!(texts(&s, "sibling-chat", json!({"work_kind":"task","work_ref":"#1"})), ["from the child"]);
}

#[test]
fn a_chat_reads_a_capped_page_and_can_ask_for_the_older_notes() {
    let (_d, s) = rig();
    try_add(&s, "boss", note("announce", "keep the schema"), NOW).unwrap();
    for i in 0..100 {
        try_add(&s, "spec-chat", note("progress", &format!("n{i}")), NOW).unwrap();
    }
    let page = |args: Value| read(&s._db_anchor.lock().unwrap(), &who("spec-chat"), &args).unwrap();
    let first = page(batch());
    let notes = first["notes"].as_array().unwrap();
    assert!(notes.len() <= 40, "{} notes in one call", notes.len());
    assert_eq!(notes[0]["text"], "keep the schema");
    assert_eq!(notes.last().unwrap()["text"], "n99");
    assert!(first["older"].as_i64().unwrap() > 0);

    // Paging reaches every note.
    let mut seen = std::collections::BTreeSet::new();
    let mut args = batch();
    loop {
        let got = page(args.clone());
        seen.extend(got["notes"].as_array().unwrap().iter().map(|n| n["id"].as_i64().unwrap()));
        let Some(before) = got["next_before_id"].as_i64() else { break };
        args["before_id"] = json!(before);
    }
    assert_eq!(seen.len(), 101);
    // The web page still gets all of them.
    let all = read(&s._db_anchor.lock().unwrap(), &Who::user("p"), &batch()).unwrap();
    assert_eq!(all["notes"].as_array().unwrap().len(), 101);
}

#[test]
fn a_claimed_task_hears_only_the_newest_announcements_and_how_many_more_there_are() {
    let (_d, s) = rig();
    for i in 0..25 {
        try_add(&s, "boss", note("announce", &format!("a{i}.")), NOW).unwrap();
    }
    let text = announcements(&s._db_anchor.lock().unwrap(), "p", "widget").unwrap().unwrap();
    assert!(text.contains("a24.") && !text.contains("a0."), "{text}");
    assert!(text.contains("15 older"), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_whose_folder_is_away_keeps_its_spec_notes() {
    let (_d, s) = rig();
    try_add(&s, "spec-chat", note("finding", "old"), 1).unwrap();
    crate::storage_retention::prune_work_notes_now(&s).await;
    assert_eq!(texts(&s, "spec-chat", batch()), ["old"]);
}
