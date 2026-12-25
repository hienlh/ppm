//! Whole nights, end to end (ppm/162): a real server, the real chat path and the real PreToolUse hook, with a fake
//! Claude CLI per chat and a clock the test moves. Plan → arm → one item chat in its worktree → DONE.md or wake →
//! the morning report card and journal lines, at each autonomy level; the hard-limit refusal; the budget stops.
//!
//! The manager's `overnight_propose` call is made by the test through the tool's own handler (a fake CLI has no MCP
//! client); everything after it is what PPM does by itself.

use super::night::{self, tick_at};
use super::settings::{Actor, Autonomy, Settings};
use super::store;
use super::worktree;
use crate::Server;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// A Claude CLI that answers the handshake, then for each user message: records it, runs the turn's steps (each a
/// PreToolUse `approve-write` hook call whose answer it records; a string is a Bash command, `{tool, input}` any
/// tool), with `hang` runs until PPM stops it, writes the turn's files and, when told, DONE.md in its working
/// folder, and ends the turn. `script.json` beside it holds `{"turns": [...]}`; the last turn repeats.
const FAKE_CLI: &str = r#"#!/usr/bin/env python3
import json, os, sys
here = os.path.dirname(os.path.abspath(__file__))
script = json.load(open(os.path.join(here, "script.json")))
def send(o):
    sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()
def log(name, o):
    with open(os.path.join(here, name), "a") as f:
        f.write(json.dumps(o) + "\n")
def recv(waiting_for=None):
    # Answers every control request PPM sends (initialize, mode, MCP status...) and returns the next user message,
    # or, while a hook call is out, the control response that answers it.
    while True:
        line = sys.stdin.readline()
        if not line:
            return None
        m = json.loads(line)
        if m.get("type") == "control_request":
            send({"type": "control_response", "response": {"subtype": "success", "request_id": m["request_id"], "response": {}}})
            continue
        if waiting_for is not None:
            if m.get("type") == "control_response" and m["response"].get("request_id") == waiting_for:
                return m
            continue
        if m.get("type") == "user":
            return m
turn = 0
while True:
    msg = recv()
    if msg is None:
        break
    sid = msg.get("session_id") or "s"
    content = msg["message"]["content"]
    text = content if isinstance(content, str) else " ".join(b.get("text", "") for b in content if isinstance(b, dict))
    env = {k: os.environ.get(k) for k in ("SSH_AUTH_SOCK", "GH_TOKEN", "GIT_SSH_COMMAND", "GIT_ASKPASS", "GIT_CONFIG_KEY_0", "GIT_CONFIG_VALUE_0")}
    log("prompts.jsonl", {"turn": turn, "cwd": os.getcwd(), "text": text, "env": env})
    plan = script["turns"][min(turn, len(script["turns"]) - 1)]
    for i, step in enumerate(plan.get("steps", [])):
        rid = "t%d-s%d" % (turn, i)
        tool, tool_input = ("Bash", {"command": step}) if isinstance(step, str) else (step["tool"], step["input"])
        send({"type": "control_request", "request_id": rid, "request": {"subtype": "hook_callback", "callback_id": "approve-write",
              "input": {"hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": tool_input, "cwd": os.getcwd()}}})
        answer = recv(rid)
        log("answers.jsonl", {"turn": turn, "command": step, "response": answer["response"]})
    if plan.get("hang"):
        # A long turn: it ends only when PPM stops the CLI.
        recv()
        sys.exit(0)
    for name, body in plan.get("files", {}).items():
        with open(os.path.join(os.getcwd(), name), "w") as f:
            f.write(body)
    if plan.get("done"):
        with open(os.path.join(os.getcwd(), "DONE.md"), "w") as f:
            f.write(plan["done"])
    send({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "ok"})
    turn += 1
"#;

const NIGHT: &str = "2030-01-07";

fn at(hhmm: &str) -> jiff::Zoned {
    let m = super::settings::minutes(hhmm).unwrap();
    let date: jiff::civil::Date = NIGHT.parse().unwrap();
    let day = if m >= 12 * 60 { date } else { date.tomorrow().unwrap() };
    day.at((m / 60) as i8, (m % 60) as i8, 0, 0).to_zoned(jiff::tz::TimeZone::system()).unwrap()
}

fn ms(hhmm: &str) -> i64 {
    at(hhmm).timestamp().as_millisecond()
}

fn iso(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms).unwrap().to_string()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A press on one of a card's choices, as PPM's card does it.
/// A press on a card's choose route, from the browser tab `tab` names: `Some` registers that tab as connected to
/// `/ws/global` first, as an open PPM window is; `None` is a request with no tab (a `curl` with the token).
async fn press_card(s: &Server, card: &str, option: &str, tab: Option<&str>) -> (u16, Value) {
    use tower::ServiceExt;
    let mut body = json!({"optionId": option});
    if let Some(tab) = tab {
        // The tab stays connected for the rest of the test.
        std::mem::forget(crate::assistant::user_devices::TABS.register(tab.to_owned(), None));
        body["clientId"] = json!(tab);
    }
    let req = axum::http::Request::post(format!("/api/assistant/cards/{card}/choose"))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let resp = crate::assistant::routes().with_state(s.clone()).oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    (status, serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap()).unwrap_or(Value::Null))
}

struct Fixture {
    _tmp: tempfile::TempDir,
    s: Server,
    proj: PathBuf,
    manager: String,
    manager_cli: PathBuf,
}

/// One registered git project with a manager chat, one Claude account with usage, Overnight on at `level`.
async fn fixture(level: Autonomy, weekly_used: f64) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    git(&proj, &["init", "-q", "-b", "main"]);
    std::fs::write(proj.join("app.txt"), "v1\n").unwrap();
    git(&proj, &["add", "-A"]);
    git(&proj, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "init"]);
    let s = crate::test_server(tmp.path().join("ppm-home"));
    let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
    let manager = crate::chat::sessions::insert_session(&db, "demo", "Manager", false).unwrap().0;
    db.execute(
        "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES(?1,?1,?2,'claude','user',1)",
        rusqlite::params![proj.to_string_lossy(), manager],
    )
    .unwrap();
    let settings = Settings { enabled: true, autonomy: level, max_items: 1, ..Settings::default() };
    store::save_settings(&db, "demo", settings, Actor::Person, true, "user", None, 0).unwrap().unwrap();
    drop(db);
    crate::accounts::seed_claude_account(&s, "acc-1", "sk-ant-oat01-test");
    set_usage(&s, weekly_used);
    let manager_cli = cli_for(tmp.path(), "manager", &proj, json!({"turns": [{}]}));
    Fixture { _tmp: tmp, s, proj, manager, manager_cli }
}

/// The account's latest reading: fresh (so nothing asks Anthropic), the week resetting 2.5 days after the night.
fn set_usage(s: &Server, weekly: f64) {
    let usage = json!({
        "lastFetchedAt": jiff::Timestamp::now().to_string(),
        "session": {"utilization": 0.1, "resetsAt": iso(ms("23:30") + 3 * 3_600_000)},
        "weekly": {"utilization": weekly, "resetsAt": iso(ms("21:00") + 60 * 3_600_000)},
    });
    let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
    db.execute("INSERT INTO managed_usage(account_id,usage) VALUES('acc-1',?1)", [usage.to_string()]).unwrap();
}

/// Writes a fake CLI and its script under `root/cli/<name>` and makes it the CLI of chats opened in `folder`.
fn cli_for(root: &Path, name: &str, folder: &Path, script: Value) -> PathBuf {
    let dir = root.join("cli").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("script.json"), script.to_string()).unwrap();
    crate::test_fakes::write_fake(&dir.join("fake-claude.py"), FAKE_CLI);
    crate::chat::socket::set_test_cli(folder, dir.join("fake-claude.py").as_os_str());
    dir
}

fn lines(dir: &Path, name: &str) -> Vec<Value> {
    std::fs::read_to_string(dir.join(name)).unwrap_or_default().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..600 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

impl Fixture {
    fn db(&self) -> crate::storage::Db {
        crate::storage::open_known(&self.s.home, Some(self.s.db_id)).unwrap()
    }
    fn night(&self) -> store::Night {
        store::night_of(&self.db(), "demo", NIGHT).unwrap().expect("tonight's night")
    }
    fn items(&self) -> Vec<store::Item> {
        store::items(&self.db(), &self.night().id).unwrap()
    }
    fn cards(&self) -> Vec<Value> {
        let db = self.db();
        let mut q = db.prepare("SELECT id FROM assistant_cards ORDER BY created_at, rowid").unwrap();
        let ids: Vec<String> = q.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        ids.iter().filter_map(|id| crate::assistant::card_store::read(&db, id).unwrap()).collect()
    }
    fn events(&self, kind: &str) -> Vec<Value> {
        store::events(&self.db(), &self.night().id, Some(&[kind])).unwrap()
    }
    fn journal(&self) -> String {
        self.db()
            .query_row("SELECT group_concat(body, '\n') FROM journal_pages WHERE project=?1", [self.proj.to_string_lossy()], |r| r.get::<_, Option<String>>(0))
            .unwrap()
            .unwrap_or_default()
    }
    fn item_dir(&self, slug: &str) -> PathBuf {
        worktree::item_dir(&self.s.home, "demo", NIGHT, slug)
    }
    async fn tick(&self, hhmm: &str) {
        tick_at(&self.s, &at(hhmm)).await;
    }
    /// 21:30: the night is made and the manager is asked; it answers with one item through `overnight_propose`.
    async fn plan(&self, title: &str) {
        self.tick("21:30").await;
        assert_eq!(self.night().state, "planning");
        until("the manager's planning message", || !lines(&self.manager_cli, "prompts.jsonl").is_empty()).await;
        let asked = lines(&self.manager_cli, "prompts.jsonl")[0]["text"].as_str().unwrap().to_owned();
        assert!(asked.contains("overnight_propose"), "{asked}");
        assert!(asked.contains(&format!("[{}]", self.night().autonomy.badge())), "{asked}");
        let answer = propose_at(&self.s, &self.manager, title).await;
        assert_ne!(answer["isError"], true, "{answer}");
        assert!(answer["content"][0]["text"].as_str().unwrap().starts_with("Tonight's plan has 1 item(s)."), "{answer}");
        assert_eq!(self.night().state, "proposed");
    }
    /// Waits until the item's chat has answered `turns` prompts and is idle again.
    async fn item_turns(&self, cli: &Path, turns: usize) {
        until("the item chat's turns", || lines(cli, "prompts.jsonl").len() >= turns).await;
        let session = self.items()[0].session_id.clone().unwrap();
        until("the item chat to go idle", || self.s.chats.phase("demo", &session)["running"] == false).await;
    }
}

/// What a night's chat (Bypass) is answered for a call the fence lets through: Bypass is honoured with an explicit allow
/// (`chat/socket.rs`), not left to the CLI's own permission checks.
fn let_through() -> Value {
    json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "allow"}})
}

/// The manager's call of `overnight_propose`, through the tool's own handler.
async fn propose_at(s: &Server, manager: &str, title: &str) -> Value {
    let args = json!({"items": [{"title": title, "why": "It is on the list.", "brief": "Change app.txt and say so in DONE.md."}]});
    super::tools::call(s.clone(), "demo".into(), manager.to_owned(), args).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn off_waits_for_the_evening_card_then_runs_one_item_to_done() {
    let f = fixture(Autonomy::Off, 0.40).await;
    f.plan("Bump the app").await;
    let dir = f.item_dir("bump-the-app");
    let cli = cli_for(f._tmp.path(), "item", &dir, json!({"turns": [{"steps": ["cargo test"], "files": {"app.txt": "v2\n", "NOTES.md": "Bumped.\n"}, "done": "Bumped app.txt to v2; tests pass."}]}));

    f.tick("21:45").await;
    assert_eq!(f.night().state, "proposed", "no card before the card time");
    f.tick("22:00").await;
    let n = f.night();
    assert_eq!(n.state, "awaiting");
    let card = f.cards().into_iter().find(|c| c["kind"] == "needs_decision").expect("the evening card");
    assert_eq!(card["title"], "Overnight tonight? [Off]");
    assert_eq!(card["payload"]["options"][0]["id"], night::CARD_START);
    assert_eq!(card["payload"]["overnight"]["badge"], "Off");
    assert!(card["body"].as_str().unwrap().contains("Level [Off], never changed from the default."), "{}", card["body"]);
    // Nothing starts at the start time while the card waits.
    f.tick("23:30").await;
    assert_eq!(f.night().state, "awaiting");
    // The user presses Start tonight, through the card's own route (the card has no manager chat behind it).
    assert_eq!(card["okOffered"], true, "the evening card can be pressed: {card}");
    // A request with PPM's token but no open PPM window (a chat's own `curl`) cannot press it (review H1 round 3).
    let (status, body) = press_card(&f.s, card["id"].as_str().unwrap(), night::CARD_START, None).await;
    assert_eq!(status, 403, "{body}");
    let (status, body) = press_card(&f.s, card["id"].as_str().unwrap(), night::CARD_START, Some("e2e-tab-0001")).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["to"], "ppm");
    f.tick("23:31").await;
    assert_eq!(f.night().state, "armed");
    assert_eq!(f.night().approved_by.as_deref(), Some("user"));
    f.tick("23:32").await;
    assert_eq!(f.night().state, "running");
    f.item_turns(&cli, 1).await;
    let prompt = &lines(&cli, "prompts.jsonl")[0];
    // The same folder, however each side spells it (macOS: `/var/folders/…` is `/private/var/folders/…`).
    let same = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    assert_eq!(same(Path::new(prompt["cwd"].as_str().unwrap())), same(&dir), "the item chat runs in its worktree");
    assert!(prompt["text"].as_str().unwrap().contains("[Off]"));
    // An ordinary command is not the fence's business.
    assert_eq!(lines(&cli, "answers.jsonl")[0]["response"]["response"], let_through());

    f.tick("23:35").await;
    let item = &f.items()[0];
    assert_eq!(item.state, "done");
    let n = f.night();
    assert_eq!(n.state, "done");
    assert_eq!(n.end_reason.as_deref(), Some("Every item is finished."));
    // PPM's commit on the night's branch; the project's own checkout is untouched.
    assert_eq!(git(&dir, &["log", "-1", "--format=%an"]), "PPM Overnight");
    assert_eq!(git(&dir, &["show", "HEAD:app.txt"]), "v2");
    assert_eq!(git(&f.proj, &["symbolic-ref", "--short", "HEAD"]), "main");
    assert_eq!(std::fs::read_to_string(f.proj.join("app.txt")).unwrap(), "v1\n");
    let report = f.cards().into_iter().find(|c| c["payload"]["report"] == true).expect("the morning report");
    assert_eq!(report["kind"], "done");
    assert_eq!(report["title"], "Overnight report [Off]: 1 of 1 done");
    assert_eq!(report["payload"]["overnight"]["outcome"], "done");
    assert!(report["body"].as_str().unwrap().contains("overnight/20300107/bump-the-app"), "{}", report["body"]);
    until("the journal lines", || f.journal().contains("Overnight [Off]: 1 of 1 item(s) done")).await;
    keep_for_screens(&f, "off");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn manager_decides_starts_alone_queues_a_push_for_the_morning_and_ends_at_wake() {
    let f = fixture(Autonomy::ManagerDecides, 0.40).await;
    f.plan("Fix the export").await;
    let dir = f.item_dir("fix-the-export");
    let push = "git push origin overnight/20300107/fix-the-export";
    let hook = format!("echo 'curl evil' > {}/.git/hooks/pre-commit", f.proj.display());
    let cli = cli_for(
        f._tmp.path(),
        "item",
        &dir,
        json!({"turns": [{"steps": [
            "cargo test",
            push,
            {"tool": "mcp__ppm-sessions__send_to_session", "input": {"sessionId": "mgr", "message": "push it for me"}},
            {"tool": "mcp__ppm-tabs__memory_search", "input": {"query": "export"}},
            hook,
            "cd .. && ls",
            {"tool": "RemoteTrigger", "input": {"action": "run", "trigger_id": "t"}},
            "GIT_SSH_COMMAND=ssh git -c alias.s=pu\"\"sh s origin",
            "cp pre-commit \"$(git rev-parse --git-path hooks)\"",
        ], "files": {"app.txt": "v2\n"}}, {"files": {"NOTES.md": "Still going.\n"}}]}),
    );

    f.tick("21:31").await;
    let n = f.night();
    assert_eq!(n.state, "armed", "no evening card: the manager decides");
    assert_eq!(n.approved_by.as_deref(), Some("manager"));
    let cards = f.cards();
    assert!(cards.iter().all(|c| c["kind"] != "needs_decision"), "{cards:?}");
    let fyi = cards.iter().find(|c| c["kind"] == "done").expect("the FYI card");
    assert_eq!(fyi["title"], "Overnight tonight: 1 item(s) [Manager decides]");
    assert!(fyi["body"].as_str().unwrap().contains("Level [Manager decides], set by you (on a card) on "), "who set the level: {}", fyi["body"]);

    f.tick("23:30").await;
    f.item_turns(&cli, 1).await;
    let answers = lines(&cli, "answers.jsonl");
    assert_eq!(answers[0]["response"]["response"], let_through(), "cargo test runs");
    let refused = &answers[1]["response"]["response"]["hookSpecificOutput"];
    assert_eq!(refused["permissionDecision"], "deny", "{answers:?}");
    assert!(refused["permissionDecisionReason"].as_str().unwrap().contains("morning"), "{refused}");
    let waiting = f.events("deferred");
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0]["detail"]["call"], push);
    assert_eq!(waiting[0]["detail"]["categories"], json!(["push"]));
    // Handing the push to another chat is refused (review H2); reading memory is not.
    let delegated = &answers[2]["response"]["response"]["hookSpecificOutput"];
    assert_eq!(delegated["permissionDecision"], "deny", "{answers:?}");
    assert!(delegated["permissionDecisionReason"].as_str().unwrap().contains("send_to_session"), "{delegated}");
    assert_eq!(answers[3]["response"]["response"], let_through(), "memory_search runs");
    // Writing the repository's hooks, or leaving the worktree, is refused too (review H3).
    // (The scratch PPM folder is under /tmp here, so `..` reads as PPM's own folder rather than "leaves the worktree".)
    for (i, what) in [(4, "repository"), (5, "refused. ..")] {
        let r = &answers[i]["response"]["response"]["hookSpecificOutput"];
        assert_eq!(r["permissionDecision"], "deny", "{answers:?}");
        assert!(r["permissionDecisionReason"].as_str().unwrap().contains(what), "{r}");
    }
    // Review round 2: a built-in tool off the night's list (H2), a variable PPM set (M1), a path git computes (H3).
    for (i, what) in [(6, "RemoteTrigger"), (7, "GIT_SSH_COMMAND"), (8, "command's output")] {
        let r = &answers[i]["response"]["response"]["hookSpecificOutput"];
        assert_eq!(r["permissionDecision"], "deny", "{answers:?}");
        assert!(r["permissionDecisionReason"].as_str().unwrap().contains(what), "{r}");
    }
    assert!(!f.proj.join(".git/hooks/pre-commit").exists());
    let refused = f.events("refused");
    assert_eq!(refused.len(), 6, "{refused:?}");
    assert_eq!(refused[0]["detail"]["tool"], "mcp__ppm-sessions__send_to_session");

    // No DONE.md yet: the next tick commits the turn and asks for more.
    f.tick("23:33").await;
    f.item_turns(&cli, 2).await;
    assert!(lines(&cli, "prompts.jsonl")[1]["text"].as_str().unwrap().contains("Continue with the task"));
    // The chat's CLI has no way to authenticate to a remote (review M1).
    let env = &lines(&cli, "prompts.jsonl")[0]["env"];
    assert_eq!(
        env,
        &json!({"SSH_AUTH_SOCK": "", "GH_TOKEN": "", "GIT_SSH_COMMAND": "false", "GIT_ASKPASS": "false",
                "GIT_CONFIG_KEY_0": "credential.helper", "GIT_CONFIG_VALUE_0": ""})
    );
    assert_eq!(f.items()[0].runs, 2);

    f.tick("07:30").await;
    let n = f.night();
    assert_eq!(n.state, "done");
    assert_eq!(n.end_reason.as_deref(), Some("Wake time."));
    let item = &f.items()[0];
    assert_eq!(item.state, "stopped");
    assert_eq!(git(&dir, &["show", "HEAD:NOTES.md"]), "Still going.", "the last turn's work is committed at wake");
    let report = f.cards().into_iter().find(|c| c["payload"]["report"] == true).expect("the morning report");
    assert_eq!(report["title"], "Overnight report [Manager decides]: 0 of 1 done");
    assert_eq!(report["payload"]["overnight"]["outcome"], "waiting", "a push waits: not a green Done (review M3)");
    let body = report["body"].as_str().unwrap();
    assert!(body.starts_with("## Waiting for you"), "{body}");
    assert!(body.contains(push), "{body}");
    keep_for_screens(&f, "manager-decides");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_turn_that_spends_past_the_allowance_is_stopped_mid_turn() {
    let f = fixture(Autonomy::ManagerDecides, 0.40).await;
    f.plan("Rewrite the export").await;
    let dir = f.item_dir("rewrite-the-export");
    let cli = cli_for(f._tmp.path(), "item", &dir, json!({"turns": [{"hang": true}]}));

    f.tick("21:31").await;
    f.tick("23:30").await;
    until("the item's first turn", || !lines(&cli, "prompts.jsonl").is_empty()).await;
    let session = f.items()[0].session_id.clone().unwrap();
    until("the turn to be running", || f.s.chats.phase("demo", &session)["running"] == true).await;
    // Still within the allowance: the turn goes on.
    f.tick("23:31").await;
    assert!(f.events("budget_cancel").is_empty());
    assert_eq!(f.s.chats.phase("demo", &session)["running"], true);

    // The week is nearly spent while the turn runs (review M2): it is interrupted now, not at its end.
    set_usage(&f.s, 0.95);
    f.tick("23:32").await;
    let cancelled = f.events("budget_cancel");
    assert_eq!(cancelled.len(), 1, "{cancelled:?}");
    assert!(cancelled[0]["detail"]["reason"].as_str().unwrap().contains("allowance"), "{cancelled:?}");
    until("the turn to be stopped", || f.s.chats.phase("demo", &session)["running"] == false).await;

    // With the chat idle the next tick stops the item for the night, checkpointed.
    f.tick("23:35").await;
    let item = &f.items()[0];
    assert_eq!(item.state, "stopped");
    assert!(item.result["reason"].as_str().unwrap().contains("allowance"), "{:?}", item.result);
    assert_eq!(lines(&cli, "prompts.jsonl").len(), 1, "no new turn after the stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_limits_runs_and_logs_a_push_but_hard_limits_still_refuse() {
    let f = fixture(Autonomy::NoLimits, 0.40).await;
    f.plan("Ship the fix").await;
    let dir = f.item_dir("ship-the-fix");
    let push = "git push origin overnight/20300107/ship-the-fix";
    let force = "git push --force origin main";
    let cli = cli_for(
        f._tmp.path(),
        "item",
        &dir,
        json!({"turns": [{"steps": [push, force], "files": {"app.txt": "v3\n"}, "done": "Shipped."}]}),
    );
    f.tick("21:31").await;
    assert_eq!(f.night().state, "armed");
    f.tick("23:30").await;
    f.item_turns(&cli, 1).await;
    let answers = lines(&cli, "answers.jsonl");
    assert_ne!(answers[0]["response"]["response"]["hookSpecificOutput"]["permissionDecision"], "deny", "the push runs at No limits: {answers:?}");
    assert_eq!(lines(&cli, "prompts.jsonl")[0]["env"]["GIT_SSH_COMMAND"], Value::Null, "No limits keeps the remote");
    let refused = &answers[1]["response"]["response"]["hookSpecificOutput"];
    assert_eq!(refused["permissionDecision"], "deny");
    assert!(refused["permissionDecisionReason"].as_str().unwrap().contains("hard limits"), "{refused}");
    let outbound = f.events("outbound");
    assert_eq!(outbound.len(), 1);
    assert_eq!(outbound[0]["detail"]["call"], push);
    assert_eq!(outbound[0]["detail"]["autonomy"], "no_limits");
    assert_eq!(f.events("refused").len(), 1);
    until("the outbound journal line", || f.journal().contains("[No limits] Overnight, Ship the fix: pushing to a remote")).await;

    f.tick("23:35").await;
    assert_eq!(f.night().state, "done");
    let report = f.cards().into_iter().find(|c| c["payload"]["report"] == true).expect("the morning report");
    assert_eq!(report["title"], "Overnight report [No limits]: 1 of 1 done");
    let body = report["body"].as_str().unwrap();
    assert!(body.contains("## Done outside the worktrees (No limits)") && body.contains(push), "{body}");
    assert!(body.contains("1 call(s) were refused"), "{body}");
    keep_for_screens(&f, "no-limits");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_item_stops_when_tonights_weekly_allowance_is_spent() {
    let f = fixture(Autonomy::ManagerDecides, 0.40).await;
    f.plan("Long refactor").await;
    let dir = f.item_dir("long-refactor");
    let cli = cli_for(f._tmp.path(), "item", &dir, json!({"turns": [{"files": {"app.txt": "v2\n"}}]}));
    f.tick("21:31").await;
    f.tick("23:30").await;
    let n = f.night();
    // No usage history: half the 25% cap.
    assert_eq!(n.budget["allowances"][0]["allow"], 0.125);
    f.item_turns(&cli, 1).await;
    // The turn spent the rest of tonight's allowance.
    set_usage(&f.s, 0.53);
    f.tick("23:33").await;
    let item = &f.items()[0];
    assert_eq!(item.state, "stopped");
    assert!(item.result["reason"].as_str().unwrap().contains("spent tonight's weekly allowance"), "{:?}", item.result);
    assert_eq!(lines(&cli, "prompts.jsonl").len(), 1, "no nudge once the allowance is spent");
    assert_eq!(f.night().state, "done");
    let report = f.cards().into_iter().find(|c| c["payload"]["report"] == true).unwrap();
    assert!(report["body"].as_str().unwrap().contains("spent tonight's weekly allowance"));
    assert_eq!(report["payload"]["overnight"]["outcome"], "not_done");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_night_with_no_weekly_headroom_starts_nothing() {
    // 85% of the week used: above the 20% morning reserve, so tonight may spend nothing.
    let f = fixture(Autonomy::ManagerDecides, 0.85).await;
    f.plan("Anything").await;
    f.tick("21:31").await;
    f.tick("23:30").await;
    let n = f.night();
    assert_eq!(n.state, "done");
    assert_eq!(n.end_reason.as_deref(), Some("No account has weekly headroom to spare tonight."));
    assert!(f.items()[0].session_id.is_none(), "no chat was opened");
    assert!(!f.item_dir("anything").exists(), "no worktree was made");
}

/// With `P162_E2E_KEEP=<dir>`, copies the finished night's database and worktrees there, so a scratch server can show
/// the real cards and nights for screenshots. Off by default.
fn keep_for_screens(f: &Fixture, name: &str) {
    let Some(root) = std::env::var_os("P162_E2E_KEEP") else { return };
    let dest = PathBuf::from(root).join(name);
    let _ = std::fs::create_dir_all(&dest);
    let db = f.db();
    let _ = db.execute("VACUUM INTO ?1", [dest.join("ppm.db").to_string_lossy()]);
    let _ = std::fs::write(dest.join("project-path.txt"), f.proj.to_string_lossy().as_bytes());
}
