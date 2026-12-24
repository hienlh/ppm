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
    /// What this process's API calls said about the cache, for the turn that takes it over (`prompt_cache`).
    pub(crate) call_facts: super::prompt_cache::CallFacts,
    /// The account it is signed in to, with its token: a turn the CLI opens by itself runs on it.
    pub(crate) account: Option<(String, String)>,
    /// Whose turn it ran last.
    pub(crate) origin: Option<crate::assistant::full_mode::TurnOrigin>,
    /// It has opened a turn by itself ([`Idle::OwnTurn`]), which the chat is about to run on it.
    pub(crate) own_turn: bool,
}

impl Parked {
    pub(crate) fn new(conn: Connection, keep: Keep, fingerprint: String, args: Vec<String>, started: Instant, cache_ttl_ms: i64) -> Self {
        Self {
            conn,
            keep,
            fingerprint,
            args,
            started,
            last_turn_ended_ms: jiff::Timestamp::now().as_millisecond(),
            cache_ttl_ms,
            tabless: false,
            call_facts: Default::default(),
            account: None,
            origin: None,
            own_turn: false,
        }
    }

    /// The same CLI, with what its calls measured.
    pub(crate) fn with_call_facts(mut self, facts: super::prompt_cache::CallFacts) -> Self {
        self.call_facts = facts;
        self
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
        log_info!("sdk", "session={session} warm CLI closed reason={reason} ageMs={}", self.started.elapsed().as_millis());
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
pub(crate) enum Idle<T = Value> {
    /// The owner's next command (None when its inbox closed).
    Command(Option<T>),
    /// A second passed, or the CLI said something harmless: time to look at the cache and the tabs again.
    Tick,
    /// The CLI cannot be handed to another turn; the reason is its teardown reason.
    Gone(&'static str),
    /// The CLI opened a turn by itself: another Claude Code session wrote to it, which PPM does not see go in. The turn's
    /// first frame is unread again, for the turn that is run on this CLI to start with.
    OwnTurn,
    /// A frame the chat reads between turns: the `prompt_suggestion` the CLI writes after a turn's `result`, or a
    /// background task's `task_notification`.
    Frame(Value),
}

/// Waits for the chat's next command while reading the parked CLI, which is what delivers the answers to `/btw` and
/// `/context-usage` asked between turns. A CLI that exits is `stream_ended`. Every turn starts with an `init`, and through
/// the SDK host with the question that names its prompt before it, so one that comes here is a turn of the CLI's own;
/// anything of a turn without them (a message, a result, a permission request nobody can answer) closes the CLI as
/// `idle_output`.
pub(crate) async fn idle_wait<T>(parked: &mut Parked, command: impl Future<Output = Option<T>>) -> Idle<T> {
    tokio::select! {
        cmd = command => Idle::Command(cmd),
        frame = parked.conn.receive() => match frame {
            Err(_) => Idle::Gone("stream_ended"),
            Ok(f) if (f["type"] == "system" && f["subtype"] == "init") || f["request"]["callback_id"] == crate::claude_host::PROMPT_TURN_HOOK => {
                parked.conn.unread(f);
                Idle::OwnTurn
            }
            Ok(f) if matches!(f["type"].as_str(), Some("assistant" | "user" | "result" | "stream_event" | "control_request")) => Idle::Gone("idle_output"),
            Ok(f) if f["type"] == "prompt_suggestion" => Idle::Frame(f),
            // A background task that ends between turns: the chat keeps its end for PPM's own note (ppm/371).
            Ok(f) if f["type"] == "system" && f["subtype"] == "task_notification" => Idle::Frame(f),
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

fn is_pick_flag(arg: &str) -> bool {
    ["--thinking=", "--max-thinking-tokens=", "--thinking-display="].iter().any(|p| arg.starts_with(p))
}

/// The model a CLI was started on.
pub(crate) fn model_arg(args: &[String]) -> Option<&str> {
    args.iter().position(|a| a == "--model").and_then(|i| args.get(i + 1)).map(String::as_str)
}

/// What a turn's model, effort and thinking picks put on a command line, in its order.
fn picks(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == "--model" || arg == "--effort" {
            out.push(arg.clone());
            out.extend(it.next().cloned());
        } else if is_pick_flag(arg) {
            out.push(arg.clone());
        }
    }
    out
}

/// This turn's command line (`new`) carrying the picks a kept CLI was started with (`old`) instead of its own, put where
/// its `--model` stood. TS pushes a message into a live stream whatever model, effort or thinking it carries
/// (`pushMessage` ignores them), so when this line's fingerprint is the kept CLI's, that CLI takes the turn and runs it
/// on its own picks. Everything else (the session flag, the MCP config paths) stays this turn's, as the fingerprint
/// already compares it.
///
/// Not across the "1M context" switch: a `[1m]` name is a 1M window (`claude_spawn::cli_model`), so a kept CLI whose
/// name has the suffix where this line's has none, or the reverse, would run the turn in the other window. None then,
/// and the turn starts a CLI of its own. The switch's environment (`claude_spawn::context_env`) is in the fingerprint's
/// facts, so a flip of the switch already tells the two apart for models that take no suffix.
pub(crate) fn with_kept_picks(new: &[String], old: &[String]) -> Option<Vec<String>> {
    let kept = picks(old);
    let at = new.iter().position(|a| a == "--model")?;
    let kept_model = kept.iter().position(|a| a == "--model").and_then(|i| kept.get(i + 1))?;
    let new_model = new.get(at + 1)?;
    let one_m = |m: &str| super::claude_spawn::strip_1m(m).len() != m.len();
    if one_m(kept_model) != one_m(new_model) {
        return None;
    }
    let mut out = Vec::with_capacity(new.len());
    let mut it = new.iter().enumerate();
    while let Some((i, arg)) = it.next() {
        if i == at {
            out.extend(kept.iter().cloned());
        }
        if arg == "--model" || arg == "--effort" {
            it.next();
        } else if !is_pick_flag(arg) {
            out.push(arg.clone());
        }
    }
    Some(out)
}

/// `args` with the mode its `--permission-mode` names replaced: a kept CLI that was switched live (`set_permission_mode`)
/// still carries the mode it was spawned in, and `queryOptions.permissionMode` follows the switch in TS. None when the
/// line names no mode.
pub(crate) fn with_permission_mode(args: &[String], mode: &str) -> Option<Vec<String>> {
    let at = args.iter().position(|a| a == "--permission-mode")? + 1;
    let mut out = args.to_vec();
    *out.get_mut(at)? = mode.to_owned();
    Some(out)
}

/// Why a parked CLI was not the one this turn needed, as the turn's cold start reports it. TS tears a stream down when
/// the model, effort, mode or thinking changes (`set_model`, `set_effort`, `permission_mode`, `set_thinking`); anything
/// else is a changed option.
pub(crate) fn mismatch_reason(old: &[String], new: &[String]) -> &'static str {
    let value = |args: &[String], flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1).cloned());
    // The `--thinking=…`/`--max-thinking-tokens=…` flags the session's thinking pick sets (TS aborts on `set_thinking`).
    let thinking = |args: &[String]| -> Vec<String> {
        args.iter().filter(|a| a.starts_with("--thinking=") || a.starts_with("--max-thinking-tokens=")).cloned().collect()
    };
    if value(old, "--model") != value(new, "--model") {
        "set_model"
    } else if value(old, "--effort") != value(new, "--effort") {
        "set_effort"
    } else if value(old, "--permission-mode") != value(new, "--permission-mode") {
        "permission_mode"
    } else if thinking(old) != thinking(new) {
        "set_thinking"
    } else {
        "options_changed"
    }
}

/// What the CLI a turn runs on has shown of its prompt cache: when it started, and the window the API last reported
/// (`lastTurnCacheTtlMs`). A retry that respawns the CLI starts both over: the new process may run on another account,
/// whose window the old one's report says nothing about.
pub(crate) struct WarmWindow {
    pub(crate) started: Instant,
    reported: Option<i64>,
}

impl WarmWindow {
    /// A CLI started now.
    pub(crate) fn new() -> Self {
        Self::of(Instant::now(), None)
    }
    /// A parked CLI taken over, with what it reported.
    pub(crate) fn of(started: Instant, reported: Option<i64>) -> Self {
        Self { started, reported }
    }
    /// The turn replaced its CLI.
    pub(crate) fn respawned(&mut self) {
        *self = Self::new();
    }
    /// A top-level assistant frame: the window it reports, if any, replaces the one held.
    pub(crate) fn saw(&mut self, frame: &Value) {
        if let Some(ttl) = reported_cache_ttl_ms(frame) {
            self.reported = Some(ttl);
        }
    }
    /// The window to park the CLI for: the reported one, else what the turn's credential implies.
    pub(crate) fn ttl(&self, provider: &Value, token: Option<&str>) -> i64 {
        self.reported.unwrap_or_else(|| credential_cache_ttl_ms(provider, token))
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
    let shell_base = std::env::var_os("ANTHROPIC_BASE_URL").map(|v| v.to_string_lossy().into_owned()).unwrap_or_default();
    let shell_oauth = std::env::var_os("CLAUDE_CODE_OAUTH_TOKEN").is_some_and(|v| !v.is_empty());
    credential_window(provider, token, &shell_base, shell_oauth)
}

/// `credential_cache_ttl_ms` with the shell's `ANTHROPIC_BASE_URL` and whether it holds a `CLAUDE_CODE_OAUTH_TOKEN`.
fn credential_window(provider: &Value, token: Option<&str>, shell_base: &str, shell_oauth: bool) -> i64 {
    let custom_base = provider["base_url"].as_str().is_some_and(|s| !s.is_empty());
    if custom_base || (!shell_base.is_empty() && !shell_base.contains("/proxy")) {
        return API_KEY_CACHE_TTL_MS;
    }
    // `cfg.api_key?.trim()`: JavaScript's whitespace, not Rust's (U+FEFF is blank there, U+0085 is not).
    if provider["api_key"].as_str().is_some_and(|k| !crate::basic::appearance::js_trim(k).is_empty()) {
        return API_KEY_CACHE_TTL_MS;
    }
    if let Some(token) = token.filter(|t| !t.is_empty()) {
        return if token.starts_with("sk-ant-oat") { SUBSCRIPTION_CACHE_TTL_MS } else { API_KEY_CACHE_TTL_MS };
    }
    if shell_oauth {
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
    fn a_command_line_takes_the_kept_clis_picks_and_keeps_the_rest_of_its_own() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let old = v(&["-p", "--session-id", "s", "--model", "a", "--thinking=adaptive", "--thinking-display=summarized", "--effort", "high", "--mcp-config", "/tmp/1"]);
        let new = v(&["-p", "--resume", "s", "--model", "b", "--thinking=disabled", "--effort", "low", "--mcp-config", "/tmp/2"]);
        let want = v(&["-p", "--resume", "s", "--model", "a", "--thinking=adaptive", "--thinking-display=summarized", "--effort", "high", "--mcp-config", "/tmp/2"]);
        assert_eq!(with_kept_picks(&new, &old), Some(want));
        // A line without an effort takes the kept one's; one the kept CLI lacks is dropped.
        let bare = v(&["-p", "--resume", "s", "--model", "b", "--mcp-config", "/tmp/2"]);
        assert_eq!(with_kept_picks(&bare, &old).unwrap()[7..9], v(&["--effort", "high"])[..]);
        let no_effort = v(&["-p", "--session-id", "s", "--model", "a"]);
        assert_eq!(with_kept_picks(&new, &no_effort), Some(v(&["-p", "--resume", "s", "--model", "a", "--mcp-config", "/tmp/2"])));
        assert_eq!(with_kept_picks(&v(&["-p"]), &old), None);
    }

    #[test]
    fn a_kept_cli_never_takes_a_turn_across_the_1m_switch() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let kept_200k = v(&["-p", "--session-id", "s", "--model", "claude-opus-5-6", "--effort", "high"]);
        let kept_1m = v(&["-p", "--session-id", "s", "--model", "claude-opus-5-6[1m]", "--effort", "high"]);
        let turn_1m = v(&["-p", "--resume", "s", "--model", "claude-opus-5-6[1m]", "--effort", "high"]);
        let turn_200k = v(&["-p", "--resume", "s", "--model", "claude-opus-5-6", "--effort", "high"]);
        // Turned on since the CLI started, or off: the turn needs a CLI with the other window.
        assert_eq!(with_kept_picks(&turn_1m, &kept_200k), None);
        assert_eq!(with_kept_picks(&turn_200k, &kept_1m), None);
        // Same window, another model: the kept CLI still takes it on its own picks, as before.
        let other_1m = v(&["-p", "--resume", "s", "--model", "claude-opus-5-5[1m]", "--effort", "high"]);
        assert_eq!(with_kept_picks(&other_1m, &kept_1m), Some(turn_1m.clone()));
        // Two names without the suffix are the same window under the same switch (its environment is in the
        // fingerprint's facts): a kept Haiku CLI takes a bare Opus turn on its own picks, as TS pushes into it.
        let kept_haiku = v(&["-p", "--session-id", "s", "--model", "claude-haiku-5-5", "--effort", "high"]);
        assert!(with_kept_picks(&turn_200k, &kept_haiku).is_some());
        // A 1M CLI never takes a Haiku turn, nor the reverse.
        let turn_haiku = v(&["-p", "--resume", "s", "--model", "claude-haiku-5-5", "--effort", "high"]);
        assert_eq!(with_kept_picks(&turn_haiku, &kept_1m), None);
        // And the fingerprint itself tells the two windows apart, so neither a kept nor a spare CLI matches.
        let print = |args: &[String]| {
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            SpawnPrint::new(&refs, &[], json!({})).digest(Some("k"))
        };
        assert_ne!(print(&turn_1m), print(&turn_200k));
    }

    #[test]
    fn a_cli_switched_live_is_matched_by_the_mode_it_is_in_not_the_one_it_was_spawned_in() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let spawned = v(&["--resume", "s", "--permission-mode", "default", "--model", "a"]);
        let next_turn = v(&["--resume", "s", "--permission-mode", "bypassPermissions", "--model", "a"]);
        assert_eq!(mismatch_reason(&spawned, &next_turn), "permission_mode");
        let switched = with_permission_mode(&spawned, "bypassPermissions").unwrap();
        assert_eq!(switched, next_turn, "only the mode's value moves");
        assert_eq!(with_permission_mode(&v(&["--model", "a"]), "plan"), None, "no mode on the line, nothing to move");
        assert_eq!(with_permission_mode(&v(&["--permission-mode"]), "plan"), None, "a flag with no value is left alone");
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

    #[test]
    fn the_credential_window_trims_the_settings_key_as_javascript_does() {
        let oauth = Some("sk-ant-oat01-fixture");
        let key = |k: &str| json!({"api_key": k});
        // U+FEFF is blank to `String.prototype.trim`: no key, so the subscription token decides (an hour).
        assert_eq!(credential_window(&key("\u{feff}"), oauth, "", false), SUBSCRIPTION_CACHE_TTL_MS);
        // U+0085 is not: a key, five minutes. Rust's `trim` reads both the other way round.
        assert_eq!(credential_window(&key("\u{85}"), oauth, "", false), API_KEY_CACHE_TTL_MS);
        assert_eq!(credential_window(&key(" \t\u{3000}"), oauth, "", false), SUBSCRIPTION_CACHE_TTL_MS);
        assert_eq!(credential_window(&key("sk-ant-api"), oauth, "", false), API_KEY_CACHE_TTL_MS);
        assert_eq!(credential_window(&json!({}), Some("sk-ant-api03"), "", true), API_KEY_CACHE_TTL_MS);
        // An empty token is no token (`if (token)`): the shell decides.
        assert_eq!(credential_window(&json!({}), Some(""), "", true), SUBSCRIPTION_CACHE_TTL_MS);
        assert_eq!(credential_window(&json!({}), None, "", false), API_KEY_CACHE_TTL_MS);
        assert_eq!(credential_window(&json!({}), oauth, "https://example.test", false), API_KEY_CACHE_TTL_MS);
        assert_eq!(credential_window(&json!({}), oauth, "http://127.0.0.1:1/proxy", false), SUBSCRIPTION_CACHE_TTL_MS);
        assert_eq!(credential_window(&json!({"base_url": "https://x.test"}), oauth, "", false), API_KEY_CACHE_TTL_MS);
    }

    #[test]
    fn a_respawned_cli_forgets_the_window_and_age_of_the_one_it_replaced() {
        let hour = json!({"message": {"usage": {"cache_creation": {"ephemeral_1h_input_tokens": 3}}}});
        let silent = json!({"message": {"usage": {}}});
        let api_key = Some("sk-ant-api03-fixture");
        let old = Instant::now() - Duration::from_secs(600);
        // Kept CLI: a silent turn keeps the hour its earlier turn reported.
        let mut kept = WarmWindow::of(old, Some(SUBSCRIPTION_CACHE_TTL_MS));
        kept.saw(&silent);
        assert_eq!(kept.ttl(&json!({}), api_key), SUBSCRIPTION_CACHE_TTL_MS);
        assert_eq!(kept.started, old);
        // Retried onto an API-key account whose new process reports nothing: that credential's five minutes, aged
        // from the new process.
        let mut retried = WarmWindow::of(old, Some(SUBSCRIPTION_CACHE_TTL_MS));
        retried.respawned();
        retried.saw(&silent);
        assert_eq!(retried.ttl(&json!({}), api_key), API_KEY_CACHE_TTL_MS);
        assert!(retried.started > old + Duration::from_secs(590));
        // What the replacement reports still wins.
        retried.saw(&hour);
        assert_eq!(retried.ttl(&json!({}), api_key), SUBSCRIPTION_CACHE_TTL_MS);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_idle_cli_still_answers_and_goes_when_it_exits_or_starts_work_of_its_own() {
        use crate::accounts::CliLogin;
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("cli.py");
        crate::test_fakes::write_fake_mode(&cli, r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    f = json.loads(line)
    r = f.get("request", {})
    sub = r.get("subtype")
    if sub == "side_question":
        print(json.dumps({"type": "control_response", "response": {"subtype": "success", "request_id": f["request_id"], "response": {"response": "idle answer"}}}), flush=True)
    elif sub == "emit_status":
        print(json.dumps({"type": "system", "subtype": "status"}), flush=True)
    elif sub == "emit_init":
        print(json.dumps({"type": "system", "subtype": "init", "session_id": "s"}), flush=True)
    elif sub == "emit_assistant":
        print(json.dumps({"type": "assistant", "message": {"content": []}}), flush=True)
    elif sub == "die":
        sys.exit(0)
"#, 0o700);
        let park = || {
            let conn = Connection::spawn(&cli, dir.path(), &CliLogin::default(), &[]).unwrap();
            Parked::new(conn, Keep::new(), "print".into(), Vec::new(), Instant::now(), 1000)
        };
        /// Waits through ticks for the first thing that is not one.
        async fn settle(parked: &mut Parked, done: impl Fn() -> bool) -> Option<&'static str> {
            for _ in 0..50 {
                match idle_wait(parked, std::future::pending::<Option<Value>>()).await {
                    Idle::Tick if done() => return None,
                    Idle::Tick => {}
                    Idle::Gone(why) => return Some(why),
                    Idle::OwnTurn => return Some("own_turn"),
                    Idle::Command(_) => unreachable!("no command was sent"),
                    Idle::Frame(f) => unreachable!("the CLI wrote no suggestion: {f}"),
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
        assert!(matches!(idle_wait(&mut parked, std::future::pending::<Option<Value>>()).await, Idle::Tick));
        assert!(started.elapsed() < Duration::from_millis(900), "the status frame woke it, not the timer");
        status.abort();
        // A turn of its own is handed on whole: its first frame is the next one read.
        let init = tokio::spawn({
            let control = control.clone();
            async move { control.request(json!({"subtype": "emit_init"}), false).await }
        });
        assert_eq!(settle(&mut parked, || false).await, Some("own_turn"));
        assert_eq!(parked.conn.receive().await.unwrap()["subtype"], "init");
        init.abort();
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
