//! ppm/167: `session_status` of a chat this process holds no handle for (every chat after a restart) shows its title,
//! its last answer and when it ended, from PPM's database and the session trace, never from its transcript.
use serde_json::{json, Value};

struct Fx {
    _tmp: tempfile::TempDir,
    server: crate::Server,
    caller: String,
}

fn fx() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    let server = crate::test_server(tmp.path().join("ppm-home"));
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
    let caller = crate::chat::sessions::insert_claude_session(&db, "demo", "Project manager").unwrap().0;
    Fx { _tmp: tmp, server, caller }
}

fn chat(f: &Fx, title: &str) -> String {
    let db = crate::storage::open_known(&f.server.home, Some(f.server.db_id)).unwrap();
    crate::chat::sessions::insert_claude_session(&db, "demo", title).unwrap().0
}

/// Trace rows as the recorder writes them: `(type, ts, payload)`, top level unless the payload names a parent.
fn trace(f: &Fx, id: &str, rows: &[(&str, i64, Value)]) {
    let db = crate::session_trace::open(&f.server.home).unwrap();
    for (seq, (kind, ts, payload)) in rows.iter().enumerate() {
        db.execute(
            "INSERT INTO session_events(trace_id,seq,turn_id,ts,source,origin,provider_id,ref_id,type,payload_json)
             VALUES(?1,?2,NULL,?3,'agent','ws','claude',NULL,?4,?5)",
            rusqlite::params![id, seq as i64 + 1, ts, kind, payload.to_string()],
        )
        .unwrap();
    }
}

async fn status_of(f: &Fx, id: &str) -> Value {
    let out = super::status(f.server.clone(), "demo".into(), f.caller.clone(), json!({"session_ids":[id]}), false).await.unwrap();
    let text = out["content"][0]["text"].as_str().unwrap();
    serde_json::from_str::<Value>(text).unwrap()["sessions"][0].clone()
}

const T0: i64 = 1_797_317_000_000; // 2026-12-15T06:43:20Z

#[tokio::test]
async fn a_chat_with_no_handle_shows_its_title_last_answer_and_end_from_the_db_and_trace() {
    let f = fx();
    let id = chat(&f, "NX-5175");
    trace(&f, &id, &[
        ("user_message", T0, json!({"type":"user_message","text":"open the PR"})),
        ("text", T0 + 10, json!({"type":"text","content":"Đã mở PR #11678\n\n(commit `8d3b7d36a`)."})),
        ("text", T0 + 20, json!({"type":"text","content":"from a subagent","parentToolUseId":"t-1"})),
        ("text", T0 + 30, json!({"type":"text","content":" CI xanh."})),
        ("done", T0 + 40, json!({"type":"done","sessionId": id})),
        // A later turn that wrote nothing keeps the answer above, as a live handle's preview does, and moves the time.
        ("user_message", T0 + 50, json!({"type":"user_message","text":"ok"})),
        ("done", T0 + 60, json!({"type":"done","sessionId": id})),
        // The warm CLI closing while idle is no turn's end.
        ("turn_aborted", T0 + 70, json!({"type":"turn_aborted","reason":"cache_expired"})),
    ]);
    // A transcript far over every read bound, its title on its last line: nothing here may read it.
    // (In the fixture's own folder: a test never writes under the real `~/.claude`.)
    let dir = f._tmp.path().join("claude").join("projects").join("-demo");
    std::fs::create_dir_all(&dir).unwrap();
    let transcript = dir.join(format!("{id}.jsonl"));
    let big = std::fs::File::create(&transcript).unwrap();
    big.set_len(200 * 1024 * 1024).unwrap(); // sparse: no disk spent
    drop(big);
    let started = std::time::Instant::now();
    let st = status_of(&f, &id).await;
    let took = started.elapsed();
    std::fs::remove_file(&transcript).ok();
    assert_eq!(st["title"], "NX-5175", "{st}");
    assert_eq!(st["phase"], "idle");
    assert_eq!(st["lastAssistantText"], "Đã mở PR #11678 (commit `8d3b7d36a`). CI xanh.", "{st}");
    assert_eq!(st["updatedAt"], "2026-12-15T06:43:20.060Z", "the chat list's format");
    assert!(took < std::time::Duration::from_secs(2), "status took {took:?}");
}

#[tokio::test]
async fn status_and_the_chat_list_date_a_chat_by_the_same_end_in_the_same_format() {
    let f = fx();
    let id = chat(&f, "cut");
    trace(&f, &id, &[
        ("user_message", T0, json!({"type":"user_message","text":"a"})),
        ("text", T0 + 5, json!({"type":"text","content":"answer"})),
        ("done", T0 + 10, json!({"type":"done"})),
        // A turn cut without the user's Stop never ended, even right after its message.
        ("user_message", T0 + 20, json!({"type":"user_message","text":"b"})),
        ("turn_aborted", T0 + 30, json!({"type":"turn_aborted","reason":"idle_timeout"})),
    ]);
    let st = status_of(&f, &id).await;
    let db = crate::session_trace::open(&f.server.home).unwrap();
    let listed = crate::session_trace::turn_ends_of(&db, &[&id]).unwrap()[&id];
    assert_eq!(listed, T0 + 10);
    assert_eq!(st["updatedAt"], json!(crate::session_trace::iso_ms(listed)), "{st}");
    assert_eq!(st["updatedAt"], "2026-12-15T06:43:20.010Z");
}

#[tokio::test]
async fn a_rename_wins_over_the_stored_title_and_a_chat_with_neither_keeps_its_fallback() {
    let f = fx();
    let renamed = chat(&f, "Old name");
    let db = crate::storage::open_known(&f.server.home, Some(f.server.db_id)).unwrap();
    db.execute("INSERT INTO session_titles(session_id,title) VALUES(?1,'New name')", [&renamed]).unwrap();
    assert_eq!(status_of(&f, &renamed).await["title"], "New name");

    let blank = chat(&f, "New Chat");
    let st = status_of(&f, &blank).await;
    assert_eq!(st["title"], format!("Session {}", &blank[..8]));
    // Never ran: nothing to show, as before.
    assert_eq!(st["lastAssistantText"], Value::Null);
    assert_eq!(st["updatedAt"], Value::Null);
}

#[test]
fn the_trace_answer_is_the_newest_turn_that_wrote_text_and_is_bounded() {
    let f = fx();
    let id = chat(&f, "t");
    let mut rows = vec![
        ("user_message", T0, json!({"type":"user_message","text":"a"})),
        ("text", T0 + 1, json!({"type":"text","content":"first turn"})),
        ("done", T0 + 2, json!({"type":"done"})),
        ("user_message", T0 + 3, json!({"type":"user_message","text":"b"})),
    ];
    // A long answer stored as many rows, the last one cut down by the recorder (`head`).
    for n in 0..200 {
        rows.push(("text", T0 + 4 + n, json!({"type":"text","content": format!("chunk{n} ")})));
    }
    rows.push(("text", T0 + 300, json!({"type":"text","truncated":true,"originalChars":9,"head":"tail"})));
    rows.push(("turn_aborted", T0 + 301, json!({"type":"turn_aborted","reason":"ws_cancel"})));
    trace(&f, &id, &rows);
    let db = crate::session_trace::open(&f.server.home).unwrap();
    let last = crate::session_trace::last_answer_for_traces(&db, &[&id, &id, "not-a-trace"]).unwrap();
    assert_eq!(last.ended_at, Some(T0 + 301), "a Stop ends the open turn");
    assert_eq!(last.chunks.first().map(String::as_str), Some("chunk0 "), "the second turn, not the first");
    assert!(last.chunks.len() <= 64);
    let line = crate::chat::socket::preview_line_of(last.chunks.iter().map(String::as_str)).unwrap();
    assert!(line.starts_with("chunk0 chunk1 ") && line.ends_with('…') && line.encode_utf16().count() <= 300, "{line}");
    assert_eq!(crate::session_trace::last_answer_for_traces(&db, &["none"]).unwrap(), Default::default());
}
