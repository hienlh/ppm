//! A chat's Claude CLI kept alive between its turns (TS `streamingSessions` in `src/providers/claude-agent-sdk.ts`).
//!
//! TS starts one CLI per chat and pushes each later message into it; the process goes only when something tears the
//! stream down (a cancel, a release, a restart, a model change) or when keeping it saves nothing: its prompt cache has
//! lapsed with no tab watching (`scheduleSubprocessRelease` in `src/server/ws/chat.ts`), or too many tabless chats hold
//! one (`enforceWarmIdleCap`). Here a turn parks its CLI when it ends and the next turn takes it back, but only when it
//! would have spawned exactly that process: any difference in what the CLI was started with closes it and the turn
//! starts cold, so a warm process can cost the speed-up but never the behaviour.

use crate::claude::Connection;
use serde_json::{json, Value};
use std::future::Future;
use std::time::{Duration, Instant};

/// `SUBSCRIPTION_PROMPT_CACHE_TTL_MS` / `API_KEY_PROMPT_CACHE_TTL_MS` (TS `src/services/subprocess-retention.ts`).
pub(crate) const SUBSCRIPTION_CACHE_TTL_MS: i64 = 60 * 60_000;
pub(crate) const API_KEY_CACHE_TTL_MS: i64 = 5 * 60_000;
/// `MAX_WARM_IDLE_SESSIONS`: how many tabless chats may hold a CLI at once.
pub(crate) const MAX_WARM_IDLE: usize = 10;

/// What must live exactly as long as the CLI: its MCP access tokens and config files, its spawn-tracker entry.
/// Behind a mutex only so the chat's state stays `Sync`; nothing reads it.
pub(crate) struct Keep(std::sync::Mutex<Vec<Box<dyn Send>>>);

impl Keep {
    pub(crate) fn new() -> Self {
        Self(std::sync::Mutex::new(Vec::new()))
    }
    pub(crate) fn hold<T: Send + 'static>(&mut self, item: Option<T>) {
        if let Some(item) = item {
            self.0.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner).push(Box::new(item));
        }
    }
}

/// A CLI between turns.
pub(crate) struct Parked {
    pub(crate) conn: Connection,
    pub(crate) keep: Keep,
    pub(crate) fingerprint: String,
    /// The arguments it was spawned with, to say which changed when a turn cannot take it.
    pub(crate) args: Vec<String>,
    started: Instant,
    /// When its last turn ended (ms since epoch): the prompt cache was written then.
    pub(crate) last_turn_ended_ms: i64,
    /// The cache window the API last reported for this process, else what the credential implies.
    pub(crate) cache_ttl_ms: i64,
    /// No tab was watching at the last look: the warm idle cap has been applied for this stretch.
    pub(crate) tabless: bool,
}

impl Parked {
    pub(crate) fn new(conn: Connection, keep: Keep, fingerprint: String, args: Vec<String>, started: Instant, cache_ttl_ms: i64) -> Self {
        Self { conn, keep, fingerprint, args, started, last_turn_ended_ms: jiff::Timestamp::now().as_millisecond(), cache_ttl_ms, tabless: false }
    }

    pub(crate) fn started(&self) -> Instant {
        self.started
    }

    /// When keeping it stops protecting a prompt cache (`cacheReleaseDelayMs`).
    pub(crate) fn cache_expires_ms(&self) -> i64 {
        self.last_turn_ended_ms + self.cache_ttl_ms
    }

    /// Ends the CLI off the caller's task: the actor never waits on a process it is giving up.
    pub(crate) fn close(self, session: &str, reason: &str) {
        eprintln!("[sdk] session={session} warm CLI closed reason={reason} ageMs={}", self.started.elapsed().as_millis());
        let Parked { conn, keep, .. } = self;
        let task = async move {
            let _ = conn.cancel().await;
            drop(keep);
        };
        match tokio::runtime::Handle::try_current() {
            Ok(rt) => {
                rt.spawn(task);
            }
            Err(_) => drop(task),
        }
    }
}

/// What woke an idle chat that holds a parked CLI.
pub(crate) enum Idle {
    /// The chat's next command (None when its inbox closed).
    Command(Option<Value>),
    /// A second passed, or the CLI said something harmless: time to look at the cache and the tabs again.
    Tick,
    /// The CLI cannot be handed to another turn; the reason is its teardown reason.
    Gone(&'static str),
}

/// Waits for the chat's next command while reading the parked CLI, which is what delivers the answers to `/btw` and
/// `/context-usage` asked between turns. A CLI that exits is `stream_ended`; one that starts work of its own with no turn
/// to show it in (a message, a result, a permission request nobody can answer) is closed as `idle_output`.
pub(crate) async fn idle_wait(parked: &mut Parked, command: impl Future<Output = Option<Value>>) -> Idle {
    tokio::select! {
        cmd = command => Idle::Command(cmd),
        frame = parked.conn.receive() => match frame {
            Err(_) => Idle::Gone("stream_ended"),
            Ok(f) if matches!(f["type"].as_str(), Some("assistant" | "user" | "result" | "stream_event" | "control_request")) => Idle::Gone("idle_output"),
            Ok(_) => Idle::Tick,
        },
        _ = tokio::time::sleep(Duration::from_secs(1)) => Idle::Tick,
    }
}

/// Everything a turn would spawn the CLI with but its session flag and its credential (`spawnFingerprint`): the
/// arguments with each per-process MCP config path masked, plus the facts those configs and the environment carry.
/// Owned, so a turn can take it to the end without holding on to what the arguments borrow.
pub(crate) struct SpawnPrint {
    shown: Vec<String>,
    facts: Value,
}

impl SpawnPrint {
    pub(crate) fn new(args: &[&str], masked_paths: &[&str], facts: Value) -> Self {
        let mut shown = Vec::with_capacity(args.len());
        let mut skip_next = false;
        for arg in args {
            if skip_next {
                skip_next = false;
                continue;
            }
            // `--session-id` on the first turn and `--resume` after it start the same conversation.
            if matches!(*arg, "--session-id" | "--resume") {
                skip_next = true;
                continue;
            }
            match masked_paths.iter().position(|p| p == arg) {
                Some(i) => shown.push(format!("<mcp-config {i}>")),
                None => shown.push((*arg).to_owned()),
            }
        }
        Self { shown, facts }
    }

    /// The digest for the credential the process runs on (an account switch changes it).
    pub(crate) fn digest(&self, token: Option<&str>) -> String {
        use sha2::Digest;
        let text = json!({"args": self.shown, "facts": self.facts, "token": token}).to_string();
        sha2::Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// Why a parked CLI was not the one this turn needed, as the turn's cold start reports it. TS tears a stream down when
/// the model, effort or mode changes (`set_model`, `set_effort`, `permission_mode`); anything else is a changed option.
pub(crate) fn mismatch_reason(old: &[String], new: &[String]) -> &'static str {
    let value = |args: &[String], flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1).cloned());
    if value(old, "--model") != value(new, "--model") {
        "set_model"
    } else if value(old, "--effort") != value(new, "--effort") {
        "set_effort"
    } else if value(old, "--permission-mode") != value(new, "--permission-mode") {
        "permission_mode"
    } else {
        "options_changed"
    }
}

/// The cache window a top-level assistant frame reports (`messageCacheTtl`): the longer window wins, silence is none.
pub(crate) fn reported_cache_ttl_ms(frame: &Value) -> Option<i64> {
    let c = &frame["message"]["usage"]["cache_creation"];
    let n = |key: &str| c[key].as_f64().filter(|v| v.is_finite()).unwrap_or(0.0);
    if !c.is_object() {
        None
    } else if n("ephemeral_1h_input_tokens") > 0.0 {
        Some(SUBSCRIPTION_CACHE_TTL_MS)
    } else if n("ephemeral_5m_input_tokens") > 0.0 {
        Some(API_KEY_CACHE_TTL_MS)
    } else {
        None
    }
}

/// The window the credential implies when the API named none (`promptCacheTtlMs`): an hour only on a Claude
/// subscription, five minutes on an API key or behind a custom endpoint.
pub(crate) fn credential_cache_ttl_ms(provider: &Value, token: Option<&str>) -> i64 {
    let shell_base = std::env::var("ANTHROPIC_BASE_URL").unwrap_or_default();
    let custom_base = provider["base_url"].as_str().is_some_and(|s| !s.is_empty());
    if custom_base || (!shell_base.is_empty() && !shell_base.contains("/proxy")) {
        return API_KEY_CACHE_TTL_MS;
    }
    if provider["api_key"].as_str().is_some_and(|k| !k.trim().is_empty()) {
        return API_KEY_CACHE_TTL_MS;
    }
    if let Some(token) = token {
        return if token.starts_with("sk-ant-oat") { SUBSCRIPTION_CACHE_TTL_MS } else { API_KEY_CACHE_TTL_MS };
    }
    if std::env::var_os("CLAUDE_CODE_OAUTH_TOKEN").is_some_and(|v| !v.is_empty()) {
        SUBSCRIPTION_CACHE_TTL_MS
    } else {
        API_KEY_CACHE_TTL_MS
    }
}

/// Which tabless warm chats to release once more than `cap` hold a CLI, longest idle first (`selectWarmIdleEvictions`).
pub(crate) fn warm_idle_evictions(mut idle: Vec<(String, i64)>, cap: usize) -> Vec<String> {
    if idle.len() <= cap {
        return Vec::new();
    }
    let excess = idle.len() - cap;
    idle.sort_by_key(|(_, since)| *since);
    idle.into_iter().take(excess).map(|(id, _)| id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_print_ignores_the_session_flag_and_config_paths_but_nothing_else() {
        let print = |args: &[&str], masked: &[&str], facts: Value, token: Option<&str>| SpawnPrint::new(args, masked, facts).digest(token);
        let a = print(&["--include-partial-messages", "--session-id", "s1", "--mcp-config", "/tmp/a", "--model", "m"], &["/tmp/a"], json!({"t": 1}), Some("k"));
        let b = print(&["--include-partial-messages", "--resume", "s1", "--mcp-config", "/tmp/b", "--model", "m"], &["/tmp/b"], json!({"t": 1}), Some("k"));
        assert_eq!(a, b);
        let other_model = print(&["--include-partial-messages", "--resume", "s1", "--mcp-config", "/tmp/b", "--model", "n"], &["/tmp/b"], json!({"t": 1}), Some("k"));
        assert_ne!(a, other_model);
        let other_facts = print(&["--include-partial-messages", "--resume", "s1", "--mcp-config", "/tmp/b", "--model", "m"], &["/tmp/b"], json!({"t": 2}), Some("k"));
        assert_ne!(a, other_facts);
        let no_config = print(&["--include-partial-messages", "--resume", "s1", "--model", "m"], &[], json!({"t": 1}), Some("k"));
        assert_ne!(a, no_config);
        let other_account = print(&["--include-partial-messages", "--resume", "s1", "--mcp-config", "/tmp/b", "--model", "m"], &["/tmp/b"], json!({"t": 1}), Some("j"));
        assert_ne!(a, other_account);
    }

    #[test]
    fn mismatch_reason_names_what_ts_would_have_torn_down_for() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let old = v(&["--model", "a", "--effort", "high", "--permission-mode", "default"]);
        assert_eq!(mismatch_reason(&old, &v(&["--model", "b", "--effort", "high", "--permission-mode", "default"])), "set_model");
        assert_eq!(mismatch_reason(&old, &v(&["--model", "a", "--permission-mode", "default"])), "set_effort");
        assert_eq!(mismatch_reason(&old, &v(&["--model", "a", "--effort", "high", "--permission-mode", "plan"])), "permission_mode");
        assert_eq!(mismatch_reason(&old, &v(&["--model", "a", "--effort", "high", "--permission-mode", "default", "--max-turns", "5"])), "options_changed");
    }

    #[test]
    fn cache_window_reported_by_the_api_prefers_the_hour_and_treats_silence_as_none() {
        let f = |cc: Value| json!({"message": {"usage": {"cache_creation": cc}}});
        assert_eq!(reported_cache_ttl_ms(&f(json!({"ephemeral_1h_input_tokens": 3, "ephemeral_5m_input_tokens": 9}))), Some(SUBSCRIPTION_CACHE_TTL_MS));
        assert_eq!(reported_cache_ttl_ms(&f(json!({"ephemeral_5m_input_tokens": 9}))), Some(API_KEY_CACHE_TTL_MS));
        assert_eq!(reported_cache_ttl_ms(&f(json!({"ephemeral_1h_input_tokens": 0}))), None);
        assert_eq!(reported_cache_ttl_ms(&json!({"message": {"usage": {}}})), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_idle_cli_still_answers_and_goes_when_it_exits_or_starts_work_of_its_own() {
        use crate::accounts::CliLogin;
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("cli.py");
        std::fs::write(&cli, r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    f = json.loads(line)
    r = f.get("request", {})
    sub = r.get("subtype")
    if sub == "side_question":
        print(json.dumps({"type": "control_response", "response": {"subtype": "success", "request_id": f["request_id"], "response": {"response": "idle answer"}}}), flush=True)
    elif sub == "emit_status":
        print(json.dumps({"type": "system", "subtype": "status"}), flush=True)
    elif sub == "emit_assistant":
        print(json.dumps({"type": "assistant", "message": {"content": []}}), flush=True)
    elif sub == "die":
        sys.exit(0)
"#).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        let park = || {
            let conn = Connection::spawn(&cli, dir.path(), &CliLogin::default(), &[]).unwrap();
            Parked::new(conn, Keep::new(), "print".into(), Vec::new(), Instant::now(), 1000)
        };
        /// Waits through ticks for the first thing that is not one.
        async fn settle(parked: &mut Parked, done: impl Fn() -> bool) -> Option<&'static str> {
            for _ in 0..50 {
                match idle_wait(parked, std::future::pending()).await {
                    Idle::Tick if done() => return None,
                    Idle::Tick => {}
                    Idle::Gone(why) => return Some(why),
                    Idle::Command(_) => unreachable!("no command was sent"),
                }
            }
            panic!("the parked CLI never settled");
        }

        let mut parked = park();
        let control = parked.conn.controller();
        let ask = tokio::spawn({
            let control = control.clone();
            async move { control.request(json!({"subtype": "side_question", "question": "q"}), false).await }
        });
        assert_eq!(settle(&mut parked, || ask.is_finished()).await, None, "an idle CLI is read, so its answer arrives");
        assert_eq!(ask.await.unwrap().unwrap(), json!({"response": "idle answer"}));
        // The chat's next command wins over reading the CLI.
        assert!(matches!(idle_wait(&mut parked, async { Some(json!({"type": "message"})) }).await, Idle::Command(Some(_))));
        // A harmless frame is only a tick; a turn frame with no turn to show it in closes the process.
        let status = tokio::spawn({
            let control = control.clone();
            async move { control.request(json!({"subtype": "emit_status"}), false).await }
        });
        let started = Instant::now();
        assert!(matches!(idle_wait(&mut parked, std::future::pending()).await, Idle::Tick));
        assert!(started.elapsed() < Duration::from_millis(900), "the status frame woke it, not the timer");
        status.abort();
        tokio::spawn(async move { control.request(json!({"subtype": "emit_assistant"}), false).await });
        assert_eq!(settle(&mut parked, || false).await, Some("idle_output"));
        parked.close("s", "idle_output");

        let mut parked = park();
        let control = parked.conn.controller();
        tokio::spawn(async move { control.request(json!({"subtype": "die"}), false).await });
        assert_eq!(settle(&mut parked, || false).await, Some("stream_ended"));
    }

    #[test]
    fn warm_idle_cap_evicts_the_longest_idle_first() {
        let idle = vec![("c".into(), 30), ("a".into(), 10), ("b".into(), 20)];
        assert_eq!(warm_idle_evictions(idle.clone(), 3), Vec::<String>::new());
        assert_eq!(warm_idle_evictions(idle, 1), vec!["a".to_string(), "b".to_string()]);
    }
}
