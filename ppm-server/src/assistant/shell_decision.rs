//! Per-call shell/tool permission decisions, outbound action denylist, and Codex Assistant
//! turn/approval policies for the PPM Assistant.
//! Port of `assistant-outbound-action.ts`, `assistant-shell-decision.ts`,
//! `codex-permission-map.ts`, and `codex-assistant-command-unwrap.ts` (pin `b22b8718`).
use super::{
    private_paths::{private_roots, Places},
    readonly_shell::{
        classify_bash_command,
        powershell::{classify_powershell_command, shared_powershell_helper, PsParser},
        ShellVerdict,
    },
    tool_policy::{
        assistant_tool_decision, assistant_tool_touches_private, InstallRoot, PolicyContext,
        ToolDecision,
    },
};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::LazyLock,
};

/// Longer than this is not scanned: the command asks instead.
pub(crate) const OUTBOUND_SCAN_MAX_CHARS: usize = 32_000;

struct OutboundRule {
    lead: Regex,
    tail: Option<Regex>,
    what: &'static str,
}

static OUTBOUND_RULES: LazyLock<Vec<OutboundRule>> = LazyLock::new(|| {
    let method = r#"['"]?([Pp][Oo][Ss][Tt]|[Pp][Uu][Tt]|[Pp][Aa][Tt][Cc][Hh]|[Dd][Ee][Ll][Ee][Tt][Ee])\b"#;
    let re = |pat: &str| Regex::new(pat).expect("valid outbound regex");
    vec![
        OutboundRule { lead: re(r"(?i)\bgit\b"), tail: Some(re(r"(?i) push\b")), what: "a git push" },
        OutboundRule { lead: re(r"(?i)\bgit send-email\b"), tail: None, what: "an email" },
        OutboundRule {
            lead: re(r"(?i)\bgh (pr|issue) (create|comment|review|merge|close|reopen|edit|ready|lock|unlock|delete|transfer|develop)\b"),
            tail: None,
            what: "a GitHub pull request or issue change",
        },
        OutboundRule {
            lead: re(r"(?i)\bgh (release|gist|repo|secret|variable|label|workflow|run|cache|ruleset|project) (create|upload|edit|delete|set|run|rerun|cancel|enable|disable|fork|rename|archive|sync|close|copy|item-add|item-edit|item-delete)\b"),
            tail: None,
            what: "a GitHub change",
        },
        OutboundRule {
            lead: re(r"(?i)\bgh api\b"),
            tail: Some(re(&format!(r" (-X|--method)[ =]?{method}| (-f|-F|--field|--raw-field|--input)[ =]"))),
            what: "a GitHub API write",
        },
        OutboundRule {
            lead: re(r"(?i)\b(npm|pnpm|yarn|bun) publish\b|\bcargo publish\b|\btwine upload\b|\bgem push\b|\bdotnet nuget push\b|\bdocker (image )?push\b|\bvsce publish\b"),
            tail: None,
            what: "a publish",
        },
        OutboundRule {
            lead: re(r"(?i)\bcurl\b"),
            tail: Some(re(&format!(r" -[A-Za-z]*X[ =]?{method}| --request[ =]?{method}| -[A-Za-z]*[dFT]| --(data|form|upload-file|json)\b"))),
            what: "an HTTP upload",
        },
        OutboundRule {
            lead: re(r"(?i)\b(invoke-webrequest|invoke-restmethod|iwr|irm)\b"),
            tail: Some(re(r#"(?i)-method ['"]?(post|put|patch|delete)\b|-body\b|-infile\b"#)),
            what: "an HTTP upload",
        },
        OutboundRule {
            lead: re(r"(?i)\bwget\b"),
            tail: Some(re(r"(?i)--(post-data|post-file|method)")),
            what: "an HTTP upload",
        },
        OutboundRule {
            lead: re(r"(?i)(^|[\s(])(ssh|scp|sftp|rsync) "),
            tail: None,
            what: "a remote login or copy",
        },
        OutboundRule {
            lead: re(r"(?i)\b(sendmail|send-mailmessage)\b|(^|[\s(])mail "),
            tail: None,
            what: "an email",
        },
    ]
});

/// What a command sends out, or `None` when its text names nothing on the list.
pub(crate) fn command_sends_out(command: &str) -> Option<&'static str> {
    if command.encode_utf16().count() > OUTBOUND_SCAN_MAX_CHARS {
        return Some("a command too long for PPM to check");
    }
    static SPACE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ \t]+").unwrap());
    for part in command.split([';', '&', '|', '\r', '\n']) {
        let collapsed = SPACE_RE.replace_all(part, " ");
        let text = collapsed.trim();
        if text.is_empty() {
            continue;
        }
        for rule in OUTBOUND_RULES.iter() {
            if let Some(m) = rule.lead.find(text) {
                let tail_ok = match &rule.tail {
                    None => true,
                    Some(tail) => tail.is_match(&text[m.end()..]),
                };
                if tail_ok {
                    return Some(rule.what);
                }
            }
        }
    }
    None
}

const READ_VERBS: &[&str] = &[
    "get", "list", "search", "read", "fetch", "find", "describe", "view", "show", "lookup",
    "status", "whoami", "count", "browse",
];

/// Whether a user MCP server's tool, by its bare name, reads by verb prefix (`list_channels`, `get-issue`, `searchMessages`).
pub(crate) fn mcp_tool_name_reads(bare: &str) -> bool {
    let mut end = bare.len();
    let mut prev_lower = false;
    for (idx, ch) in bare.char_indices() {
        if matches!(ch, '_' | '-' | '.') || (prev_lower && ch.is_ascii_uppercase()) {
            end = idx;
            break;
        }
        prev_lower = ch.is_ascii_lowercase();
    }
    let first = bare[..end].to_ascii_lowercase();
    READ_VERBS.contains(&first.as_str())
}

/// For a Claude tool name of a user MCP server (`mcp__<server>__<tool>`): why it asks while the
/// Assistant acts on its own, or `None` when it may run.
pub(crate) fn mcp_tool_sends_out(tool_name: &str) -> Option<&'static str> {
    let rest = tool_name.strip_prefix("mcp__")?;
    let sep = rest.find("__")?;
    if sep == 0 {
        return None;
    }
    let bare = &rest[sep + 2..];
    if bare.is_empty() {
        return None;
    }
    if mcp_tool_name_reads(bare) {
        None
    } else {
        Some("a tool of your own MCP server that may post or send")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShellKind {
    Bash,
    PowerShell,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PolicySwitches {
    pub auto_readonly_commands: bool,
    pub act_on_own: bool,
    pub full_mode: bool,
}

impl PolicySwitches {
    pub(crate) fn from_settings(settings: &Value) -> Self {
        let full_mode = settings["permission_mode"] == "full";
        let auto_readonly_commands = settings["auto_readonly_commands"] != false;
        let act_on_own = settings["act_on_own"] == true || full_mode;
        Self { auto_readonly_commands, act_on_own, full_mode }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AssistantDecision {
    AllowPolicy,
    AllowReadonly(String),
    AllowActOnOwn(String),
    Ask(String),
}

fn fold(text: &str) -> String {
    static SLASH_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\\/]+").unwrap());
    SLASH_RE.replace_all(&text.to_lowercase(), "/").into_owned()
}

/// Whether a command's text names a private root (used as a guard under `act_on_own`).
/// Exact port of `assistant-shell-decision.ts:commandMentionsPrivateRoot`.
pub(crate) fn command_mentions_private_root(command: &str, places: &Places) -> bool {
    static DOTDOT_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(^|[^.])\.\.([/\s'"`;|&)]|$)"#).unwrap());
    static PPM_DB_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\bppm(\.[a-z0-9_-]+)?\.db\b").unwrap());
    let text = fold(command).replace("/dev/null", "");
    if DOTDOT_RE.is_match(&text) || PPM_DB_RE.is_match(&text) {
        return true;
    }
    for root in private_roots(places) {
        let root_str = root.to_string_lossy();
        if text.contains(&fold(&root_str)) {
            return true;
        }
        if let Ok(rel) = root.strip_prefix(&places.home) {
            let rel_str = rel.to_string_lossy();
            if !rel_str.is_empty() && !rel_str.starts_with("..") && !rel.is_absolute() && text.contains(&fold(&rel_str)) {
                return true;
            }
        }
    }
    false
}

/// The PowerShell parser live decisions use: the process-wide helper (`powershell/helper.rs`).
/// It blocks for up to ~1.5 s, so async callers run a decision on the blocking pool.
pub(crate) fn live_powershell_parser() -> &'static dyn PsParser {
    shared_powershell_helper()
}

/// Verdict for one shell script. Never passes a working directory (`cwd: None`), because the
/// Assistant's shell cwd starts inside the private PPM dir and a prior `cd` moves it unseen.
pub(crate) fn judge_shell_script(shell: ShellKind, script: &str, ctx: &PolicyContext) -> ShellVerdict {
    judge_shell_script_with(shell, script, ctx, live_powershell_parser(), true)
}

/// `judge_shell_script` with the PowerShell parser given (a recording in tests). A PowerShell
/// script is parsed by PowerShell's own parser and judged on that tree; anything the judge cannot
/// show only reads, the parser failing included, asks. `env_given`: `ctx.places.env` is the
/// environment the command runs with (a Claude call), not merely the server's (a Codex approval,
/// where TypeScript passes none and a `$env:` path in PowerShell therefore asks).
pub(crate) fn judge_shell_script_with(
    shell: ShellKind,
    script: &str,
    ctx: &PolicyContext,
    powershell: &dyn PsParser,
    env_given: bool,
) -> ShellVerdict {
    let mut no_cwd = ctx.clone();
    no_cwd.cwd = None;
    match shell {
        ShellKind::Bash => classify_bash_command(script, &no_cwd),
        ShellKind::PowerShell => classify_powershell_command(script, &no_cwd, powershell, env_given),
    }
}

fn claude_shell_kind(tool_name: &str) -> Option<ShellKind> {
    if tool_name == "Bash" {
        Some(ShellKind::Bash)
    } else if tool_name == "PowerShell" {
        Some(ShellKind::PowerShell)
    } else {
        None
    }
}

fn is_path_tool(tool_name: &str) -> bool {
    matches!(tool_name, "Read" | "Glob" | "Grep" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit")
}

/// The decision for one Claude tool call in an Assistant session.
/// Exact port of `assistant-shell-decision.ts:assistantClaudeDecision`. Blocks while a PowerShell
/// script is parsed: async callers run it on the blocking pool.
pub(crate) fn assistant_claude_decision(
    tool_name: &str,
    input: &Value,
    ctx: &PolicyContext,
    switches: PolicySwitches,
    user_started: bool,
) -> AssistantDecision {
    assistant_claude_decision_with(tool_name, input, ctx, switches, user_started, live_powershell_parser())
}

/// `assistant_claude_decision` with the PowerShell parser given.
pub(crate) fn assistant_claude_decision_with(
    tool_name: &str,
    input: &Value,
    ctx: &PolicyContext,
    switches: PolicySwitches,
    user_started: bool,
    powershell: &dyn PsParser,
) -> AssistantDecision {
    if assistant_tool_decision(tool_name, input, ctx) == ToolDecision::Allow {
        return AssistantDecision::AllowPolicy;
    }
    let shell = claude_shell_kind(tool_name);
    let command = input.get("command").and_then(Value::as_str);

    let mut reason = if shell.is_some() {
        "read-only commands run unasked only while that setting is on".to_owned()
    } else {
        "outside what the Assistant may do unasked".to_owned()
    };

    if let Some(shell_kind) = shell {
        if switches.auto_readonly_commands {
            if input.get("run_in_background").and_then(Value::as_bool) == Some(true) {
                reason = "it runs in the background".into();
            } else if input.get("dangerouslyDisableSandbox").and_then(Value::as_bool) == Some(true) {
                reason = "it asks to run outside the sandbox".into();
            } else if let Some(cmd) = command {
                match judge_shell_script_with(shell_kind, cmd, ctx, powershell, true) {
                    ShellVerdict::Readonly(why) => return AssistantDecision::AllowReadonly(why),
                    ShellVerdict::Ask(why) => reason = why,
                }
            } else {
                reason = "it names no command".into();
            }
        }
    }

    if !switches.act_on_own {
        return AssistantDecision::Ask(reason);
    }
    if !user_started {
        return AssistantDecision::Ask(format!(
            "{reason}; acting on its own applies only to turns the user started"
        ));
    }
    if shell.is_some()
        && command.is_none_or(|cmd| command_mentions_private_root(cmd, &ctx.places))
    {
        return AssistantDecision::Ask("the command names a private folder".into());
    }
    let sends_out = match (shell, command) {
        (Some(_), Some(cmd)) => command_sends_out(cmd),
        _ => mcp_tool_sends_out(tool_name),
    };
    if let Some(what) = sends_out {
        return AssistantDecision::Ask(format!("{what} still needs the user"));
    }
    if is_path_tool(tool_name) && assistant_tool_touches_private(tool_name, input, ctx) {
        return AssistantDecision::Ask("it reaches a private folder".into());
    }
    AssistantDecision::AllowActOnOwn("the user lets the Assistant act on its own".into())
}

// ---- Codex Assistant turn policy & command approval unwrapping ----

/// Approval and sandbox policy sent with every Codex Assistant `turn/start`.
/// Exact port of `codex-permission-map.ts:assistantTurnPolicy`.
pub(crate) fn assistant_turn_policy(writable_roots: Option<&[PathBuf]>) -> (&'static str, Value) {
    if let Some(roots) = writable_roots {
        if !roots.is_empty() {
            let list: Vec<String> = roots.iter().map(|p| p.to_string_lossy().into_owned()).collect();
            return (
                "on-request",
                json!({ "type": "workspaceWrite", "writableRoots": list, "networkAccess": false }),
            );
        }
    }
    ("untrusted", json!({ "type": "readOnly" }))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UnwrappedCommand {
    pub shell: ShellKind,
    pub script: String,
}

fn is_bash_exe(s: &str) -> bool {
    matches!(s, "bash" | "/bin/bash" | "/usr/bin/bash")
}

fn is_bash_flag(s: &str) -> bool {
    matches!(s, "-lc" | "-c")
}

fn is_powershell_exe(path: &str) -> bool {
    let name = path.split(['/', '\\']).rfind(|p| !p.is_empty()).unwrap_or("");
    matches!(
        name.to_ascii_lowercase().as_str(),
        "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe"
    )
}

fn is_powershell_flag(s: &str) -> bool {
    matches!(s.to_ascii_lowercase().as_str(), "-noprofile" | "-noninteractive" | "-nologo")
}

/// Exactly one POSIX shell word: single-quoted pieces joined by `\'`, or a bare safe word.
/// Exact port of `codex-assistant-command-unwrap.ts:decodePosixWord`.
pub(crate) fn decode_posix_word(text: &str) -> Option<String> {
    static BARE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_@%+=:,./-]+$").unwrap());
    static SQ_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^'[^']*'(?:\\''[^']*')*$").unwrap());
    if BARE_RE.is_match(text) {
        return Some(text.to_owned());
    }
    if !SQ_RE.is_match(text) {
        return None;
    }
    Some(text[1..text.len() - 1].replace("'\\''", "'"))
}

fn decode_powershell_rest(text: &str) -> Option<String> {
    if !text.contains('"') {
        return Some(text.to_owned());
    }
    if text.len() >= 2 && text.starts_with('"') && text.ends_with('"') {
        let inner = &text[1..text.len() - 1];
        if !inner.contains('"') && !inner.contains('\\') {
            return Some(inner.to_owned());
        }
    }
    None
}

pub(crate) fn codex_shell_tool_name(raw_command: &Value) -> &'static str {
    let raw = if let Some(arr) = raw_command.as_array() {
        arr.iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        raw_command.as_str().unwrap_or("").to_owned()
    };
    let lower = raw.to_ascii_lowercase();
    if lower.contains("powershell") || lower.contains("pwsh") {
        "PowerShell"
    } else {
        "Bash"
    }
}

pub(crate) fn unwrap_codex_command(command: &Value) -> Option<UnwrappedCommand> {
    if let Some(arr) = command.as_array() {
        let argv: Option<Vec<&str>> = arr.iter().map(Value::as_str).collect();
        let argv = argv?;
        if argv.len() == 3 && is_bash_exe(argv[0]) && is_bash_flag(argv[1]) {
            return Some(UnwrappedCommand { shell: ShellKind::Bash, script: argv[2].to_owned() });
        }
        if argv.len() >= 3 && is_powershell_exe(argv[0]) {
            let flags = &argv[1..argv.len() - 2];
            if flags.iter().all(|f| is_powershell_flag(f))
                && argv[argv.len() - 2].eq_ignore_ascii_case("-command")
            {
                return Some(UnwrappedCommand {
                    shell: ShellKind::PowerShell,
                    script: argv[argv.len() - 1].to_owned(),
                });
            }
        }
        return None;
    }
    let text = command.as_str()?;
    static BASH_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)^(\S+) (-lc|-c) (.+)$").unwrap());
    if let Some(caps) = BASH_RE.captures(text) {
        if is_bash_exe(&caps[1]) && is_bash_flag(&caps[2]) {
            let script = decode_posix_word(&caps[3])?;
            return Some(UnwrappedCommand { shell: ShellKind::Bash, script });
        }
    }
    static PS_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?is)^(?:"([^"]+)"|([^\s"]+))((?: -[A-Za-z]+)*?) -command (.+)$"#).unwrap());
    if let Some(caps) = PS_RE.captures(text) {
        let exe = caps.get(1).or_else(|| caps.get(2)).map(|m| m.as_str()).unwrap_or("");
        if !is_powershell_exe(exe) {
            return None;
        }
        let flags_str = caps.get(3).map(|m| m.as_str()).unwrap_or("");
        if !flags_str.split(' ').filter(|s| !s.is_empty()).all(is_powershell_flag) {
            return None;
        }
        let script = decode_powershell_rest(&caps[4])?;
        return Some(UnwrappedCommand { shell: ShellKind::PowerShell, script });
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CodexApprovalAnswer {
    Accept { reason: String, item_id: Option<String> },
    Decline { reason: String },
    Card { reason: String },
}

/// What a PPM Assistant session does with one Codex approval request before showing any card.
/// Exact port of `codex-assistant-command-unwrap.ts:codexAssistantApprovalAnswer`.
pub(crate) fn codex_assistant_approval_answer(
    method: &str,
    params: &Value,
    switches: PolicySwitches,
    user_started: bool,
    project_roots: Vec<PathBuf>,
    places: Places,
    granted_files: Vec<PathBuf>,
) -> CodexApprovalAnswer {
    codex_assistant_approval_answer_in(
        method,
        params,
        switches,
        user_started,
        project_roots,
        places,
        InstallRoot::Discover,
        granted_files,
        live_powershell_parser(),
    )
}

/// `codex_assistant_approval_answer` with the install root and the PowerShell parser given.
#[allow(clippy::too_many_arguments)]
pub(crate) fn codex_assistant_approval_answer_in(
    method: &str,
    params: &Value,
    switches: PolicySwitches,
    user_started: bool,
    project_roots: Vec<PathBuf>,
    places: Places,
    install_root: InstallRoot,
    granted_files: Vec<PathBuf>,
    powershell: &dyn PsParser,
) -> CodexApprovalAnswer {
    if matches!(method, "item/fileChange/requestApproval" | "applyPatchApproval") {
        return if switches.act_on_own && user_started {
            CodexApprovalAnswer::Card { reason: "the user lets the Assistant act on its own".into() }
        } else {
            CodexApprovalAnswer::Decline { reason: "file edits are off for the PPM Assistant".into() }
        };
    }
    if !matches!(method, "item/commandExecution/requestApproval" | "execCommandApproval") {
        return CodexApprovalAnswer::Card { reason: "not a command".into() };
    }
    let kind_ok = params.get("kind").is_none_or(|v| v.is_null() || v == "command");
    let has_network = params.get("networkApprovalContext").is_some_and(|v| !v.is_null());
    let has_extra = params.get("additionalPermissions").is_some_and(|v| !v.is_null());
    if !kind_ok || has_network || has_extra {
        return CodexApprovalAnswer::Card {
            reason: "the request asks for more than running a command".into(),
        };
    }
    if !switches.auto_readonly_commands {
        return CodexApprovalAnswer::Card {
            reason: "read-only commands ask while that setting is off".into(),
        };
    }
    let Some(unwrapped) = unwrap_codex_command(&params["command"]) else {
        return CodexApprovalAnswer::Card {
            reason: "the command is not wrapped in a shell PPM recognises".into(),
        };
    };
    let ctx = PolicyContext { granted_files, cwd: None, project_roots, places, install_root, platform: None };
    match judge_shell_script_with(unwrapped.shell, &unwrapped.script, &ctx, powershell, false) {
        ShellVerdict::Readonly(reason) => {
            let item_id = params
                .get("itemId")
                .or_else(|| params.get("callId"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            CodexApprovalAnswer::Accept { reason, item_id }
        }
        ShellVerdict::Ask(reason) => CodexApprovalAnswer::Card { reason },
    }
}

fn parse_cli_context(v: &Value) -> PolicyContext {
    let home = PathBuf::from(v["home"].as_str().unwrap_or("/"));
    let ppm_dir = v["ppmDir"]
        .as_str()
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".ppm"));
    let backups = v["backups"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_else(|| vec![home.join(".ppm-backups")]);
    let mut env = std::collections::HashMap::new();
    if let Some(obj) = v["env"].as_object() {
        for (k, val) in obj {
            if let Some(s) = val.as_str() {
                env.insert(k.clone(), s.to_owned());
            }
        }
    }
    let project_roots = v["projectRoots"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default();
    let cwd = v["cwd"].as_str().filter(|s| !s.is_empty()).map(PathBuf::from);
    let install_root = match v.as_object().and_then(|o| o.get("installRoot")) {
        None => InstallRoot::Discover,
        Some(Value::Null) => InstallRoot::None,
        Some(Value::String(s)) if !s.is_empty() => InstallRoot::Path(PathBuf::from(s)),
        Some(_) => InstallRoot::None,
    };
    let platform = v["platform"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    PolicyContext { granted_files: Vec::new(),
        cwd,
        project_roots,
        places: Places { home, ppm_dir, backups, env },
        install_root,
        platform,
    }
}

fn parse_cli_switches(v: &Value) -> PolicySwitches {
    let full_mode = v["fullMode"].as_bool().unwrap_or(false);
    let auto_readonly_commands = v["autoReadonlyCommands"].as_bool().unwrap_or(true);
    let act_on_own = v["actOnOwn"].as_bool().unwrap_or(false) || full_mode;
    PolicySwitches { auto_readonly_commands, act_on_own, full_mode }
}

/// Classifier-only CLI harness (`ppm-server __judge_shell__`) used by paired contract tests to
/// compare every pinned Bash/PowerShell corpus case against TS without executing any command.
pub(crate) fn run_judge_shell_cli() -> std::io::Result<()> {
    use std::io::{BufRead, Write};
    let stdin = std::io::stdin();
    let mut stdout = std::io::BufWriter::new(std::io::stdout());
    for line in stdin.lock().lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = serde_json::from_str(trimmed)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let ctx = parse_cli_context(&req["ctx"]);
        let resp = match req["op"].as_str().unwrap_or("bash") {
            "bash" => {
                let cmd = req["command"].as_str().unwrap_or("");
                match classify_bash_command(cmd, &ctx) {
                    ShellVerdict::Readonly(reason) => json!({ "verdict": "readonly", "reason": reason }),
                    ShellVerdict::Ask(reason) => json!({ "verdict": "ask", "reason": reason }),
                }
            }
            "shell" => {
                let shell = match req["shell"].as_str() {
                    Some("powershell") => ShellKind::PowerShell,
                    _ => ShellKind::Bash,
                };
                let script = req["script"].as_str().unwrap_or("");
                match judge_shell_script(shell, script, &ctx) {
                    ShellVerdict::Readonly(reason) => json!({ "verdict": "readonly", "reason": reason }),
                    ShellVerdict::Ask(reason) => json!({ "verdict": "ask", "reason": reason }),
                }
            }
            "claude" => {
                let tool = req["tool"].as_str().unwrap_or("");
                let switches = parse_cli_switches(&req["switches"]);
                let user_started = req["userStarted"].as_bool().unwrap_or(true);
                match assistant_claude_decision(tool, &req["input"], &ctx, switches, user_started) {
                    AssistantDecision::AllowPolicy => json!({ "decision": "allow", "via": "policy", "reason": "policy" }),
                    AssistantDecision::AllowReadonly(reason) => json!({ "decision": "allow", "via": "readonly", "reason": reason }),
                    AssistantDecision::AllowActOnOwn(reason) => json!({ "decision": "allow", "via": "act_on_own", "reason": reason }),
                    AssistantDecision::Ask(reason) => json!({ "decision": "ask", "via": null, "reason": reason }),
                }
            }
            "codex" => {
                let method = req["method"].as_str().unwrap_or("item/commandExecution/requestApproval");
                let switches = parse_cli_switches(&req["switches"]);
                let user_started = req["userStarted"].as_bool().unwrap_or(true);
                match codex_assistant_approval_answer_in(
                    method,
                    &req["params"],
                    switches,
                    user_started,
                    ctx.project_roots,
                    ctx.places,
                    ctx.install_root, ctx.granted_files,
                    live_powershell_parser(),
                ) {
                    CodexApprovalAnswer::Accept { reason, .. } => json!({ "answer": "accept", "reason": reason }),
                    CodexApprovalAnswer::Decline { reason } => json!({ "answer": "decline", "reason": reason }),
                    CodexApprovalAnswer::Card { reason } => json!({ "answer": "card", "reason": reason }),
                }
            }
            // A tree PowerShell's parser recorded (`{ok, count, ast}` or `{ok:false, error}`), judged
            // with no parser run, so a paired contract can compare verdicts on any host.
            "ps_ast" => {
                let reply = crate::assistant::readonly_shell::powershell::PsParseReply::from_message(&req["reply"], "");
                match crate::assistant::readonly_shell::powershell::judge_powershell_ast(&reply, &ctx, true) {
                    ShellVerdict::Readonly(reason) => json!({ "verdict": "readonly", "reason": reason }),
                    ShellVerdict::Ask(reason) => json!({ "verdict": "ask", "reason": reason }),
                }
            }
            other => json!({ "error": format!("unknown op: {other}") }),
        };
        writeln!(stdout, "{resp}")?;
    }
    stdout.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::HashMap, path::Path};

    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf, PolicyContext) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let home = root.join("home");
        let proj = home.join("work/app");
        std::fs::create_dir_all(proj.join(".git")).unwrap();
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::create_dir_all(home.join(".ppm")).unwrap();
        std::fs::write(proj.join("a.txt"), "hello\n").unwrap();
        std::fs::write(home.join(".ssh/id_rsa"), "secret\n").unwrap();
        let places = Places {
            home: home.clone(),
            ppm_dir: home.join(".ppm"),
            backups: vec![home.join(".ppm-backups")],
            env: HashMap::new(),
        };
        let ctx = PolicyContext { granted_files: Vec::new(),
            cwd: Some(home.join(".ppm/assistant")),
            project_roots: vec![proj.clone()],
            places,
            install_root: InstallRoot::None,
            platform: None,
        };
        (tmp, home, proj, ctx)
    }

    #[test]
    fn readonly_bash_allows_safe_reads_and_blocks_private_writes_and_syntax() {
        let (_tmp, home, proj, mut ctx) = setup();
        ctx.platform = Some("linux".into());
        let ro = PolicySwitches { auto_readonly_commands: true, act_on_own: false, full_mode: false };
        let off = PolicySwitches { auto_readonly_commands: false, act_on_own: false, full_mode: false };
        let p = proj.display();
        assert!(matches!(
            assistant_claude_decision("Bash", &json!({"command": format!("ls -la {p}")}), &ctx, ro, true),
            AssistantDecision::AllowReadonly(_)
        ));
        assert!(matches!(
            assistant_claude_decision("Bash", &json!({"command": format!("cat {p}/a.txt | wc -l")}), &ctx, ro, true),
            AssistantDecision::AllowReadonly(_)
        ));
        assert!(matches!(
            assistant_claude_decision("Bash", &json!({"command": format!("git -C {p} status --short")}), &ctx, ro, true),
            AssistantDecision::AllowReadonly(_)
        ));
        assert!(matches!(
            assistant_claude_decision("Bash", &json!({"command": format!("sqlite3 -readonly {p}/data.sqlite \"SELECT 1\"")}), &ctx, ro, true),
            AssistantDecision::AllowReadonly(_)
        ));
        assert!(matches!(
            assistant_claude_decision("Bash", &json!({"command": "ps -eo pid,comm,rss"}), &ctx, ro, true),
            AssistantDecision::AllowReadonly(_)
        ));
        // On darwin, BSD `ps -e` dumps process environments so it must ask while `ps -A -o` / `ps -Ao` is readonly.
        let mut darwin_ctx = ctx.clone();
        darwin_ctx.platform = Some("darwin".into());
        assert!(matches!(
            assistant_claude_decision("Bash", &json!({"command": "ps -eo pid,comm,rss"}), &darwin_ctx, ro, true),
            AssistantDecision::Ask(_)
        ));
        assert!(matches!(
            assistant_claude_decision("Bash", &json!({"command": "ps -Ao pid,comm,rss"}), &darwin_ctx, ro, true),
            AssistantDecision::AllowReadonly(_)
        ));
        assert!(matches!(
            assistant_claude_decision("Bash", &json!({"command": "ps -A -o pid,comm,rss"}), &darwin_ctx, ro, true),
            AssistantDecision::AllowReadonly(_)
        ));
        // Off switch asks immediately
        assert!(matches!(
            assistant_claude_decision("Bash", &json!({"command": format!("git -C {p} status")}), &ctx, off, true),
            AssistantDecision::Ask(_)
        ));
        // Unsafe commands ask even when readonly is ON
        for bad in [
            "ls".to_owned(), // no path -> cwd is None
            format!("git -C {p} push"),
            format!("git -C {p} -c core.pager=cat status"),
            format!("cat {}/.ssh/id_rsa", home.display()),
            format!("sqlite3 -readonly {}/.ppm/ppm.db \"SELECT 1\"", home.display()),
            format!("sqlite3 {p}/data.sqlite \"SELECT 1\""), // missing -readonly
            format!("sqlite3 -readonly {p}/data.sqlite \"SELECT readfile('/etc/passwd')\""),
            format!("ls {p}; touch {p}/x"),
            "echo $(id)".to_owned(),
            format!("cat {p}/a.txt > {p}/out.txt"),
            "ps aux".to_owned(),
        ] {
            assert!(
                matches!(assistant_claude_decision("Bash", &json!({"command": bad}), &ctx, ro, true), AssistantDecision::Ask(_)),
                "expected Ask for: {bad}"
            );
        }
        // Background or dangerouslyDisableSandbox never auto-allowed via readonly
        assert!(matches!(
            assistant_claude_decision("Bash", &json!({"command": format!("ls {p}"), "run_in_background": true}), &ctx, ro, true),
            AssistantDecision::Ask(_)
        ));
        assert!(matches!(
            assistant_claude_decision("Bash", &json!({"command": format!("ls {p}"), "dangerouslyDisableSandbox": true}), &ctx, ro, true),
            AssistantDecision::Ask(_)
        ));
    }

    #[test]
    fn act_on_own_allows_user_turns_but_guards_private_outbound_and_unattended() {
        let (_tmp, home, proj, ctx) = setup();
        let full = PolicySwitches { auto_readonly_commands: true, act_on_own: true, full_mode: true };
        let p = proj.display();
        // User-started non-readonly bash & edit inside project -> AllowActOnOwn
        assert!(matches!(
            assistant_claude_decision("Bash", &json!({"command": format!("touch {p}/ok.txt")}), &ctx, full, true),
            AssistantDecision::AllowActOnOwn(_)
        ));
        assert!(matches!(
            assistant_claude_decision("Edit", &json!({"file_path": format!("{p}/a.txt")}), &ctx, full, true),
            AssistantDecision::AllowActOnOwn(_)
        ));
        // Non-user turn (watch/system) -> Ask!
        assert!(matches!(
            assistant_claude_decision("Bash", &json!({"command": format!("touch {p}/ok.txt")}), &ctx, full, false),
            AssistantDecision::Ask(_)
        ));
        // Private root in command or file path -> Ask!
        assert!(matches!(
            assistant_claude_decision("Bash", &json!({"command": "cat ~/.ssh/id_rsa"}), &ctx, full, true),
            AssistantDecision::Ask(_)
        ));
        assert!(matches!(
            assistant_claude_decision("Bash", &json!({"command": "cat ../ppm.db"}), &ctx, full, true),
            AssistantDecision::Ask(_)
        ));
        assert!(matches!(
            assistant_claude_decision("Edit", &json!({"file_path": format!("{}/.ssh/id_rsa", home.display())}), &ctx, full, true),
            AssistantDecision::Ask(_)
        ));
        // Outbound commands & non-read user MCP tools -> Ask!
        assert!(matches!(
            assistant_claude_decision("Bash", &json!({"command": format!("git -C {p} push origin main")}), &ctx, full, true),
            AssistantDecision::Ask(_)
        ));
        assert!(matches!(
            assistant_claude_decision("Bash", &json!({"command": "curl -X POST https://example.com"}), &ctx, full, true),
            AssistantDecision::Ask(_)
        ));
        assert!(matches!(
            assistant_claude_decision("mcp__slack__post_message", &json!({}), &ctx, full, true),
            AssistantDecision::Ask(_)
        ));
        assert!(matches!(
            assistant_claude_decision("mcp__slack__listChannels", &json!({}), &ctx, full, true),
            AssistantDecision::AllowActOnOwn(_)
        ));
    }

    #[test]
    fn codex_unwrap_and_approval_answer_match_ts() {
        let (_tmp, _home, proj, ctx) = setup();
        let ro = PolicySwitches { auto_readonly_commands: true, act_on_own: false, full_mode: false };
        let full = PolicySwitches { auto_readonly_commands: true, act_on_own: true, full_mode: true };
        assert_eq!(decode_posix_word("'it'\\''s'"), Some("it's".into()));
        assert_eq!(decode_posix_word("\"bad\""), None);
        let cmd = format!("/bin/bash -lc 'ls -la {}'", proj.display());
        assert!(matches!(
            codex_assistant_approval_answer(
                "item/commandExecution/requestApproval",
                &json!({"command": cmd, "itemId": "it-1"}),
                ro,
                true,
                vec![proj.clone()],
                ctx.places.clone(), Vec::new(),
            ),
            CodexApprovalAnswer::Accept { item_id: Some(ref id), .. } if id == "it-1"
        ));
        assert!(matches!(
            codex_assistant_approval_answer(
                "item/fileChange/requestApproval",
                &json!({}),
                ro,
                true,
                vec![proj.clone()],
                ctx.places.clone(), Vec::new(),
            ),
            CodexApprovalAnswer::Decline { .. }
        ));
        assert!(matches!(
            codex_assistant_approval_answer(
                "item/fileChange/requestApproval",
                &json!({}),
                full,
                true,
                vec![proj.clone()],
                ctx.places.clone(), Vec::new(),
            ),
            CodexApprovalAnswer::Card { .. }
        ));
        let (pol, sb) = assistant_turn_policy(Some(&[proj.clone()]));
        assert_eq!(pol, "on-request");
        assert_eq!(sb["type"], "workspaceWrite");
        assert_eq!(sb["networkAccess"], false);
        let (pol2, sb2) = assistant_turn_policy(None);
        assert_eq!(pol2, "untrusted");
        assert_eq!(sb2["type"], "readOnly");
    }

    /// Answers with the tree PowerShell's parser recorded for a script (no paths in these), and
    /// with a failed parse for any script not in the recording.
    struct Recorded;

    impl PsParser for Recorded {
        fn parse(&self, script: &str) -> crate::assistant::readonly_shell::powershell::PsParseReply {
            use crate::assistant::readonly_shell::powershell::PsParseReply;
            static CORPUS: LazyLock<Value> = LazyLock::new(|| {
                serde_json::from_str(include_str!("readonly_shell/powershell/fixtures/corpus.json")).unwrap()
            });
            match CORPUS["replies"].get(script) {
                Some(reply) => PsParseReply::from_message(reply, "5.1"),
                None => PsParseReply::err("parse error: not in the recording"),
            }
        }
    }

    const PS_READ: &str = "Get-PSDrive -PSProvider FileSystem";
    const PS_WRITE: &str = "Get-Process; Remove-Item x";
    const PS_START: &str = "Start-Process notepad";

    fn codex_ps(script: &str, switches: PolicySwitches, user_started: bool, proj: &Path, places: &Places) -> Vec<CodexApprovalAnswer> {
        [json!(["pwsh", "-NoProfile", "-Command", script]), json!(format!("powershell.exe -NoProfile -Command \"{script}\""))]
            .into_iter()
            .map(|cmd| {
                codex_assistant_approval_answer_in(
                    "item/commandExecution/requestApproval",
                    &json!({ "command": cmd, "itemId": "ps-1" }),
                    switches,
                    user_started,
                    vec![proj.to_owned()],
                    places.clone(),
                    InstallRoot::None,
                    Vec::new(),
                    &Recorded,
                )
            })
            .collect()
    }

    #[test]
    fn a_powershell_read_runs_unasked_and_anything_else_asks_for_claude_and_codex() {
        let (_tmp, _home, proj, ctx) = setup();
        let ro = PolicySwitches { auto_readonly_commands: true, act_on_own: false, full_mode: false };
        let off = PolicySwitches { auto_readonly_commands: false, act_on_own: false, full_mode: false };
        let claude = |script: &str, extra: Value, switches: PolicySwitches| {
            let mut input = json!({ "command": script });
            if let (Some(i), Some(e)) = (input.as_object_mut(), extra.as_object()) {
                i.extend(e.clone());
            }
            assistant_claude_decision_with("PowerShell", &input, &ctx, switches, true, &Recorded)
        };
        assert!(matches!(claude(PS_READ, json!({}), ro), AssistantDecision::AllowReadonly(_)));
        for script in [PS_WRITE, PS_START, "Get-Content ~/.ssh/id_rsa", "Get-Process | {"] {
            assert!(matches!(claude(script, json!({}), ro), AssistantDecision::Ask(_)), "{script}");
        }
        assert!(matches!(claude(PS_READ, json!({}), off), AssistantDecision::Ask(_)));
        assert_eq!(claude(PS_READ, json!({ "run_in_background": true }), ro), AssistantDecision::Ask("it runs in the background".into()));
        assert_eq!(
            claude(PS_READ, json!({ "dangerouslyDisableSandbox": true }), ro),
            AssistantDecision::Ask("it asks to run outside the sandbox".into())
        );
        // Only Claude Code's own tool name is a PowerShell tool, as in TypeScript.
        assert!(matches!(
            assistant_claude_decision_with("powershell", &json!({ "command": PS_READ }), &ctx, ro, true, &Recorded),
            AssistantDecision::Ask(_)
        ));

        for answer in codex_ps(PS_READ, ro, true, &proj, &ctx.places) {
            assert!(matches!(answer, CodexApprovalAnswer::Accept { ref item_id, .. } if item_id.as_deref() == Some("ps-1")), "{answer:?}");
        }
        for script in [PS_WRITE, PS_START] {
            for answer in codex_ps(script, ro, true, &proj, &ctx.places) {
                assert!(matches!(answer, CodexApprovalAnswer::Card { .. }), "{script}: {answer:?}");
            }
        }
        for answer in codex_ps(PS_READ, off, true, &proj, &ctx.places) {
            assert!(matches!(answer, CodexApprovalAnswer::Card { .. }), "{answer:?}");
        }
    }

    #[test]
    fn acting_on_its_own_treats_a_powershell_command_as_a_bash_one() {
        let (_tmp, _home, proj, ctx) = setup();
        let full = PolicySwitches { auto_readonly_commands: true, act_on_own: true, full_mode: true };
        let decide = |script: &str, user_started: bool| {
            assistant_claude_decision_with("PowerShell", &json!({ "command": script }), &ctx, full, user_started, &Recorded)
        };
        // A read is still badged as a read.
        assert!(matches!(decide(PS_READ, true), AssistantDecision::AllowReadonly(_)));
        // Anything else runs in a turn the user started, as in TypeScript, unless it names a
        // private folder or sends something out.
        assert!(matches!(decide(PS_START, true), AssistantDecision::AllowActOnOwn(_)));
        assert!(matches!(decide(PS_START, false), AssistantDecision::Ask(ref r) if r.contains("turns the user started")));
        assert_eq!(decide("Get-Content ~/.ssh/id_rsa", true), AssistantDecision::Ask("the command names a private folder".into()));
        assert!(matches!(decide("git push origin main", true), AssistantDecision::Ask(ref r) if r.contains("still needs the user")));
        // Codex never acts on its own for a command: what is not a read is a card.
        for answer in codex_ps(PS_START, full, true, &proj, &ctx.places) {
            assert!(matches!(answer, CodexApprovalAnswer::Card { .. }), "{answer:?}");
        }
    }

    #[test]
    fn install_root_allows_qualifying_unregistered_tree_and_refuses_sibling_or_private_overlap_in_claude_and_codex() {
        let (tmp, home, proj, ctx_base) = setup();
        let root = tmp.path().canonicalize().unwrap();
        let ro = PolicySwitches { auto_readonly_commands: true, act_on_own: false, full_mode: false };

        let install = root.join("ppm-install");
        std::fs::create_dir_all(install.join("src")).unwrap();
        std::fs::write(install.join("package.json"), r#"{"name":"@hienlh/ppm"}"#).unwrap();
        let ok_file = install.join("src/fixture.txt");
        std::fs::write(&ok_file, "ok\n").unwrap();

        let sibling = root.join("unrelated-sibling");
        std::fs::create_dir_all(&sibling).unwrap();
        let sib_file = sibling.join("note.txt");
        std::fs::write(&sib_file, "nope\n").unwrap();

        let discovered = crate::assistant::tool_policy::find_ppm_install_root(&install.join("src")).unwrap();
        assert_eq!(discovered, install);
        // Binary outside this PPM repo must NOT discover it via cwd fallback (Claude + Codex must ask).
        assert_eq!(
            crate::assistant::tool_policy::discover_ppm_install_root_from_exe(Some(&sibling.join("ppm-server"))),
            None
        );
        let ctx_cwd_repo_bin_outside = PolicyContext { granted_files: Vec::new(),
            cwd: Some(install.clone()),
            install_root: InstallRoot::Discover,
            ..ctx_base.clone()
        };
        assert!(matches!(
            assistant_claude_decision("Read", &json!({"file_path": ok_file}), &ctx_cwd_repo_bin_outside, ro, true),
            AssistantDecision::Ask(_)
        ));
        assert!(matches!(
            assistant_claude_decision("Bash", &json!({"command": format!("cat '{}'", ok_file.display())}), &ctx_cwd_repo_bin_outside, ro, true),
            AssistantDecision::Ask(_)
        ));
        assert!(matches!(
            codex_assistant_approval_answer_in(
                "item/commandExecution/requestApproval",
                &json!({"command": format!("/bin/bash -lc 'cat \"{}\"'", ok_file.display()), "cwd": install, "itemId": "i0"}),
                ro,
                true,
                vec![proj.clone()],
                ctx_base.places.clone(),
                InstallRoot::Discover, Vec::new(), live_powershell_parser(),
            ),
            CodexApprovalAnswer::Card { .. }
        ));
        let ctx_inst = PolicyContext { granted_files: Vec::new(),
            install_root: InstallRoot::Path(discovered.clone()),
            ..ctx_base.clone()
        };

        // Qualifying unregistered install root -> Allow on Claude Read, Claude Bash, Codex command
        assert!(matches!(
            assistant_claude_decision("Read", &json!({"file_path": ok_file}), &ctx_inst, ro, true),
            AssistantDecision::AllowPolicy
        ));
        assert!(matches!(
            assistant_claude_decision("Bash", &json!({"command": format!("cat '{}'", ok_file.display())}), &ctx_inst, ro, true),
            AssistantDecision::AllowReadonly(_)
        ));
        assert!(matches!(
            codex_assistant_approval_answer_in(
                "item/commandExecution/requestApproval",
                &json!({"command": format!("/bin/bash -lc 'cat \"{}\"'", ok_file.display()), "itemId": "i1"}),
                ro,
                true,
                vec![proj.clone()],
                ctx_base.places.clone(),
                InstallRoot::Path(discovered.clone()), Vec::new(), live_powershell_parser(),
            ),
            CodexApprovalAnswer::Accept { .. }
        ));

        // Unrelated sibling -> Ask / Card on Claude Read, Claude Bash, Codex command
        assert!(matches!(
            assistant_claude_decision("Read", &json!({"file_path": sib_file}), &ctx_inst, ro, true),
            AssistantDecision::Ask(_)
        ));
        assert!(matches!(
            assistant_claude_decision("Bash", &json!({"command": format!("cat '{}'", sib_file.display())}), &ctx_inst, ro, true),
            AssistantDecision::Ask(_)
        ));
        assert!(matches!(
            codex_assistant_approval_answer_in(
                "item/commandExecution/requestApproval",
                &json!({"command": format!("/bin/bash -lc 'cat \"{}\"'", sib_file.display()), "itemId": "i2"}),
                ro,
                true,
                vec![proj.clone()],
                ctx_base.places.clone(),
                InstallRoot::Path(discovered), Vec::new(), live_powershell_parser(),
            ),
            CodexApprovalAnswer::Card { .. }
        ));

        // Private-root overlap (inside ~/.ssh and holding ppm_dir) -> rejected on Claude & Codex
        let ssh_inst = home.join(".ssh/ppm-install");
        std::fs::create_dir_all(ssh_inst.join("src")).unwrap();
        std::fs::write(ssh_inst.join("package.json"), r#"{"name":"@hienlh/ppm"}"#).unwrap();
        let ssh_file = ssh_inst.join("src/leak.txt");
        std::fs::write(&ssh_file, "secret\n").unwrap();
        let ctx_ssh = PolicyContext { granted_files: Vec::new(),
            install_root: InstallRoot::Path(ssh_inst.clone()),
            ..ctx_base.clone()
        };
        assert!(matches!(
            assistant_claude_decision("Read", &json!({"file_path": ssh_file}), &ctx_ssh, ro, true),
            AssistantDecision::Ask(_)
        ));
        assert!(matches!(
            assistant_claude_decision("Bash", &json!({"command": format!("cat '{}'", ssh_file.display())}), &ctx_ssh, ro, true),
            AssistantDecision::Ask(_)
        ));
        assert!(matches!(
            codex_assistant_approval_answer_in(
                "item/commandExecution/requestApproval",
                &json!({"command": format!("/bin/bash -lc 'cat \"{}\"'", ssh_file.display()), "itemId": "i3"}),
                ro,
                true,
                vec![proj.clone()],
                ctx_base.places.clone(),
                InstallRoot::Path(ssh_inst), Vec::new(), live_powershell_parser(),
            ),
            CodexApprovalAnswer::Card { .. }
        ));

        let overlap_inst = root.join("ppm-overlap");
        let nested_ppm = overlap_inst.join("ppm-data");
        std::fs::create_dir_all(overlap_inst.join("src")).unwrap();
        std::fs::create_dir_all(&nested_ppm).unwrap();
        std::fs::write(overlap_inst.join("package.json"), r#"{"name":"@hienlh/ppm"}"#).unwrap();
        let overlap_file = overlap_inst.join("src/in-overlap.txt");
        std::fs::write(&overlap_file, "nope\n").unwrap();
        let mut overlap_places = ctx_base.places.clone();
        overlap_places.ppm_dir = nested_ppm;
        let ctx_overlap = PolicyContext { granted_files: Vec::new(),
            places: overlap_places.clone(),
            install_root: InstallRoot::Path(overlap_inst.clone()),
            ..ctx_base
        };
        assert!(matches!(
            assistant_claude_decision("Read", &json!({"file_path": overlap_file}), &ctx_overlap, ro, true),
            AssistantDecision::Ask(_)
        ));
        assert!(matches!(
            assistant_claude_decision("Bash", &json!({"command": format!("cat '{}'", overlap_file.display())}), &ctx_overlap, ro, true),
            AssistantDecision::Ask(_)
        ));
        assert!(matches!(
            codex_assistant_approval_answer_in(
                "item/commandExecution/requestApproval",
                &json!({"command": format!("/bin/bash -lc 'cat \"{}\"'", overlap_file.display()), "itemId": "i4"}),
                ro,
                true,
                vec![proj],
                overlap_places,
                InstallRoot::Path(overlap_inst), Vec::new(), live_powershell_parser(),
            ),
            CodexApprovalAnswer::Card { .. }
        ));
    }
}
