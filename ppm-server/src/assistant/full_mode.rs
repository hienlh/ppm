//! Full mode for the PPM Assistant (Settings → PPM Assistant → Permissions): in a turn the user started, PPM's own
//! approval cards are answered "approved" by PPM itself, the way a chat in bypass mode runs without asking.
//!
//! What still shows a card whatever the mode (the hard limits):
//!  - a turn PPM started on its own (a watch report, a wake-up, a digest, a task decision) or one whose start PPM did not
//!    see: Full mode applies only to turns the user opened in PPM or on Telegram;
//!  - a tool's own `always_ask` reason (a setting that changes permissions, an install): the tool decides it from its
//!    catalog, this module only honours it;
//!  - the hard-limit table in [`hard_limit`] (`assistant-full-mode.ts:hardLimitReason`): private folders, git push,
//!    public links, non-Tailscale port forwards, answering another chat's card, database writes outside
//!    `db_write_connections`, editing a connection listed in `db_write_connections`, and `ext:` extension commands;
//!  - more than [`PER_TURN`] actions in one turn or [`PER_HOUR`] in a rolling hour: the next one asks, which stops a
//!    loop running away.
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

/// Actions one turn may run without a card before the next one asks.
pub(crate) const PER_TURN: usize = 10;
/// Actions all Assistant sessions together may run without a card in a rolling hour.
pub(crate) const PER_HOUR: usize = 30;
const HOUR_MS: i64 = 60 * 60_000;

/// How a message arriving during a running turn should be scheduled (`priority` field).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MessagePriority {
    /// Interrupt or steer immediately (`priority: "now"`, or legacy WS `queued && sendNow`).
    Now,
    /// Steer at the next step when steerable (`priority: "next"`).
    Next,
    /// Wait behind the running turn and open its own turn once it finishes (`priority: "later"`).
    Later,
}

impl MessagePriority {
    /// Explicit priority on the message (`None` for a plain browser WS message that omits `priority` and `sendNow`).
    pub(crate) fn of_message(msg: &Value) -> Option<Self> {
        match msg["priority"].as_str() {
            Some("now") => Some(Self::Now),
            Some("next") => Some(Self::Next),
            Some("later") => Some(Self::Later),
            _ if msg["queued"] == true && msg["sendNow"] == true => Some(Self::Now),
            _ => None,
        }
    }
}

/// The server-set origin of a turn TS runs outside the chat socket: `group-chat`, `scheduler` or `proxy`. Only internal
/// callers write `_internalOrigin`; the chat socket strips it from what a client sends.
pub(crate) fn internal_origin(msg: &Value) -> Option<&'static str> {
    match msg["_internalOrigin"].as_str()? {
        "group-chat" => Some("group-chat"),
        "scheduler" => Some("scheduler"),
        "proxy" => Some("proxy"),
        _ => None,
    }
}

/// Who started a turn, as the server saw its opening message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TurnOrigin {
    /// Typed in a PPM tab.
    Ws,
    /// Typed in a paired Telegram chat.
    Telegram,
    /// PPM's own message to the chat (a task decision, a spec step).
    PpmUi,
    /// A watch report or wake-up: nobody asked, so nothing in the turn asks anybody.
    Watch,
    /// PPM's own message that is news rather than the user's choice (a deferred card's outcome, TS `markTurnUnattended`):
    /// `ppm_ui` to every reader, but unattended like a watch turn, so nothing in it asks anybody either.
    Unattended,
    /// Another chat's message.
    Session,
    /// An extension or headless REST turn (`_extension`).
    Extension,
    /// A group chat member or router turn, a prompt schedule run or an agent proxy turn (`_internalOrigin`): TS runs
    /// these through `chatService.sendMessage` or the provider, outside the chat socket's `activeSessions`, so nothing
    /// the socket adds (Smart, remembered rules, notifications, lifecycle events) applies to them.
    Internal,
}
impl TurnOrigin {
    /// Whether a card of this turn reaches the PPM Assistant's Waiting-on-you list (and Telegram) when no screen shows
    /// the chat. An extension's or a headless turn is left out of the list, and an internal turn's cards are quiet (no
    /// lifecycle listener hears them), so nobody would be told that such a turn waits.
    pub(crate) fn tells_assistant(self) -> bool {
        !matches!(self, Self::Extension | Self::Internal)
    }
    /// The origin a queued message carries into its turn. Flags are the server's: the socket reader strips
    /// the ones a client could send and adds `_fromUserSocket` itself.
    pub(crate) fn of_message(msg: &Value) -> Self {
        if msg["_fromUserSocket"] == true {
            Self::Ws
        } else if msg["_fromTelegram"] == true {
            Self::Telegram
        } else if msg["_watchTurn"] == true {
            Self::Watch
        } else if msg["_extension"].is_string() {
            Self::Extension
        } else if internal_origin(msg).is_some() {
            Self::Internal
        } else if msg["_systemTurn"] == true && msg["_unattendedTurn"] == true {
            Self::Unattended
        } else if msg["_systemTurn"] == true || msg["_traceOrigin"].is_string() {
            Self::PpmUi
        } else {
            Self::Session
        }
    }
    /// PPM opened this turn on its own with nobody in it (TS `isUnattendedTurn`): a watch report or a deferred card's
    /// outcome. Nothing in it asks the user for anything.
    pub(crate) fn is_unattended(self) -> bool {
        matches!(self, Self::Watch | Self::Unattended)
    }
    /// The user opened this turn.
    pub(crate) fn is_user(self) -> bool {
        matches!(self, Self::Ws | Self::Telegram)
    }
    /// The same turn once something the user did not write has a part in it (another Claude Code session's message, which
    /// reaches the CLI past PPM): what the user's own turns may do unasked, it asks for. Only a new message of the user's
    /// makes it the user's again.
    pub(crate) fn without_user(self) -> Self {
        if self.is_user() {
            Self::Session
        } else {
            self
        }
    }
    pub(crate) fn channel(self) -> &'static str {
        match self {
            Self::Ws => "ws",
            Self::Telegram => "telegram",
            Self::Watch => "watch",
            Self::Session => "session",
            Self::PpmUi | Self::Unattended => "ppm",
            Self::Extension => "extension",
            Self::Internal => "internal",
        }
    }
    /// `telegram` when the turn was typed there, else `ppm`: what a settings change records as its origin.
    pub(crate) fn change_origin(self) -> &'static str {
        if self == Self::Telegram {
            "telegram"
        } else {
            "ppm"
        }
    }
    /// Matches TS `chat-turn-origin.ts:49` (`!m.scripted && m.priority !== "later" && m.origin !== "extension"`):
    /// sets `active` when opening from idle or when a non-scripted, non-extension, non-watch message with
    /// priority != `later` joins a running turn (including a `Session` `next` steer, which drops a user turn
    /// from `Ws`/`Telegram` to `Session` so Full mode no longer auto-approves it).
    pub(crate) fn claim_on_arrive(
        active: &mut Option<Self>,
        next: &mut Option<Self>,
        running: bool,
        incoming: Self,
        priority: Option<MessagePriority>,
    ) {
        let joins_running = !matches!(incoming, Self::Extension | Self::Watch | Self::Unattended | Self::Internal) && priority != Some(MessagePriority::Later);
        if !running {
            *active = Some(incoming);
            *next = None;
        } else if joins_running {
            *active = Some(incoming);
        }
    }
    /// Matches TS `noteQueuedTurnOrigin` (+ person overriding queued extension turn): records who will own the
    /// next turn opened from the queue behind a running turn.
    pub(crate) fn note_queued(next: &mut Option<Self>, was_running: bool, incoming: Self) {
        if !was_running {
            return;
        }
        if next.is_none() || (incoming.is_user() && *next == Some(Self::Extension)) {
            *next = Some(incoming);
        }
    }
    /// Matches TS `turnOriginAfterTurn`: promotes the queued message's owner once the running turn ends.
    pub(crate) fn after_turn(active: &mut Option<Self>, next: &mut Option<Self>) {
        *active = next.take();
    }
}

/// Why a call in a watch turn is refused without a card: such a turn carries another chat's words, and a card there —
/// one tap on a phone, at a moment the user did not choose — is the shortest path from injected text to an action.
pub(crate) const UNATTENDED_REFUSAL: &str = "Refused without asking the user: PPM started this turn on its own to report news, so nothing that changes data or needs approval runs in it. Tell the user what you would do and let them ask for it.";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Run,
    Ask(String),
}

/// What Full mode inspects before auto-approving a card (`FullModeAction` in `assistant-full-mode.ts`).
pub(crate) struct FullModeAction<'a> {
    pub tool: &'a str,
    pub input: &'a Value,
    /// For a database write: the connection's id, checked against `db_write_connections`.
    pub connection_id: Option<i64>,
    /// The action reaches a folder PPM keeps private (`assistant-private-paths.ts`).
    pub touches_private: bool,
    /// The tool's own reason for asking even in Full mode (a protected setting, an install, etc.).
    pub always_ask: Option<&'a str>,
}

/// Reads the configured `db_write_connections` id set from Assistant settings.
pub(crate) fn db_write_connections(settings: &Value) -> HashSet<i64> {
    settings["db_write_connections"]
        .as_array()
        .map(|items| items.iter().filter_map(json_i64).collect())
        .unwrap_or_default()
}

fn json_i64(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        value
            .as_f64()
            .filter(|f| f.is_finite() && f.fract() == 0.0 && *f >= i64::MIN as f64 && *f <= i64::MAX as f64)
            .map(|f| f as i64)
    })
}

/// Why `action` asks even in Full mode, or None when it is not one of the hard limits.
/// Exact port of `hardLimitReason` (`src/services/assistant/assistant-full-mode.ts:79-103`),
/// strictly additive over tool-local `always_ask` reasons.
pub(crate) fn hard_limit(action: &FullModeAction<'_>, db_writable: &HashSet<i64>) -> Option<String> {
    if let Some(reason) = action.always_ask.filter(|r| !r.is_empty()) {
        return Some(reason.to_owned());
    }
    if action.touches_private {
        return Some("it reaches a folder PPM keeps private, whose contents could leave in an answer or on Telegram".into());
    }
    if action.tool == "git_sync" && action.input["action"] == "push" {
        return Some("a push sends commits off this machine".into());
    }
    if action.tool == "public_link_set" && action.input["enabled"] == true {
        return Some("it puts PPM on a public address".into());
    }
    if action.tool == "port_forward_start" && action.input["via"] != "tailscale" {
        return Some("it gives the port a public address".into());
    }
    if action.tool == "chat_answer_approval" {
        return Some("it answers another chat's card, whose action the user has not seen".into());
    }
    if action.tool == "db_query" {
        return if action.connection_id.is_some_and(|id| db_writable.contains(&id)) {
            None
        } else {
            Some("database writes ask unless the connection is listed as writable in Settings".into())
        };
    }
    // The writable list is kept by id: an edit could point a listed connection at another database
    // (a SQLite file, a URL with no saved password) and its writes would then go there unasked.
    if action.tool == "db_connection_save" && json_i64(&action.input["id"]).is_some_and(|id| db_writable.contains(&id)) {
        return Some("it changes a connection listed as writable without a card".into());
    }
    // An extension's command does whatever its extension does, posting included: the same as a
    // user MCP tool that may send, which asks too.
    if action.tool == "ui_run_command" && action.input["id"].as_str().is_some_and(|id| id.starts_with("ext:")) {
        return Some("an extension's command may send or publish".into());
    }
    None
}

#[derive(Default)]
struct State {
    per_turn: HashMap<String, usize>,
    recent: Vec<i64>,
}
#[derive(Clone, Default)]
pub(crate) struct FullMode(Arc<Mutex<State>>);

impl FullMode {
    /// Whether PPM may answer this card itself. The caller reads the switch and the turn per call, so a switch turned
    /// off takes effect at the next action. A `Run` is counted against the turn and the hour.
    pub(crate) fn verdict(
        &self,
        session: &str,
        full_mode_on: bool,
        origin: Option<TurnOrigin>,
        action: &FullModeAction<'_>,
        db_writable: &HashSet<i64>,
        now_ms: i64,
    ) -> Verdict {
        self.verdict_with(session, full_mode_on, origin, action, db_writable, now_ms, false)
    }

    /// `verdict`, with no limit on how many actions run without a card when `uncapped` (the user's
    /// `full_mode_uncapped` switch, off by default): the hard limits and the user-turn rule still ask.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn verdict_with(
        &self,
        session: &str,
        full_mode_on: bool,
        origin: Option<TurnOrigin>,
        action: &FullModeAction<'_>,
        db_writable: &HashSet<i64>,
        now_ms: i64,
        uncapped: bool,
    ) -> Verdict {
        if !full_mode_on {
            return Verdict::Ask("the Assistant is in Ask mode".into());
        }
        if !origin.is_some_and(TurnOrigin::is_user) {
            return Verdict::Ask("Full mode applies only to turns the user started".into());
        }
        if let Some(reason) = hard_limit(action, db_writable) {
            return Verdict::Ask(reason);
        }
        let mut state = self.0.lock().unwrap();
        state.recent.retain(|t| now_ms - t < HOUR_MS);
        let used = state.per_turn.get(session).copied().unwrap_or(0);
        if !uncapped && used >= PER_TURN {
            return Verdict::Ask(format!("{PER_TURN} actions already ran without a card in this turn"));
        }
        if !uncapped && state.recent.len() >= PER_HOUR {
            return Verdict::Ask(format!("{PER_HOUR} actions already ran without a card in the last hour"));
        }
        state.per_turn.insert(session.to_owned(), used + 1);
        state.recent.push(now_ms);
        Verdict::Run
    }
    /// The session's turn ended: its count starts again.
    pub(crate) fn turn_ended(&self, session: &str) {
        self.0.lock().unwrap().per_turn.remove(session);
    }
    /// Codex renamed a new session mid-turn: move its per-turn count so the turn cap cannot reset.
    pub(crate) fn migrated(&self, old: &str, new: &str) {
        if old == new {
            return;
        }
        let mut state = self.0.lock().unwrap();
        if let Some(carried) = state.per_turn.remove(old) {
            *state.per_turn.entry(new.to_owned()).or_insert(0) += carried;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn plain_action<'a>(tool: &'a str, input: &'a Value, always_ask: Option<&'a str>) -> FullModeAction<'a> {
        FullModeAction { tool, input, connection_id: None, touches_private: false, always_ask }
    }

    fn run(f: &FullMode, session: &str, now: i64) -> Verdict {
        let empty = json!({});
        let writable = HashSet::new();
        f.verdict(session, true, Some(TurnOrigin::Ws), &plain_action("project_update", &empty, None), &writable, now)
    }

    #[test]
    fn full_mode_answers_only_a_user_turn_with_no_hard_limit() {
        let f = FullMode::default();
        let empty = json!({});
        let writable = HashSet::new();
        let plain = plain_action("project_update", &empty, None);
        assert_eq!(f.verdict("s", false, Some(TurnOrigin::Ws), &plain, &writable, 0), Verdict::Ask("the Assistant is in Ask mode".into()));
        for origin in [None, Some(TurnOrigin::PpmUi), Some(TurnOrigin::Watch), Some(TurnOrigin::Session)] {
            assert_eq!(f.verdict("s", true, origin, &plain, &writable, 0), Verdict::Ask("Full mode applies only to turns the user started".into()), "{origin:?}");
        }
        assert_eq!(
            f.verdict("s", true, Some(TurnOrigin::Ws), &plain_action("settings_set", &empty, Some("it changes who can reach PPM")), &writable, 0),
            Verdict::Ask("it changes who can reach PPM".into())
        );
        assert_eq!(f.verdict("s", true, Some(TurnOrigin::Telegram), &plain, &writable, 0), Verdict::Run);
        assert_eq!(f.verdict("s", true, Some(TurnOrigin::Ws), &plain, &writable, 0), Verdict::Run);
    }

    #[test]
    fn every_ts_hard_limit_asks_in_full_mode() {
        let f = FullMode::default();
        let writable: HashSet<i64> = [7].into_iter().collect();
        let check = |session: &str, action: FullModeAction<'_>| f.verdict(session, true, Some(TurnOrigin::Ws), &action, &writable, 1_000);

        // 1. alwaysAsk (tool-local protected settings, installs, etc.)
        let empty = json!({});
        assert_eq!(
            check("h1", FullModeAction { tool: "settings_install", input: &empty, connection_id: None, touches_private: false, always_ask: Some("It downloads and runs a program on this machine") }),
            Verdict::Ask("It downloads and runs a program on this machine".into())
        );
        // 2. touchesPrivate
        assert_eq!(
            check("h2", FullModeAction { tool: "ui_read_tab", input: &empty, connection_id: None, touches_private: true, always_ask: None }),
            Verdict::Ask("it reaches a folder PPM keeps private, whose contents could leave in an answer or on Telegram".into())
        );
        // 3. git_sync push (asks) vs pull (runs)
        let push = json!({"action": "push"});
        let pull = json!({"action": "pull"});
        assert_eq!(check("h3", plain_action("git_sync", &push, None)), Verdict::Ask("a push sends commits off this machine".into()));
        assert_eq!(check("h3", plain_action("git_sync", &pull, None)), Verdict::Run);
        // 4. public_link_set enabled: true (asks) vs false (runs)
        let pub_on = json!({"enabled": true});
        let pub_off = json!({"enabled": false});
        assert_eq!(check("h4", plain_action("public_link_set", &pub_on, None)), Verdict::Ask("it puts PPM on a public address".into()));
        assert_eq!(check("h4", plain_action("public_link_set", &pub_off, None)), Verdict::Run);
        // 5. port_forward_start via != "tailscale" (asks) vs tailscale (runs)
        let fwd_cf = json!({"port": 3000, "via": "cloudflare"});
        let fwd_ts = json!({"port": 3000, "via": "tailscale"});
        assert_eq!(check("h5", plain_action("port_forward_start", &fwd_cf, None)), Verdict::Ask("it gives the port a public address".into()));
        assert_eq!(check("h5", plain_action("port_forward_start", &fwd_ts, None)), Verdict::Run);
        // 6. chat_answer_approval always asks
        let ans = json!({"requestId": "req-1", "approved": true});
        assert_eq!(check("h6", plain_action("chat_answer_approval", &ans, None)), Verdict::Ask("it answers another chat's card, whose action the user has not seen".into()));
        // 7. db_query asks unless connectionId is in db_write_connections
        let sql = json!({"connection": "app", "sql": "DELETE FROM t"});
        assert_eq!(
            check("h7", FullModeAction { tool: "db_query", input: &sql, connection_id: Some(9), touches_private: false, always_ask: None }),
            Verdict::Ask("database writes ask unless the connection is listed as writable in Settings".into())
        );
        assert_eq!(
            check("h7", FullModeAction { tool: "db_query", input: &sql, connection_id: None, touches_private: false, always_ask: None }),
            Verdict::Ask("database writes ask unless the connection is listed as writable in Settings".into())
        );
        assert_eq!(
            check("h7", FullModeAction { tool: "db_query", input: &sql, connection_id: Some(7), touches_private: false, always_ask: None }),
            Verdict::Run
        );
        // 8. db_connection_save editing a listed writable connection asks; editing another or creating runs
        let edit_listed = json!({"id": 7, "name": "app"});
        let edit_other = json!({"id": 8, "name": "other"});
        let create_new = json!({"name": "fresh"});
        assert_eq!(check("h8", plain_action("db_connection_save", &edit_listed, None)), Verdict::Ask("it changes a connection listed as writable without a card".into()));
        assert_eq!(check("h8", plain_action("db_connection_save", &edit_other, None)), Verdict::Run);
        assert_eq!(check("h8", plain_action("db_connection_save", &create_new, None)), Verdict::Run);
        // 9. ui_run_command ext:* asks; built-in runs
        let ext_cmd = json!({"id": "ext:slack.post"});
        let builtin_cmd = json!({"id": "settings.open"});
        assert_eq!(check("h9", plain_action("ui_run_command", &ext_cmd, None)), Verdict::Ask("an extension's command may send or publish".into()));
        assert_eq!(check("h9", plain_action("ui_run_command", &builtin_cmd, None)), Verdict::Run);
    }

    #[test]
    fn migrated_transfers_per_turn_count() {
        let f = FullMode::default();
        for _ in 0..PER_TURN {
            assert_eq!(run(&f, "old-id", 10), Verdict::Run);
        }
        f.migrated("old-id", "new-id");
        assert!(matches!(run(&f, "new-id", 10), Verdict::Ask(reason) if reason.starts_with("10 actions already ran")));
        f.turn_ended("new-id");
        assert_eq!(run(&f, "new-id", 10), Verdict::Run);
    }

    #[test]
    fn the_eleventh_action_of_a_turn_asks_and_a_new_turn_starts_again() {
        let f = FullMode::default();
        for _ in 0..PER_TURN {
            assert_eq!(run(&f, "s", 0), Verdict::Run);
        }
        assert!(matches!(run(&f, "s", 0), Verdict::Ask(reason) if reason.starts_with("10 actions already ran")));
        assert_eq!(run(&f, "other", 0), Verdict::Run, "another session has its own turn");
        f.turn_ended("s");
        assert_eq!(run(&f, "s", 0), Verdict::Run);
    }

    /// With the user's `full_mode_uncapped` switch on, the eleventh action of a turn and the thirty-first of an hour run
    /// too; a hard limit and a turn PPM started still ask.
    #[test]
    fn uncapped_full_mode_runs_past_the_turn_and_hour_counts_but_keeps_its_limits() {
        let f = FullMode::default();
        let empty = json!({});
        let writable = HashSet::new();
        let action = plain_action("project_update", &empty, None);
        for i in 0..(PER_HOUR + 5) {
            assert_eq!(f.verdict_with("s1", true, Some(TurnOrigin::Ws), &action, &writable, i as i64, true), Verdict::Run, "action {i}");
        }
        let asks = plain_action("settings_set", &empty, Some("it changes what an AI may do"));
        assert!(matches!(f.verdict_with("s1", true, Some(TurnOrigin::Ws), &asks, &writable, 0, true), Verdict::Ask(_)));
        assert!(matches!(f.verdict_with("s1", true, Some(TurnOrigin::Watch), &action, &writable, 0, true), Verdict::Ask(_)));
        assert!(matches!(f.verdict_with("s1", false, Some(TurnOrigin::Ws), &action, &writable, 0, true), Verdict::Ask(_)));
        // Off (the default), the same count asks.
        assert!(matches!(f.verdict("s1", true, Some(TurnOrigin::Ws), &action, &writable, 0), Verdict::Ask(_)));
    }

    #[test]
    fn the_thirty_first_action_in_an_hour_asks_and_the_hour_rolls() {
        let f = FullMode::default();
        for i in 0..PER_HOUR {
            let session = format!("s{i}");
            assert_eq!(run(&f, &session, i as i64), Verdict::Run);
        }
        assert!(matches!(run(&f, "fresh", 100), Verdict::Ask(reason) if reason.starts_with("30 actions already ran")));
        assert_eq!(run(&f, "fresh", HOUR_MS + 29), Verdict::Run, "the earliest ones are an hour old");
    }

    #[test]
    fn a_card_that_asks_is_not_counted() {
        let f = FullMode::default();
        let empty = json!({});
        let writable = HashSet::new();
        for _ in 0..50 {
            f.verdict("s", true, Some(TurnOrigin::Ws), &plain_action("settings_set", &empty, Some("always")), &writable, 0);
        }
        assert_eq!(run(&f, "s", 0), Verdict::Run);
    }

    #[test]
    fn a_message_says_who_started_its_turn() {
        assert_eq!(TurnOrigin::of_message(&json!({"_fromUserSocket":true})), TurnOrigin::Ws);
        assert_eq!(TurnOrigin::of_message(&json!({"_fromTelegram":true})), TurnOrigin::Telegram);
        assert_eq!(TurnOrigin::of_message(&json!({"_extension":"rest"})), TurnOrigin::Extension);
        assert_eq!(TurnOrigin::of_message(&json!({"_systemTurn":true})), TurnOrigin::PpmUi);
        assert_eq!(TurnOrigin::of_message(&json!({"_traceOrigin":"scheduler"})), TurnOrigin::PpmUi);
        assert!(!TurnOrigin::of_message(&json!({"_traceOrigin":"scheduler"})).is_user());
        assert_eq!(TurnOrigin::of_message(&json!({"_watchTurn":true})), TurnOrigin::Watch);
        assert_eq!(TurnOrigin::of_message(&json!({})), TurnOrigin::Session);
        assert_eq!(TurnOrigin::of_message(&json!({"_systemTurn":true,"_fromUserSocket":true})), TurnOrigin::Ws);
        assert_eq!((TurnOrigin::Ws.change_origin(), TurnOrigin::Telegram.change_origin(), TurnOrigin::PpmUi.change_origin(), TurnOrigin::Extension.change_origin()), ("ppm", "telegram", "ppm", "ppm"));
    }

    #[test]
    fn turn_origin_transitions_respect_later_and_user_takeover() {
        let mut active = None;
        let mut next = None;
        // Watch opens from idle.
        TurnOrigin::claim_on_arrive(&mut active, &mut next, false, TurnOrigin::Watch, None);
        assert_eq!(active, Some(TurnOrigin::Watch));
        // User's `later` message leaves running watch turn untouched and claims next turn.
        TurnOrigin::claim_on_arrive(&mut active, &mut next, true, TurnOrigin::Ws, Some(MessagePriority::Later));
        TurnOrigin::note_queued(&mut next, true, TurnOrigin::Ws);
        assert_eq!(active, Some(TurnOrigin::Watch));
        assert_eq!(next, Some(TurnOrigin::Ws));
        // When watch turn ends, queued Ws message owns the next turn.
        TurnOrigin::after_turn(&mut active, &mut next);
        assert_eq!(active, Some(TurnOrigin::Ws));
        assert_eq!(next, None);
        // Session `later` digest ask behind running user turn keeps user origin active.
        TurnOrigin::claim_on_arrive(&mut active, &mut next, true, TurnOrigin::Session, Some(MessagePriority::Later));
        TurnOrigin::note_queued(&mut next, true, TurnOrigin::Session);
        assert_eq!(active, Some(TurnOrigin::Ws));
        assert_eq!(next, Some(TurnOrigin::Session));
        // User typing `next` into a running Watch/Extension turn takes ownership immediately.
        active = Some(TurnOrigin::Extension);
        next = None;
        TurnOrigin::claim_on_arrive(&mut active, &mut next, true, TurnOrigin::Telegram, Some(MessagePriority::Next));
        assert_eq!(active, Some(TurnOrigin::Telegram));
        // Person queued behind an extension overrides queued extension ownership.
        next = None;
        TurnOrigin::note_queued(&mut next, true, TurnOrigin::Extension);
        assert_eq!(next, Some(TurnOrigin::Extension));
        TurnOrigin::note_queued(&mut next, true, TurnOrigin::Ws);
        assert_eq!(next, Some(TurnOrigin::Ws));
        // Non-scripted Session priority `next` joining a running Ws turn takes active ownership (TS chat-turn-origin.ts:49),
        // dropping the running turn out of Full mode's user-started scope while preserving any subsequent queued owner.
        active = Some(TurnOrigin::Ws);
        next = Some(TurnOrigin::Ws);
        TurnOrigin::claim_on_arrive(&mut active, &mut next, true, TurnOrigin::Session, Some(MessagePriority::Next));
        assert_eq!(active, Some(TurnOrigin::Session));
        assert_eq!(next, Some(TurnOrigin::Ws));
        let full = FullMode::default();
        let empty = json!({});
        let writable = HashSet::new();
        assert_eq!(
            full.verdict("s-steer", true, active, &plain_action("project_update", &empty, None), &writable, 1_000),
            Verdict::Ask("Full mode applies only to turns the user started".into())
        );
        // After the steered turn finishes, the queued Ws message regains ownership of the subsequent turn.
        TurnOrigin::after_turn(&mut active, &mut next);
        assert_eq!(active, Some(TurnOrigin::Ws));
        assert_eq!(next, None);
        // Extension priority `next` never takes over a running Ws turn.
        TurnOrigin::claim_on_arrive(&mut active, &mut next, true, TurnOrigin::Extension, Some(MessagePriority::Next));
        assert_eq!(active, Some(TurnOrigin::Ws));
    }

    #[test]
    fn message_priority_parsing_handles_explicit_and_legacy_send_now() {
        assert_eq!(MessagePriority::of_message(&json!({"priority":"now"})), Some(MessagePriority::Now));
        assert_eq!(MessagePriority::of_message(&json!({"priority":"next"})), Some(MessagePriority::Next));
        assert_eq!(MessagePriority::of_message(&json!({"priority":"later"})), Some(MessagePriority::Later));
        assert_eq!(MessagePriority::of_message(&json!({"queued":true,"sendNow":true})), Some(MessagePriority::Now));
        assert_eq!(MessagePriority::of_message(&json!({"queued":true,"sendNow":false})), None);
        assert_eq!(MessagePriority::of_message(&json!({})), None);
    }
}
