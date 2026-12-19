//! A chat turn waits out a database whose write lock another connection holds for 8 s (longer than SQLite used to
//! wait, 5 s) and then runs, instead of dying with "database is locked"; while it waits, the chat says so.
use super::*;
use crate::storage::busy_wait::hold_write_lock;
use std::time::{Duration, Instant};

/// Claude (stream-json): a plain message is answered at once (`tests/e2e/fixtures/send-now-fake-claude.py`).
const FAKE_CLAUDE: &str = include_str!("../../../tests/e2e/fixtures/send-now-fake-claude.py");

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_turn_waits_for_a_database_held_for_eight_seconds_and_then_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    let server = crate::test_server(tmp.path().join("ppm-home"));
    let sid = {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
        crate::chat::sessions::insert_session(&db, "demo", "t", false).unwrap().0
    };
    let cli_dir = tmp.path().join("cli");
    std::fs::create_dir_all(&cli_dir).unwrap();
    let cli = cli_dir.join("fake-cli.py");
    crate::test_fakes::write_fake(&cli, FAKE_CLAUDE);
    set_test_cli(&proj, cli.as_os_str());
    let chat = open_for_delivery_provider(server.clone(), "demo".into(), sid, "claude").await.unwrap();
    let mut events = chat.events();

    let held = hold_write_lock(&server.home.join("ppm-rs.db"), Duration::from_secs(8));
    let started = Instant::now();
    chat.submit(json!({"type":"message","content":"hello while busy","permissionMode":"bypassPermissions","clientMessageId":"c-busy","_fromUserSocket":true}))
        .unwrap();
    let (mut said_waiting, mut errors, mut seen) = (false, Vec::new(), Vec::new());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    let done = loop {
        let ev = tokio::time::timeout_at(deadline, events.recv())
            .await
            .unwrap_or_else(|_| panic!("the turn never ended; events {seen:?}"))
            .expect("events");
        seen.push(format!("{} {}", ev["type"], ev.get("message").or(ev.get("phase")).unwrap_or(&Value::Null)));
        if ev["type"] == "status_update" && ev["message"] == "Waiting for the database..." {
            said_waiting = true;
        }
        if ev["type"] == "error" {
            errors.push(ev.clone());
        }
        if ev["type"] == "done" {
            break ev;
        }
    };
    held.join().unwrap();
    assert!(errors.is_empty(), "no error while the database was held: {errors:?}");
    assert!(started.elapsed() >= Duration::from_secs(7), "the turn could start only once the lock was given back");
    assert!(said_waiting, "the chat said it was waiting for the database: {seen:?}");
    assert_ne!(done["resultSubtype"], "error_during_execution", "{done}");
    let inputs = std::fs::read_to_string(cli_dir.join("inputs.jsonl")).unwrap_or_default();
    assert!(inputs.contains("hello while busy"), "the model got the message: {inputs}");
}
