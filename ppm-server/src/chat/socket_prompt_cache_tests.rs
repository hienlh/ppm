//! A turn's usage row and the greeting's `promptCache` against fake CLIs (TS `claude-agent-sdk.ts` writing
//! `insertTurnUsage`, `codex-provider.ts` `recordTurnUsage`, `ws/chat.ts` `promptCacheSnapshot`): every column TS
//! writes, the cache facts a Claude turn measures from its own top-level calls, and Codex turns kept as Claude's are.

use super::*;
use std::time::Duration;

/// Claude (stream-json): each message is one top-level call reading 2000 tokens from the cache and writing 100 into the
/// hour-long window, then a result whose `modelUsage` sums more than that one call (as the SDK's does). A message
/// holding COMPACT ends on a compaction nothing re-cached after.
const FAKE_CLAUDE: &str = r#"#!/usr/bin/python3
import json, sys
def send(o):
    sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()
n = 0
for line in sys.stdin:
    m = json.loads(line)
    if m.get("type") == "control_request":
        send({"type": "control_response", "response": {"subtype": "success", "request_id": m["request_id"], "response": {}}})
        continue
    if m.get("type") != "user":
        continue
    n += 1
    sid = m["session_id"]
    content = m["message"]["content"]
    text = content if isinstance(content, str) else " ".join(b.get("text", "") for b in content)
    send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "a-%d" % n,
          "message": {"id": "m-%d" % n, "role": "assistant", "model": "claude-test", "content": [{"type": "text", "text": "answer"}],
                      "usage": {"input_tokens": 5, "cache_read_input_tokens": 2000, "cache_creation_input_tokens": 100,
                                "cache_creation": {"ephemeral_1h_input_tokens": 100, "ephemeral_5m_input_tokens": 0}, "output_tokens": 7}}})
    if "COMPACT" in text:
        send({"type": "system", "subtype": "compact_boundary", "session_id": sid, "compact_metadata": {"trigger": "manual", "pre_tokens": 2105}})
    send({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "answer", "num_turns": 1,
          "total_cost_usd": 0.01,
          "modelUsage": {"claude-test": {"inputTokens": 50, "outputTokens": 70, "cacheReadInputTokens": 9000,
                                         "cacheCreationInputTokens": 300, "contextWindow": 200000, "costUSD": 0.01}}})
"#;

/// Codex app-server: every turn reports its token counts (`thread/tokenUsage/updated`) just before it completes.
const FAKE_CODEX: &str = r#"#!/usr/bin/python3
import json, sys, uuid
if "--version" in sys.argv:
    print("codex-cli 0.163.0-fake")
    sys.exit(0)
thread = None
def emit(o):
    print(json.dumps(o), flush=True)
def notice(method, params):
    emit({"method": method, "params": dict(threadId=thread, **params)})
for line in sys.stdin:
    req = json.loads(line)
    if "id" not in req or "method" not in req:
        continue
    rid, method, p = req["id"], req["method"], req.get("params") or {}
    if method == "initialize":
        emit({"id": rid, "result": {"userAgent": "fake", "platformFamily": "unix", "platformOs": "linux"}})
    elif method in ("thread/start", "thread/resume"):
        thread = p.get("threadId") or str(uuid.uuid4())
        emit({"id": rid, "result": {"thread": {"id": thread, "turns": [], "cwd": p.get("cwd"), "path": "/nonexistent/rollout.jsonl"}, "model": "gpt-fake", "reasoningEffort": "low"}})
    elif method == "turn/start":
        turn = str(uuid.uuid4())
        emit({"id": rid, "result": {"turn": {"id": turn, "status": "inProgress", "items": []}}})
        notice("turn/started", {"turn": {"id": turn, "status": "inProgress", "items": []}})
        notice("item/agentMessage/delta", {"delta": "answer", "itemId": "answer-" + turn, "turnId": turn})
        notice("thread/tokenUsage/updated", {"turnId": turn, "tokenUsage": {"last": {"inputTokens": 1000, "cachedInputTokens": 800, "outputTokens": 40}, "modelContextWindow": 400000}})
        notice("turn/completed", {"turn": {"id": turn, "status": "completed", "items": [], "error": None}})
    elif method == "account/read":
        emit({"id": rid, "result": {"account": {"type": "apiKey"}, "requiresOpenaiAuth": False}})
    elif method == "skills/list":
        emit({"id": rid, "result": {"data": []}})
    else:
        emit({"id": rid, "result": {}})
"#;

struct Fixture {
    _tmp: tempfile::TempDir,
    server: Server,
    chat: DeliveryChat,
    events: broadcast::Receiver<Value>,
    sid: String,
}

async fn fixture(provider: &str) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    let server = crate::test_server(tmp.path().join("ppm-home"));
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
    let sid = crate::chat::sessions::insert_session(&db, "demo", "t", provider == "codex").unwrap().0;
    if provider == "codex" {
        std::fs::create_dir_all(tmp.path().join("codex-home")).unwrap();
        crate::accounts::seed_codex_account(&server, "cx-1", &tmp.path().join("codex-home"));
    } else {
        crate::accounts::seed_claude_account(&server, "a1", "sk-ant-oat-a1");
    }
    let cli = tmp.path().join("cli").join("fake-cli.py");
    std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
    crate::test_fakes::write_fake(&cli, if provider == "codex" { FAKE_CODEX } else { FAKE_CLAUDE });
    set_test_cli(&proj, cli.as_os_str());
    let chat = open_for_delivery_provider(server.clone(), "demo".into(), sid.clone(), provider).await.unwrap();
    let events = chat.events();
    Fixture { _tmp: tmp, server, chat, events, sid }
}

impl Fixture {
    async fn turn(&mut self, text: &str) -> Value {
        self.chat
            .submit(json!({"type":"message","content":text,"permissionMode":"bypassPermissions","clientMessageId":format!("c-{text}"),"_fromUserSocket":true}))
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let ev = tokio::time::timeout_at(deadline, self.events.recv()).await.expect("a done in time").expect("events");
            if ev["type"] == "done" {
                return ev;
            }
        }
    }
    /// The last `turn_usage` row of `session`, as JSON: the columns TS writes.
    fn last_row(&self, session: &str) -> Value {
        let db = crate::storage::open_known(&self.server.home, Some(self.server.db_id)).unwrap();
        let text: String = db
            .query_row(
                "SELECT json_object('model',model,'input',input_tokens,'output',output_tokens,'read',cache_read_tokens,'write',cache_write_tokens,'window',context_window,'cold',cold_start,'account',account_id,'label',account_label,'context',context_tokens,'ttl',cache_ttl_ms,'compacted',compacted_at) \
                 FROM turn_usage WHERE session_id=?1 ORDER BY id DESC LIMIT 1",
                [session],
                |r| r.get(0),
            )
            .unwrap_or_else(|e| panic!("no turn_usage row for {session}: {e}"));
        serde_json::from_str(&text).unwrap()
    }
    /// The greeting a reconnecting tab gets for this chat.
    async fn prompt_cache(&self) -> Value {
        let mut state = self.chat.state();
        add_prompt_cache(&self.server, &self.chat.0, &mut state).await;
        state["promptCache"].clone()
    }
}

#[tokio::test]
async fn a_claude_turn_keeps_its_account_and_cache_facts_and_the_greeting_carries_them() {
    let mut f = fixture("claude").await;
    let done = f.turn("first").await;
    let usage = &done["usage"];
    assert_eq!(
        (usage["accountId"].clone(), usage["accountLabel"].clone(), usage["contextTokens"].clone(), usage["cacheTtlMs"].clone()),
        (json!("a1"), json!("a1"), json!(2105), json!(3_600_000)),
        "{done}"
    );
    assert!(usage.get("compactedAt").is_none(), "{done}");
    let row = f.last_row(&f.sid);
    assert_eq!(
        row,
        json!({"model":"claude-test","input":50,"output":70,"read":9000,"write":300,"window":200000,"cold":0,"account":"a1","label":"a1",
               "context":2105,"ttl":3_600_000,"compacted":null}),
        "the context is the last call's input side, never modelUsage's sum"
    );
    let cache = f.prompt_cache().await;
    assert_eq!((cache["ttlMs"].clone(), cache["billedPrefixTokens"].clone(), cache["contextTokens"].clone()), (json!(3_600_000), json!(9350), json!(2105)), "{cache}");
    assert!(cache["lastTurnEndedAt"].as_i64().is_some_and(|t| (jiff::Timestamp::now().as_millisecond() - t).abs() < 60_000), "{cache}");
    assert!(cache.get("compactedAt").is_none(), "{cache}");

    // A turn that ends on a compaction leaves the cache gone: the row and the greeting both say so, until a turn re-caches.
    let done = f.turn("please COMPACT").await;
    let compacted = done["usage"]["compactedAt"].as_i64().expect("compactedAt on the turn that ended on a compaction");
    assert_eq!(f.last_row(&f.sid)["compacted"], json!(compacted));
    assert_eq!(f.prompt_cache().await["compactedAt"], json!(compacted));
    f.turn("again").await;
    assert_eq!(f.last_row(&f.sid)["compacted"], Value::Null);
    assert!(f.prompt_cache().await.get("compactedAt").is_none());
}

#[tokio::test]
async fn a_codex_turn_is_kept_with_its_account_and_has_no_prompt_cache_to_show() {
    let mut f = fixture("codex").await;
    let done = f.turn("hello").await;
    let thread = done["sessionId"].as_str().expect("the thread id").to_owned();
    assert_eq!(done["usage"]["cacheReadTokens"], json!(800), "{done}");
    let mut row = f.last_row(&thread);
    assert!(row["model"].is_string(), "{row}");
    row["model"] = json!("-");
    assert_eq!(
        row,
        json!({"model":"-","input":200,"output":40,"read":800,"write":0,"window":400000,"cold":0,"account":"cx-1","label":"cx-1",
               "context":null,"ttl":null,"compacted":null})
    );
    assert_eq!(f.prompt_cache().await, Value::Null);
}
