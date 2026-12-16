//! A prompt refused by one account after another reaches the model once (ppm/339). On 15/12 three accounts answered
//! "org's monthly spend limit" before a fourth worked, and each refused attempt left its copy of the prompt in the
//! transcript the next attempt resumed, so the model read the prompt four times in one turn and was billed for it.

use super::*;
use std::time::Duration;

/// A Claude CLI that keeps its transcript as the real one does (the prompt is written before the API answers), refuses
/// the first three prompts it is sent, whichever process or account gets them, with the synthetic record the CLI writes
/// for a spend limit, and answers the fourth after counting how many copies of the prompt the transcript holds.
const FAKE_CLAUDE: &str = r#"#!/usr/bin/python3
import json, os, sys, uuid
here = os.path.dirname(os.path.abspath(__file__))
transcript = open(os.path.join(here, "transcript-path.txt")).read().strip()
counter = os.path.join(here, "prompts.txt")
def send(o):
    sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()
def record(o):
    os.makedirs(os.path.dirname(transcript), exist_ok=True)
    with open(transcript, "a") as f:
        f.write(json.dumps(o) + "\n")
for line in sys.stdin:
    m = json.loads(line)
    if m.get("type") == "control_request":
        send({"type": "control_response", "response": {"subtype": "success", "request_id": m["request_id"], "response": {}}})
        continue
    if m.get("type") != "user":
        continue
    n = int(open(counter).read()) + 1 if os.path.exists(counter) else 1
    open(counter, "w").write(str(n))
    sid = m["session_id"]
    content = m["message"]["content"]
    text = content if isinstance(content, str) else " ".join(b.get("text", "") for b in content if isinstance(b, dict))
    record({"type": "user", "uuid": str(uuid.uuid4()), "sessionId": sid, "message": {"role": "user", "content": text}})
    if n <= 3:
        refusal = {"type": "assistant", "uuid": str(uuid.uuid4()), "session_id": sid, "parent_tool_use_id": None,
                   "isApiErrorMessage": True, "error": "rate_limit",
                   "message": {"id": "err-%d" % n, "role": "assistant", "model": "<synthetic>", "content": [{"type": "text",
                       "text": "You've hit your org's monthly spend limit · ask your admin to raise it · your weekly limit resets Dec 17, 4pm"}]}}
        record(refusal)
        send(refusal)
        continue
    copies = 0
    for row in open(transcript):
        row = row.strip()
        if not row:
            continue
        r = json.loads(row)
        if r.get("type") == "user" and r["message"]["content"] == text:
            copies += 1
    open(os.path.join(here, "copies.txt"), "w").write(str(copies))
    answer = {"type": "assistant", "uuid": str(uuid.uuid4()), "session_id": sid, "parent_tool_use_id": None,
              "message": {"id": "m-%d" % n, "role": "assistant", "model": "claude-test", "content": [{"type": "text", "text": "answer"}],
                          "usage": {"input_tokens": 5, "output_tokens": 7}}}
    record(answer)
    send(answer)
    send({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "answer", "num_turns": 1, "total_cost_usd": 0.0})
"#;

#[tokio::test]
async fn three_accounts_refusing_with_a_spend_limit_leave_one_copy_of_the_prompt_and_are_held() {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    let server = crate::test_server(tmp.path().join("ppm-home"));
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
    let sid = crate::chat::sessions::insert_session(&db, "demo", "t", false).unwrap().0;
    for id in ["a1", "a2", "a3", "a4"] {
        crate::accounts::seed_claude_account(&server, id, &format!("sk-ant-oat-{id}"));
    }
    crate::chat::history::set_test_claude_base(&proj, &tmp.path().join("claude-home"));
    let transcript = crate::chat::history::transcript_path(&proj.to_string_lossy(), &sid).unwrap();
    let cli_dir = tmp.path().join("cli");
    std::fs::create_dir_all(&cli_dir).unwrap();
    std::fs::write(cli_dir.join("transcript-path.txt"), transcript.to_string_lossy().as_bytes()).unwrap();
    let cli = cli_dir.join("fake-cli.py");
    crate::test_fakes::write_fake(&cli, FAKE_CLAUDE);
    set_test_cli(&proj, cli.as_os_str());
    let chat = open_for_delivery_provider(server.clone(), "demo".into(), sid.clone(), "claude").await.unwrap();
    let mut events = chat.events();

    chat.submit(json!({"type":"message","content":"the brief","permissionMode":"bypassPermissions","clientMessageId":"c-1","_fromUserSocket":true}))
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let mut switches = 0;
    let done = loop {
        let ev = tokio::time::timeout_at(deadline, events.recv()).await.expect("a done in time").expect("events");
        if ev["type"] == "account_retry" {
            switches += 1;
        }
        assert_ne!(ev["type"], "error", "the turn must not fail: {ev}");
        if ev["type"] == "done" {
            break ev;
        }
    };
    assert_eq!(std::fs::read_to_string(cli_dir.join("prompts.txt")).unwrap(), "4", "three refusals, then the answer: {done}");
    assert_eq!(switches, 3, "each refusal moves the turn to another account");
    assert_eq!(
        std::fs::read_to_string(cli_dir.join("copies.txt")).unwrap(),
        "1",
        "the request that was answered must carry the prompt once, not once per refusing account"
    );

    // Each refusing account is held with the reason the card shows; the one that answered is not.
    let now = chrono::Utc::now().timestamp();
    let mut held = Vec::new();
    for id in ["a1", "a2", "a3", "a4"] {
        let until = crate::basic::settings_store::get(&db, &format!("claude_limit_until/{id}")).unwrap().and_then(|v| v.as_i64());
        if until.is_some_and(|t| t > now) {
            let reason = crate::basic::settings_store::get(&db, &format!("claude_limit_reason/{id}")).unwrap();
            assert_eq!(reason, Some(json!("The organisation's spend limit is reached (an admin can raise it)")), "{id}");
            held.push(id);
        }
    }
    assert_eq!(held.len(), 3, "the three refusing accounts are on hold, not the one that answered: {held:?}");
}

#[test]
fn a_refused_attempt_is_rewound_to_its_mark_and_never_past_an_answer() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("t.jsonl");
    let before = "{\"type\":\"user\",\"message\":{\"content\":\"earlier\"}}\n{\"type\":\"assistant\",\"message\":{\"content\":[]}}\n";
    std::fs::write(&path, before).unwrap();
    let mark = transcript_mark(&path).unwrap();
    assert_eq!(mark, Some(before.len() as u64));
    let refused = "{\"type\":\"user\",\"message\":{\"content\":\"the brief\"}}\n{\"type\":\"assistant\",\"isApiErrorMessage\":true,\"error\":\"rate_limit\"}\n";
    std::fs::write(&path, format!("{before}{refused}")).unwrap();
    assert_eq!(rewind_refused_attempt(&path, mark).unwrap(), refused.len() as u64);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

    // A real answer after the mark means the attempt progressed: the file is left alone.
    let answered = "{\"type\":\"user\",\"message\":{\"content\":\"x\"}}\n{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"hi\"}]}}\n";
    std::fs::write(&path, format!("{before}{answered}")).unwrap();
    assert!(rewind_refused_attempt(&path, mark).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("{before}{answered}"));

    // A file shorter than its mark was rewritten by something else: left alone too.
    std::fs::write(&path, "{}\n").unwrap();
    assert!(rewind_refused_attempt(&path, mark).is_err());

    // A tail line that is not a whole JSON record (a write cut short, or not the CLI's) fails closed.
    for tail in [
        format!("{refused}not json at all\n"),
        format!("{refused}{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"te"),
        format!("{refused}42\n"),
    ] {
        std::fs::write(&path, format!("{before}{tail}")).unwrap();
        assert!(rewind_refused_attempt(&path, mark).is_err(), "{tail:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("{before}{tail}"), "the file is kept: {tail:?}");
    }

    // A mark inside a record (not just after a newline) is not one this attempt left: kept.
    std::fs::write(&path, format!("{before}{refused}")).unwrap();
    assert!(rewind_refused_attempt(&path, Some(before.len() as u64 - 3)).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("{before}{refused}"));

    // A first turn's transcript did not exist before the attempt: the refused attempt's file goes.
    let fresh = tmp.path().join("fresh.jsonl");
    assert_eq!(transcript_mark(&fresh), Some(None));
    std::fs::write(&fresh, refused).unwrap();
    rewind_refused_attempt(&fresh, None).unwrap();
    assert!(!fresh.exists());
    assert_eq!(rewind_refused_attempt(&fresh, None).unwrap(), 0, "nothing to rewind is not an error");
}

/// A CLI whose exit was not confirmed (a close that timed out, failed, or answered `exited: false`) may still append an
/// answer: its transcript is never rewound, even when everything after the mark looks like a refusal.
#[tokio::test]
async fn a_refused_attempt_is_not_rewound_unless_its_cli_was_seen_to_exit() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("t.jsonl");
    let before = "{\"type\":\"user\",\"message\":{\"content\":\"earlier\"}}\n";
    let refused = "{\"type\":\"user\",\"message\":{\"content\":\"the brief\"}}\n{\"type\":\"assistant\",\"isApiErrorMessage\":true,\"error\":\"rate_limit\"}\n";
    std::fs::write(&path, format!("{before}{refused}")).unwrap();
    let mark = Some(before.len() as u64);
    assert!(rewind_after_exit(false, path.clone(), mark).await.is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("{before}{refused}"), "not seen to exit: kept");
    assert_eq!(rewind_after_exit(true, path.clone(), mark).await.unwrap(), refused.len() as u64);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

    // A first turn's file is not removed either while its CLI may be alive.
    let fresh = tmp.path().join("fresh.jsonl");
    std::fs::write(&fresh, refused).unwrap();
    assert!(rewind_after_exit(false, fresh.clone(), None).await.is_err());
    assert!(fresh.exists());
}
