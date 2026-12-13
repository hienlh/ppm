//! Remembered approvals ("Allow & remember"): denylist, server-side pattern extraction,
//! per-request matching, SQLite persistence, and human-only recording.
//! Exact port of `src/shared/remembered-approval-{denylist,pattern}.ts`,
//! `src/shared/remembered-approvals.ts`, `src/services/project-key.ts`, and
//! `src/services/remembered-approvals/` (pin `b22b8718`).
use crate::{
    api,
    smart_approval::types::{is_waivable_hard_limit, HardLimitCategory},
    storage, Server,
};
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    path::{Component, Path, PathBuf},
    sync::LazyLock,
};

pub(crate) const REMEMBER_SUGGEST_AFTER: i64 = 3;
pub(crate) const SESSION_COLLAB_TOOL: &str = "ppm:session_collab";
const MAX_PATTERN: usize = 200;
const MAX_WAIVER_PATTERN: usize = 2000;
const CHANGED_EVENT: &str = "approvals:rules_changed";

// ---- Denylist (port of src/shared/remembered-approval-denylist.ts; COMMAND_WRAPPERS (+ the ppm/92 secret loaders) and
// ENV_ASSIGNMENT are ppm/88 additions the TS pin lacks) ----

static DENIED_COMMANDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        // Deleting, moving, rewriting files and disks.
        "rm", "rmdir", "del", "erase", "rd", "mv", "move", "ren", "rename", "cp", "copy", "xcopy",
        "robocopy", "dd", "shred", "truncate", "tee", "install", "ln", "mklink", "chmod", "chown",
        "chgrp", "icacls", "attrib", "mkfs", "format", "diskpart", "fdisk", "mount", "umount",
        "remove-item", "ri", "move-item", "mi", "copy-item", "set-content", "add-content",
        "out-file", "new-item", "rename-item", "clear-content", "set-itemproperty",
        "remove-itemproperty",
        // Privilege and processes.
        "sudo", "su", "doas", "runas", "kill", "pkill", "killall", "taskkill", "stop-process",
        "shutdown", "reboot", "systemctl", "service", "launchctl", "schtasks", "crontab", "reg",
        "setx",
        // The network: anything that sends, fetches or opens a path in.
        "curl", "wget", "ssh", "scp", "sftp", "rsync", "ftp", "nc", "ncat", "netcat", "telnet",
        "socat", "invoke-webrequest", "iwr", "invoke-restmethod", "irm", "start-bitstransfer",
        "gh", "hub", "glab", "git-lfs", "cloudflared", "ngrok", "tailscale", "localtunnel", "lt",
        // Deploying and cloud control.
        "docker", "podman", "kubectl", "helm", "terraform", "pulumi", "ansible", "aws", "gcloud",
        "az", "firebase", "vercel", "netlify", "fly", "flyctl", "heroku", "wrangler", "railway",
        "deploy", "serverless", "sls",
        // Shells and inline code: what they run is not on the card.
        "sh", "bash", "zsh", "fish", "dash", "ksh", "cmd", "powershell", "pwsh", "eval", "exec",
        "source", ".", "xargs", "env", "nohup", "start", "start-process", "invoke-expression",
        "iex", "invoke-command", "icm",
        // Fetch-and-run package runners.
        "npx", "bunx", "pnpx", "pnpm-dlx", "uvx", "pipx",
        // Mail and messages.
        "mail", "sendmail", "mutt", "send-mailmessage",
    ])
});

static PACKAGE_MANAGERS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "npm", "bun", "pnpm", "yarn", "pip", "pip3", "uv", "poetry", "cargo", "go", "gem",
        "bundle", "composer", "brew", "apt", "apt-get", "dnf", "yum", "pacman", "winget", "choco",
        "scoop", "dotnet", "nuget", "mvn", "gradle",
    ])
});

static DENIED_PACKAGE_SUBCOMMANDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "install", "i", "add", "remove", "rm", "uninstall", "un", "update", "up", "upgrade",
        "publish", "unpublish", "link", "unlink", "ci", "get", "x", "exec", "dlx", "create",
        "init", "login", "logout", "adduser", "deprecate", "dist-tag", "owner", "access", "token",
        "pack", "push", "deploy", "release", "yank", "clean", "prune", "dedupe",
    ])
});

static DENIED_GIT_SUBCOMMANDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "push", "reset", "clean", "rebase", "rm", "mv", "gc", "prune", "filter-branch",
        "filter-repo", "reflog", "checkout", "switch", "restore", "stash", "cherry-pick", "revert",
        "merge", "pull", "fetch", "clone", "remote", "submodule", "worktree", "commit", "am",
        "apply", "tag", "branch", "update-ref", "replace", "notes", "config", "send-email",
        "request-pull", "daemon", "lfs",
    ])
});

static DENIED_FLAGS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "--force", "--hard", "-D", "--delete", "--mirror", "--force-with-lease", "--no-verify",
        "-rf", "-fr", "--exec", "-exec", "-execdir", "-ok", "--delete-after", "-delete",
        "--remove-files",
    ])
});

static IN_PLACE_EDITORS: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| HashSet::from(["sed", "perl", "ruby", "awk", "gawk"]));

static IN_PLACE_FLAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(-i\S*|--in-place\S*|-pi|-pie)$").unwrap());

static INTERPRETERS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "python", "python3", "py", "node", "deno", "ruby", "perl", "php", "lua", "tsx", "ts-node",
        "bun", "osascript",
    ])
});

static INLINE_CODE_FLAGS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from(["-c", "-e", "--eval", "-p", "--print", "-m", "-r", "--command"])
});

static COMMAND_JOINERS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"[;&|<>`\n\r]|\$\(|\$\{"#).unwrap());

static REMEMBERABLE_TOOLS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "Read", "Grep", "Glob", "LS", "NotebookRead", "Agent", "Task", "Skill", "TodoWrite",
        "ToolSearch",
    ])
});

static DENIED_TOOLS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "AskUserQuestion", "ExitPlanMode", "WebFetch", "WebSearch", "KillShell", "KillBash",
    ])
});

static DENIED_MCP_WORDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)send|post|publish|delete|remove|destroy|drop|push|deploy|write|create|update|edit|modify|set_|insert|upsert|execute|exec|run|merge|upload|share|forward|tunnel|email|mail|message|slack|reply|comment|transfer|pay|invoice|charge|refund|approve|reject|grant|revoke|invite|kill|stop|start|restart|shutdown|install|move|rename|archive|close|open_|submit|book|order|buy|sell|trade|eval|shell|terminal|browser_|navigate|click|type|fill").unwrap()
});

static DENIED_PATH_PARTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(^|/)(\.git|\.ppm|\.ssh|\.aws|\.gnupg|\.cloudflared|node_modules)(/|$)|(^|/)\.env(\.|$)|(^|/)(id_rsa|id_ed25519|credentials|secrets?)(\.|/|$)|\.(pem|key|p12|pfx|kdbx)$").unwrap()
});

/// Programs that run another command taken from their own arguments (ppm/88, review of #107): a rule
/// on `timeout 600 cargo test` would otherwise be the rule `timeout`, which covers `timeout 5 rm -r src`.
/// A command starting with one is never remembered as a kind, only ever as itself.
static COMMAND_WRAPPERS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "timeout", "nice", "renice", "time", "watch", "stdbuf", "ionice", "setsid", "flock",
        "systemd-run", "chronic", "caffeinate", "script", "unbuffer", "parallel", "strace",
        "ltrace", "taskset", "chrt", "numactl", "prlimit", "cgexec", "chroot", "unshare",
        "nsenter", "runuser", "setpriv", "firejail", "bwrap", "fakeroot", "faketime", "command",
        "builtin", "busybox", "valgrind", "perf", "hyperfine", "entr", "watchexec", "nodemon",
        "concurrently", "retry", "with-contenv", "dbus-run-session", "xvfb-run", "ppm-rs-heavy",
        "dotenv",
    ])
});

/// Secret loaders that run another command only through one subcommand (ppm/92, review of ppm/88):
/// `doppler run -- cargo test`, `op run -- …`, `direnv exec . …`. Their other subcommands are judged
/// as themselves. The subcommand may follow global flags (`op --account x run`), so any later word counts.
const COMMAND_WRAPPER_SUBCOMMANDS: &[(&str, &str)] = &[("doppler", "run"), ("op", "run"), ("direnv", "exec")];

/// A leading `NAME=value`: the command it sets up is the next word, so it is judged as a wrapper.
static ENV_ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*=").unwrap());

static DENIED_COMMAND_NAME_WORDS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)deploy|publish|release|push|upload|send").unwrap());

static SUBCOMMAND_TOOLS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "git", "make", "just", "task", "rustup", "conda", "tsc", "turbo", "nx", "vite", "vitest",
        "jest", "pytest", "ruff", "eslint",
    ])
});

// ---- Pattern extraction & matching (exact port of remembered-approval-pattern.ts) ----

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApprovalPattern {
    pub kind: &'static str,
    pub pattern: String,
    pub label: String,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ApprovalRequestShape<'a> {
    pub tool: &'a str,
    pub input: &'a Value,
    pub project_path: &'a str,
    pub hard_limits: &'a [HardLimitCategory],
}

fn is_shell_tool(tool: &str) -> bool {
    matches!(tool, "Bash" | "PowerShell" | "Shell" | "shell" | "bash")
}

fn is_file_tool(tool: &str) -> bool {
    matches!(tool, "Edit" | "Write" | "MultiEdit" | "NotebookEdit")
}

/// The pattern a card's request can be remembered as; `None` when it can never be remembered.
pub(crate) fn approval_pattern_for(req: &ApprovalRequestShape<'_>) -> Option<ApprovalPattern> {
    if !req.hard_limits.is_empty() {
        return hard_limit_pattern(req);
    }
    if DENIED_TOOLS.contains(req.tool) {
        return None;
    }
    if req.tool == SESSION_COLLAB_TOOL {
        return collab_pattern(req.input);
    }
    if is_shell_tool(req.tool) {
        return command_pattern(req.input.as_object().and_then(|o| o.get("command")));
    }
    if is_file_tool(req.tool) {
        return file_edit_pattern(req.input, req.project_path);
    }
    if REMEMBERABLE_TOOLS.contains(req.tool) {
        return Some(ApprovalPattern {
            kind: "tool",
            pattern: req.tool.to_owned(),
            label: format!("Use {}", req.tool),
        });
    }
    if is_mcp_tool(req.tool) {
        if DENIED_MCP_WORDS.is_match(&mcp_tool_part(req.tool)) {
            return None;
        }
        return Some(ApprovalPattern {
            kind: "mcp_tool",
            pattern: req.tool.to_owned(),
            label: format!("Use {}", req.tool),
        });
    }
    None
}

/// Whether a stored rule approves this request now. Every refusal is decided again here.
pub(crate) fn matches_rule(rule_kind: &str, rule_pattern: &str, req: &ApprovalRequestShape<'_>) -> bool {
    let Some(now) = approval_pattern_for(req) else {
        return false;
    };
    if now.kind != rule_kind {
        return false;
    }
    if rule_kind == "command" {
        return command_starts_with(&now.pattern, rule_pattern, req.input);
    }
    if rule_kind == "file_edit" {
        return is_inside_folder(&now.pattern, rule_pattern);
    }
    now.pattern == rule_pattern
}

/// Object keys in a fixed lexicographic order, so the same input always serializes identically.
fn stable_json(value: &Value, depth: usize) -> Value {
    if depth > 8 {
        return value.clone();
    }
    match value {
        Value::Array(arr) => Value::Array(arr.iter().map(|v| stable_json(v, depth + 1)).collect()),
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = serde_json::Map::with_capacity(map.len());
            for k in keys {
                out.insert(k.clone(), stable_json(&map[k], depth + 1));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn hard_limit_pattern(req: &ApprovalRequestShape<'_>) -> Option<ApprovalPattern> {
    let mut categories: Vec<HardLimitCategory> = req.hard_limits.to_vec();
    categories.sort_by_key(|c| c.as_str());
    categories.dedup();
    if categories.is_empty() || categories.iter().any(|c| !is_waivable_hard_limit(*c)) {
        return None;
    }
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ \t]+").unwrap());
    let (base, shown) = if is_shell_tool(req.tool) {
        let raw = req
            .input
            .as_object()
            .and_then(|o| o.get("command"))
            .and_then(Value::as_str)?;
        let command = SPACES.replace_all(crate::basic::appearance::js_trim(raw), " ").into_owned();
        if command.is_empty() {
            return None;
        }
        let shown = if command.encode_utf16().count() > 120 {
            let mut units = 0usize;
            let prefix: String = command
                .chars()
                .take_while(|c| {
                    let next = units + c.len_utf16();
                    if next <= 117 {
                        units = next;
                        true
                    } else {
                        false
                    }
                })
                .collect();
            format!("{prefix}...")
        } else {
            command.clone()
        };
        (format!("{}:{command}", req.tool), shown)
    } else {
        if req.tool == SESSION_COLLAB_TOOL || req.tool.is_empty() {
            return None;
        }
        let input_val = if req.input.is_null() {
            json!({})
        } else {
            stable_json(req.input, 0)
        };
        let args = serde_json::to_string(&input_val).ok()?;
        (
            format!("{}:{args}", req.tool),
            format!("{} with these exact arguments", req.tool),
        )
    };
    let cat_key = categories
        .iter()
        .map(|c| c.as_str())
        .collect::<Vec<_>>()
        .join("+");
    let pattern = format!("{cat_key}|{base}");
    if pattern.encode_utf16().count() > MAX_WAIVER_PATTERN {
        return None;
    }
    let what = categories
        .iter()
        .map(|c| c.label().to_lowercase())
        .collect::<Vec<_>>()
        .join(" and ");
    Some(ApprovalPattern {
        kind: "hard_limit",
        pattern,
        label: format!("Allow `{shown}` here, exactly as written, even though it counts as {what}"),
    })
}

fn collab_pattern(input: &Value) -> Option<ApprovalPattern> {
    let obj = input.as_object()?;
    if obj.get("askedBy").and_then(Value::as_str) == Some("assistant") {
        return None;
    }
    if obj.get("kind").and_then(Value::as_str) == Some("create")
        && obj.get("moreRightsThanCreator").is_some_and(|v| match v {
            // JavaScript truthiness: the card carries `{ creatorMode }`.
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
            Value::String(s) => !s.is_empty(),
            Value::Array(_) | Value::Object(_) => true,
        })
    {
        return None;
    }
    match obj.get("kind").and_then(Value::as_str) {
        Some("create") => Some(ApprovalPattern {
            kind: "collab:create",
            pattern: "create".into(),
            label: "Open a new chat in this project".into(),
        }),
        Some("pair_limit") => Some(ApprovalPattern {
            kind: "collab:pair_limit",
            pattern: "pair_limit".into(),
            label: "Let two chats keep messaging each other".into(),
        }),
        _ => None,
    }
}

/// Splits a plain command into words, keeping quoted words whole; `None` when not one plain command.
pub(crate) fn command_words(command: Option<&Value>) -> Option<Vec<String>> {
    static WORD_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r#""([^"]*)"|'([^']*)'|({}+)"#, crate::smart_approval::js_re::NOT_WS)).unwrap());
    let raw = command?.as_str()?;
    // JavaScript's `trim()` and `\S`: U+FEFF is space to it, U+0085 is not.
    let text = crate::basic::appearance::js_trim(raw);
    if text.is_empty() || text.encode_utf16().count() > 2000 || COMMAND_JOINERS.is_match(text) {
        return None;
    }
    let words: Vec<String> = WORD_RE
        .captures_iter(text)
        .map(|c| {
            c.get(1)
                .or_else(|| c.get(2))
                .or_else(|| c.get(3))
                .map(|m| m.as_str().to_owned())
                .unwrap_or_default()
        })
        .collect();
    if words.is_empty() { None } else { Some(words) }
}

fn command_name(word: &str) -> String {
    let normalized = word.replace('\\', "/");
    let base = normalized.rsplit('/').next().unwrap_or(word).to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".bat", ".ps1"] {
        if let Some(stripped) = base.strip_suffix(ext) {
            return stripped.to_owned();
        }
    }
    base
}

/// Whether a command, as a whole, is one a rule could ever approve.
pub(crate) fn command_refusal(words: &[String]) -> Option<String> {
    if ENV_ASSIGNMENT.is_match(words.first()?) {
        return Some("a command that sets variables first is never approved without a card".into());
    }
    let first = command_name(words.first()?);
    if COMMAND_WRAPPERS.contains(first.as_str()) {
        return Some(format!("{first} runs another command, which is not on the card"));
    }
    for (program, sub) in COMMAND_WRAPPER_SUBCOMMANDS {
        if first == *program && words[1..].iter().any(|w| w.eq_ignore_ascii_case(sub)) {
            return Some(format!("{first} {sub} runs another command, which is not on the card"));
        }
    }
    let second = words.get(1).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
    if DENIED_COMMANDS.contains(first.as_str()) {
        return Some(format!("{first} is never approved without a card"));
    }
    if DENIED_COMMAND_NAME_WORDS.is_match(&first) {
        return Some(format!("{first} is never approved without a card"));
    }
    for w in words {
        if DENIED_FLAGS.contains(w.as_str()) {
            return Some(format!("{w} is never approved without a card"));
        }
    }
    if first == "git" {
        if DENIED_GIT_SUBCOMMANDS.contains(second.as_str()) {
            return Some(format!("git {second} is never approved without a card"));
        }
        for w in words {
            if w == "-f" {
                return Some("git -f is never approved without a card".into());
            }
        }
    }
    if PACKAGE_MANAGERS.contains(first.as_str()) && DENIED_PACKAGE_SUBCOMMANDS.contains(second.as_str()) {
        return Some(format!("{first} {second} is never approved without a card"));
    }
    if INTERPRETERS.contains(first.as_str()) {
        for w in &words[1..] {
            if INLINE_CODE_FLAGS.contains(w.as_str()) {
                return Some(format!("{first} {w} runs code that is not on the card"));
            }
        }
    }
    if IN_PLACE_EDITORS.contains(first.as_str()) {
        for w in &words[1..] {
            if IN_PLACE_FLAG.is_match(w) {
                return Some(format!("{first} {w} rewrites files"));
            }
        }
    }
    None
}

fn command_pattern(command: Option<&Value>) -> Option<ApprovalPattern> {
    let words = command_words(command)?;
    if command_refusal(&words).is_some() {
        return None;
    }
    let first = command_name(&words[0]);
    let mut prefix = vec![first.clone()];
    let takes_sub = SUBCOMMAND_TOOLS.contains(first.as_str())
        || PACKAGE_MANAGERS.contains(first.as_str())
        || INTERPRETERS.contains(first.as_str());
    if takes_sub {
        if let Some(next) = words.get(1).filter(|w| !w.starts_with('-')) {
            prefix.push(next.clone());
            if PACKAGE_MANAGERS.contains(first.as_str()) && next == "run" {
                if let Some(script) = words.get(2).filter(|w| !w.starts_with('-')) {
                    prefix.push(script.clone());
                }
            }
        }
    }
    let pattern = prefix.join(" ");
    if pattern.len() > MAX_PATTERN {
        return None;
    }
    Some(ApprovalPattern {
        kind: "command",
        label: format!("Run `{pattern}`"),
        pattern,
    })
}

fn command_starts_with(own_pattern: &str, rule_prefix: &str, input: &Value) -> bool {
    let Some(words) = command_words(input.as_object().and_then(|o| o.get("command"))) else {
        return false;
    };
    if command_refusal(&words).is_some() {
        return false;
    }
    let mut named = Vec::with_capacity(words.len());
    named.push(command_name(&words[0]));
    named.extend(words[1..].iter().cloned());
    let want: Vec<&str> = rule_prefix.split(' ').collect();
    if named.len() < want.len() {
        return false;
    }
    want.iter().enumerate().all(|(i, w)| named[i] == *w)
        && own_pattern.split(' ').next() == want.first().copied()
}

fn edited_files(input: &Value) -> Vec<&str> {
    let Some(obj) = input.as_object() else {
        return Vec::new();
    };
    if let Some(p) = obj.get("file_path").and_then(Value::as_str) {
        return vec![p];
    }
    if let Some(p) = obj.get("notebook_path").and_then(Value::as_str) {
        return vec![p];
    }
    if let Some(arr) = obj.get("files").and_then(Value::as_array) {
        return arr.iter().filter_map(Value::as_str).collect();
    }
    Vec::new()
}

fn is_abs_path(p: &str) -> bool {
    let b = p.as_bytes();
    if b.is_empty() {
        return false;
    }
    if matches!(b[0], b'/' | b'\\') {
        return true;
    }
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b.len() == 2 || matches!(b[2], b'/' | b'\\'))
}

fn path_parts(p: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for part in p.replace('\\', "/").split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            if out.is_empty() {
                return None;
            }
            out.pop();
            continue;
        }
        out.push(part.to_owned());
    }
    Some(out)
}

pub(crate) fn project_relative(file: &str, project_path: &str) -> Option<String> {
    let root = path_parts(project_path)?;
    if root.is_empty() {
        return None;
    }
    let full = if is_abs_path(file) {
        file.to_owned()
    } else {
        format!("{project_path}/{file}")
    };
    let target = path_parts(&full)?;
    if target.len() < root.len() {
        return None;
    }
    let caseless = root[0].len() == 2
        && root[0].as_bytes()[0].is_ascii_alphabetic()
        && root[0].as_bytes()[1] == b':';
    let same = |a: &str, b: &str| {
        if caseless {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };
    if !root.iter().zip(target.iter()).all(|(a, b)| same(a, b)) {
        return None;
    }
    Some(target[root.len()..].join("/"))
}

fn file_edit_pattern(input: &Value, project_path: &str) -> Option<ApprovalPattern> {
    let files = edited_files(input);
    if files.is_empty() {
        return None;
    }
    let mut folders = Vec::with_capacity(files.len());
    for file in files {
        let rel = project_relative(file, project_path)?;
        if rel.is_empty() || DENIED_PATH_PARTS.is_match(&rel) {
            return None;
        }
        let folder = match rel.rfind('/') {
            Some(cut) => format!("{}/", &rel[..cut]),
            None => String::new(),
        };
        folders.push(folder);
    }
    let mut folder = folders[0].clone();
    for f in &folders[1..] {
        while !f.starts_with(&folder) {
            let trimmed = folder.strip_suffix('/').unwrap_or(&folder);
            match trimmed.rfind('/') {
                Some(idx) => folder.truncate(idx + 1),
                None => folder.clear(),
            }
        }
    }
    if folder.len() > MAX_PATTERN {
        return None;
    }
    let label = if folder.is_empty() {
        "Edit files at the project's top level".into()
    } else {
        format!("Edit files in {folder}")
    };
    Some(ApprovalPattern {
        kind: "file_edit",
        pattern: folder,
        label,
    })
}

fn is_inside_folder(folder: &str, rule_folder: &str) -> bool {
    if rule_folder.is_empty() {
        folder.is_empty()
    } else {
        folder.starts_with(rule_folder)
    }
}

fn is_mcp_tool(tool: &str) -> bool {
    static DOT_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$").unwrap());
    tool.starts_with("mcp__") || DOT_RE.is_match(tool)
}

fn mcp_tool_part(tool: &str) -> String {
    if tool.starts_with("mcp__") {
        let parts: Vec<&str> = tool.split("__").collect();
        if parts.len() > 2 {
            let rest = parts[2..].join("__");
            if !rest.is_empty() {
                return rest;
            }
        }
        return tool.to_owned();
    }
    tool.rsplit('.').next().unwrap_or(tool).to_owned()
}

/// Lexical `path.resolve(projectPath)` matching `src/services/project-key.ts`.
pub(crate) fn project_key(project_path: &str) -> String {
    let raw = Path::new(project_path);
    let abs = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(raw)
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    let s = out.to_string_lossy().into_owned();
    if cfg!(windows) { s.to_ascii_lowercase() } else { s }
}

/// `sql` with its `projects p` ↔ `manager_chats m` join comparing in [`project_key`]'s spelling. A key is lower-cased on
/// Windows (as TS `projectKey` stores it), so `p.path = m.project_key` never matched there: the manager chat read as no
/// manager chat, and its project's name fell back to the folder path. SQLite's `lower` folds ASCII only, as
/// `project_key` does.
pub(crate) fn key_join(sql: &str) -> std::borrow::Cow<'_, str> {
    key_join_for(sql, cfg!(windows))
}

fn key_join_for(sql: &str, windows: bool) -> std::borrow::Cow<'_, str> {
    if !windows {
        return sql.into();
    }
    sql.replace("p.path=m.project_key", "lower(p.path)=lower(m.project_key)")
        .replace("p.path = m.project_key", "lower(p.path) = lower(m.project_key)")
        // A card's `project_key` is the same key: unmatched, a card named its project by its folder path, and a rules
        // card's Telegram buttons could not say which project they decide.
        .replace("p.path=c.project_key", "lower(p.path)=lower(c.project_key)")
        .replace("p.path = c.project_key", "lower(p.path) = lower(c.project_key)")
        // A project looked up by a key: only call it with a key, never with a path as the user spelled it.
        .replace("FROM projects WHERE path=?", "FROM projects WHERE lower(path)=lower(?)")
        .into()
}

#[cfg(test)]
mod key_join_tests {
    use super::*;

    /// A manager chat imported from TS on Windows keeps `c:\users\pc\ppm` as its key while the project's path is
    /// `C:\Users\PC\ppm`: the join finds the project's name, and on Linux paths stay case-sensitive.
    #[test]
    fn the_manager_join_finds_a_windows_project_by_its_lower_cased_key() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            r"CREATE TABLE projects(name TEXT, path TEXT);
              CREATE TABLE manager_chats(project_key TEXT, session_id TEXT);
              INSERT INTO projects VALUES('ppm','C:\Users\PC\ppm');
              INSERT INTO manager_chats VALUES('c:\users\pc\ppm','mgr');",
        )
        .unwrap();
        let sql = "SELECT coalesce(p.name,'') FROM manager_chats m LEFT JOIN projects p ON p.path=m.project_key";
        let name = |windows| db.query_row(&key_join_for(sql, windows), [], |r| r.get::<_, String>(0)).unwrap();
        assert_eq!(name(true), "ppm");
        assert_eq!(name(false), "");
        assert_eq!(key_join_for("a p.path = m.project_key b", true), "a lower(p.path) = lower(m.project_key) b");
        let by_key = "SELECT name FROM projects WHERE path=?";
        let name_of = |windows| db.query_row(&key_join_for(by_key, windows), [r"c:\users\pc\ppm"], |r| r.get::<_, String>(0)).ok();
        assert_eq!(name_of(true).as_deref(), Some("ppm"));
        assert_eq!(name_of(false), None);
    }

    /// A card keeps its manager's key: matched by its case-folded spelling, a rules card names its project, so its
    /// Telegram buttons know which project they decide.
    #[test]
    fn the_card_join_names_a_windows_project_whatever_the_case_of_its_key() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            r"CREATE TABLE projects(name TEXT, path TEXT);
              CREATE TABLE assistant_cards(id TEXT, project_key TEXT);
              INSERT INTO projects VALUES('ppm','C:\Users\PC\ppm');
              INSERT INTO assistant_cards VALUES('a','c:\users\pc\ppm'),('b','C:\Users\PC\ppm');",
        )
        .unwrap();
        for sql in [
            "SELECT p.name FROM assistant_cards c LEFT JOIN projects p ON p.path=c.project_key ORDER BY c.id",
            "SELECT p.name FROM assistant_cards c LEFT JOIN projects p ON p.path = c.project_key ORDER BY c.id",
        ] {
            let names = |windows| -> Vec<Option<String>> {
                db.prepare(&key_join_for(sql, windows)).unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
            };
            assert_eq!(names(true), [Some("ppm".to_owned()), Some("ppm".to_owned())]);
            assert_eq!(names(false), [None, Some("ppm".to_owned())], "paths stay case-sensitive off Windows");
        }
    }
}

// ---- SQLite store & service (exact port of remembered-approvals-db.ts + .service.ts) ----

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MatchedRule {
    pub id: String,
    pub kind: String,
    pub pattern: String,
    pub label: String,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct RememberRequest<'a> {
    pub tool: &'a str,
    pub input: &'a Value,
    pub project_path: &'a str,
    pub project_name: &'a str,
    pub hard_limits: &'a [HardLimitCategory],
}

/// Exact port of `src/providers/codex-app-server/codex-approval-input.ts`: normalizes Codex
/// approval RPC params into the card input object that users decide on and `approval_pattern_for`
/// matches against (unwrapping `commandActions[].command` / `parsedCmd[].cmd` so `/bin/bash -lc`
/// wrapper does not mask the actual command, and extracting `fileChanges` keys for patch approvals).
/// Every string is then redacted and capped on its own (`redactFields`), before Smart, its judge,
/// the trace, the card or a remembered rule reads any of it.
pub(crate) fn codex_approval_input(method: &str, params: &Value) -> Value {
    super::codex_redact::redact_fields(&codex_approval_fields(method, params))
}

/// The fields a person decides on, before redaction.
fn codex_approval_fields(method: &str, params: &Value) -> Value {
    let is_cmd = matches!(
        method,
        "item/commandExecution/requestApproval" | "execCommandApproval"
    );
    let is_file = matches!(
        method,
        "item/fileChange/requestApproval" | "applyPatchApproval"
    );
    let mut out = serde_json::Map::new();
    if is_cmd {
        let mut parts: Vec<String> = Vec::new();
        if !params["commandActions"].is_null() {
            for a in params["commandActions"].as_array().into_iter().flatten() {
                if let Some(cmd) = a["command"].as_str().filter(|s| !crate::basic::appearance::js_trim(s).is_empty()) {
                    parts.push(cmd.to_owned());
                }
            }
        } else if let Some(parsed) = params["parsedCmd"].as_array() {
            for a in parsed {
                if let Some(cmd) = a["cmd"].as_str().filter(|s| !crate::basic::appearance::js_trim(s).is_empty()) {
                    parts.push(cmd.to_owned());
                }
            }
        }
        let command = if !parts.is_empty() {
            parts.join("\n")
        } else if let Some(arr) = params["command"].as_array() {
            arr.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            params["command"].as_str().unwrap_or("").to_owned()
        };
        if !command.is_empty() {
            out.insert("command".into(), json!(command));
        }
        if let Some(cwd) = params["cwd"].as_str().filter(|s| !s.is_empty()) {
            out.insert("cwd".into(), json!(cwd));
        }
        if let Some(reason) = params["reason"].as_str().filter(|s| !s.is_empty()) {
            out.insert("reason".into(), json!(reason));
        }
        return Value::Object(out);
    }
    if is_file {
        if let Some(changes) = params["fileChanges"].as_object() {
            let files: Vec<String> = changes.keys().cloned().collect();
            if !files.is_empty() {
                out.insert("files".into(), json!(files));
            }
        }
        if let Some(reason) = params["reason"].as_str().filter(|s| !s.is_empty()) {
            out.insert("reason".into(), json!(reason));
        }
        if let Some(grant) = params["grantRoot"].as_str().filter(|s| !s.is_empty()) {
            out.insert("grantRoot".into(), json!(grant));
        }
        return Value::Object(out);
    }
    params.clone()
}

pub(crate) fn is_person_origin(origin: &str) -> bool {
    matches!(origin, "ws" | "assistant_card" | "telegram")
}

pub(crate) fn is_enabled_db(db: &Connection) -> bool {
    let raw: Option<String> = db
        .query_row(
            "SELECT value FROM settings WHERE key='remembered_approvals'",
            [],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    raw.and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .is_some_and(|v| v["enabled"] == true)
}

pub(crate) fn rule_for_db(
    db: &Connection,
    req: &RememberRequest<'_>,
    is_extension_turn: bool,
    now_ms: i64,
) -> Option<MatchedRule> {
    if !is_enabled_db(db) || is_extension_turn || req.project_path.is_empty() {
        return None;
    }
    let key = project_key(req.project_path);
    let mut stmt = db
        .prepare(
            "SELECT id, kind, pattern, label FROM approval_rules WHERE project_key = ?1 ORDER BY created_at DESC, rowid DESC",
        )
        .ok()?;
    let rows = stmt
        .query_map([&key], |r| {
            Ok(MatchedRule {
                id: r.get(0)?,
                kind: r.get(1)?,
                pattern: r.get(2)?,
                label: r.get(3)?,
            })
        })
        .ok()?;
    let shape = ApprovalRequestShape {
        tool: req.tool,
        input: req.input,
        project_path: req.project_path,
        hard_limits: req.hard_limits,
    };
    let matched = rows.filter_map(Result::ok).find(|r| matches_rule(&r.kind, &r.pattern, &shape))?;
    let _ = db.execute(
        "UPDATE approval_rules SET last_used_at = ?1, use_count = use_count + 1 WHERE id = ?2",
        params![now_ms, matched.id],
    );
    Some(matched)
}

pub(crate) fn offer_for_db(db: &Connection, req: &RememberRequest<'_>) -> Option<Value> {
    if !is_enabled_db(db) || req.project_path.is_empty() {
        return None;
    }
    let shape = ApprovalRequestShape {
        tool: req.tool,
        input: req.input,
        project_path: req.project_path,
        hard_limits: req.hard_limits,
    };
    let pattern = approval_pattern_for(&shape)?;
    let key = project_key(req.project_path);
    let approvals: i64 = db
        .query_row(
            "SELECT approvals FROM approval_pattern_tallies WHERE project_key = ?1 AND kind = ?2 AND pattern = ?3",
            params![key, pattern.kind, pattern.pattern],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()
        .unwrap_or(0);
    Some(json!({
        "label": pattern.label,
        "suggest": approvals >= REMEMBER_SUGGEST_AFTER,
    }))
}

/// Records one human card answer. Returns `Some((rule_id, created))` when a rule was saved or
/// already existed for `(project, kind, pattern)`; `None` when not remembered or refused.
pub(crate) fn record_answer_db(
    db: &Connection,
    req: &RememberRequest<'_>,
    approved: bool,
    remember: bool,
    origin: &str,
    now_ms: i64,
) -> Option<(String, bool)> {
    if !approved || !is_person_origin(origin) || !is_enabled_db(db) || req.project_path.is_empty() {
        return None;
    }
    let shape = ApprovalRequestShape {
        tool: req.tool,
        input: req.input,
        project_path: req.project_path,
        hard_limits: req.hard_limits,
    };
    let pattern = approval_pattern_for(&shape)?;
    let key = project_key(req.project_path);
    let _ = db.execute(
        "INSERT INTO approval_pattern_tallies (project_key, kind, pattern, approvals, last_at) VALUES (?1, ?2, ?3, 1, ?4)
         ON CONFLICT (project_key, kind, pattern) DO UPDATE SET approvals = approvals + 1, last_at = excluded.last_at",
        params![key, pattern.kind, pattern.pattern, now_ms],
    );
    if !remember {
        return None;
    }
    if let Ok(Some(existing_id)) = db
        .query_row(
            "SELECT id FROM approval_rules WHERE project_key = ?1 AND kind = ?2 AND pattern = ?3",
            params![key, pattern.kind, pattern.pattern],
            |r| r.get::<_, String>(0),
        )
        .optional()
    {
        return Some((existing_id, false));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let created_via = if origin == "ws" { "chat" } else { origin };
    match db.execute(
        "INSERT INTO approval_rules (id, project_key, project_name, kind, pattern, label, created_at, created_via, last_used_at, use_count)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, 0)",
        params![
            id,
            key,
            req.project_name,
            pattern.kind,
            pattern.pattern,
            pattern.label,
            now_ms,
            created_via
        ],
    ) {
        Ok(_) => Some((id, true)),
        Err(_) => db
            .query_row(
                "SELECT id FROM approval_rules WHERE project_key = ?1 AND kind = ?2 AND pattern = ?3",
                params![key, pattern.kind, pattern.pattern],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
            .map(|existing| (existing, false)),
    }
}

fn announce_rules_changed(server: &Server) {
    let _ = server.events.send(json!({ "type": CHANGED_EVENT }).to_string());
}

pub(crate) async fn rule_for(
    server: &Server,
    tool: &str,
    input: &Value,
    project_path: &str,
    project_name: &str,
    is_extension_turn: bool,
) -> Option<MatchedRule> {
    rule_for_limits(server, tool, input, project_path, project_name, is_extension_turn, &[]).await
}

/// [`rule_for`] for a request that hits Smart hard limits: only a waiver of exactly those matches.
pub(crate) async fn rule_for_limits(
    server: &Server,
    tool: &str,
    input: &Value,
    project_path: &str,
    project_name: &str,
    is_extension_turn: bool,
    hard_limits: &[HardLimitCategory],
) -> Option<MatchedRule> {
    if project_name == "__assistant__" || project_path.is_empty() || is_extension_turn {
        return None;
    }
    let (tool, input, project_path, project_name) = (
        tool.to_owned(),
        input.clone(),
        project_path.to_owned(),
        project_name.to_owned(),
    );
    let hard_limits = hard_limits.to_vec();
    let now = jiff::Timestamp::now().as_millisecond();
    api::db(server.clone(), move |db| {
        let req = RememberRequest {
            tool: &tool,
            input: &input,
            project_path: &project_path,
            project_name: &project_name,
            hard_limits: &hard_limits,
        };
        Ok(rule_for_db(db, &req, is_extension_turn, now))
    })
    .await
    .ok()
    .flatten()
}

pub(crate) async fn offer_for(
    server: &Server,
    tool: &str,
    input: &Value,
    project_path: &str,
    project_name: &str,
) -> Option<Value> {
    offer_for_limits(server, tool, input, project_path, project_name, &[]).await
}

/// [`offer_for`] for a request that hits Smart hard limits: the offer is a waiver of exactly those.
pub(crate) async fn offer_for_limits(
    server: &Server,
    tool: &str,
    input: &Value,
    project_path: &str,
    project_name: &str,
    hard_limits: &[HardLimitCategory],
) -> Option<Value> {
    if project_name == "__assistant__" || project_path.is_empty() {
        return None;
    }
    let (tool, input, project_path, project_name) = (
        tool.to_owned(),
        input.clone(),
        project_path.to_owned(),
        project_name.to_owned(),
    );
    let hard_limits = hard_limits.to_vec();
    api::db(server.clone(), move |db| {
        let req = RememberRequest {
            tool: &tool,
            input: &input,
            project_path: &project_path,
            project_name: &project_name,
            hard_limits: &hard_limits,
        };
        Ok(offer_for_db(db, &req))
    })
    .await
    .ok()
    .flatten()
}

pub(crate) async fn record_answer(
    server: &Server,
    tool: &str,
    input: &Value,
    project_path: &str,
    project_name: &str,
    approved: bool,
    remember: bool,
    origin: &str,
) {
    record_answer_limits(server, tool, input, project_path, project_name, approved, remember, origin, &[]).await;
}

/// [`record_answer`] for a card that showed Smart hard limits: a rule it makes waives exactly those.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn record_answer_limits(
    server: &Server,
    tool: &str,
    input: &Value,
    project_path: &str,
    project_name: &str,
    approved: bool,
    remember: bool,
    origin: &str,
    hard_limits: &[HardLimitCategory],
) {
    if !approved || !is_person_origin(origin) || project_name == "__assistant__" || project_path.is_empty() {
        return;
    }
    let (tool, input, project_path, project_name, origin) = (
        tool.to_owned(),
        input.clone(),
        project_path.to_owned(),
        project_name.to_owned(),
        origin.to_owned(),
    );
    let now = jiff::Timestamp::now().as_millisecond();
    let hard_limits = hard_limits.to_vec();
    let created = api::db(server.clone(), move |db| {
        let req = RememberRequest {
            tool: &tool,
            input: &input,
            project_path: &project_path,
            project_name: &project_name,
            hard_limits: &hard_limits,
        };
        Ok(record_answer_db(db, &req, approved, remember, &origin, now)
            .is_some_and(|(_, created)| created))
    })
    .await
    .unwrap_or(false);
    if created {
        announce_rules_changed(server);
    }
}

/// Synchronous version for `ChatControl::answer_approval` so a rule made from an Assistant card
/// or Telegram button is already committed in SQLite before the HTTP/callback handler returns.
pub(crate) fn record_answer_sync(
    server: &Server,
    tool: &str,
    input: &Value,
    project_path: &str,
    project_name: &str,
    approved: bool,
    remember: bool,
    origin: &str,
) {
    if !approved || !is_person_origin(origin) || project_name == "__assistant__" || project_path.is_empty() {
        return;
    }
    let Ok(db) = storage::open_known(&server.home, Some(server.db_id)) else {
        return;
    };
    let req = RememberRequest {
        tool,
        input,
        project_path,
        project_name,
        hard_limits: &[],
    };
    let now = jiff::Timestamp::now().as_millisecond();
    if record_answer_db(&db, &req, approved, remember, origin, now)
        .is_some_and(|(_, created)| created)
    {
        announce_rules_changed(server);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE approval_rules(id TEXT PRIMARY KEY, project_key TEXT NOT NULL, project_name TEXT NOT NULL, kind TEXT NOT NULL, pattern TEXT NOT NULL, label TEXT NOT NULL, created_at INTEGER NOT NULL, created_via TEXT NOT NULL, last_used_at INTEGER, use_count INTEGER NOT NULL DEFAULT 0, UNIQUE(project_key, kind, pattern));
             CREATE TABLE approval_pattern_tallies(project_key TEXT NOT NULL, kind TEXT NOT NULL, pattern TEXT NOT NULL, approvals INTEGER NOT NULL DEFAULT 0, last_at INTEGER NOT NULL, PRIMARY KEY(project_key, kind, pattern));",
        )
        .unwrap();
        db
    }

    fn set_enabled(db: &Connection, on: bool) {
        db.execute(
            "INSERT INTO settings(key, value) VALUES('remembered_approvals', ?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [json!({ "enabled": on }).to_string()],
        )
        .unwrap();
    }

    #[test]
    fn pattern_extraction_and_denylist_match_ts() {
        let proj = "/tmp/my-app";
        let pat = |tool: &str, input: Value| {
            approval_pattern_for(&ApprovalRequestShape { tool, input: &input, project_path: proj, hard_limits: &[] })
        };

        // Allowed commands
        assert_eq!(
            pat("Bash", json!({"command": "git status --short"})),
            Some(ApprovalPattern {
                kind: "command",
                pattern: "git status".into(),
                label: "Run `git status`".into(),
            })
        );
        assert_eq!(
            pat("Bash", json!({"command": "bun run build --minify"})),
            Some(ApprovalPattern {
                kind: "command",
                pattern: "bun run build".into(),
                label: "Run `bun run build`".into(),
            })
        );
        assert_eq!(
            pat("Bash", json!({"command": "ls -la src"})),
            Some(ApprovalPattern {
                kind: "command",
                pattern: "ls".into(),
                label: "Run `ls`".into(),
            })
        );
        assert_eq!(
            pat("Bash", json!({"command": "python3 scripts/check.py --fast"})),
            Some(ApprovalPattern {
                kind: "command",
                pattern: "python3 scripts/check.py".into(),
                label: "Run `python3 scripts/check.py`".into(),
            })
        );

        // Denied commands, flags, joiners, interpreters, in-place editors
        for bad in [
            "rm -rf x",
            "git push --force",
            "git commit -m hi",
            "git status -f",
            "git status; rm -rf x",
            "git status && echo ok",
            "git status | cat",
            "ls > out.txt",
            "echo $(id)",
            "bun install foo",
            "cargo publish",
            "python3 -c 'print(1)'",
            "node -e '1'",
            "sed -i 's/a/b/' file",
            "curl https://example.com",
            "bash -c 'ls'",
            "pwsh -Command Get-Date",
            "deploy.sh",
            "find . -exec rm {} ;",
            // ppm/88: wrappers and leading variables run a command that is not the rule's kind.
            "timeout 600 cargo test",
            "flock /tmp/l cargo test",
            "nice -n 10 cargo build",
            "systemd-run --user --scope cargo test",
            "RUST_LOG=debug cargo test",
            "CARGO_INCREMENTAL=0 flock /tmp/l cargo test",
            // ppm/92: secret loaders that run the command after them.
            "doppler run -- cargo test",
            "doppler --project web run -- cargo test",
            "op run --env-file .env -- cargo test",
            "op --account team run -- cargo test",
            "dotenv -e .env.test cargo test",
            "dotenv -- cargo test",
            "direnv exec . cargo test",
            "direnv exec /tmp/my-app cargo test",
        ] {
            assert_eq!(pat("Bash", json!({"command": bad})), None, "must deny: {bad}");
        }
        // An old "timeout"/variable rule on disk never covers a call either.
        for cmd in [
            "timeout 5 rm -r src",
            "RUST_LOG=debug rm -r src",
            "RUST_LOG=debug git push origin x",
            "doppler run -- rm -r src",
            "op run -- rm -r src",
            "dotenv rm -r src",
            "direnv exec . rm -r src",
        ] {
            let words = command_words(Some(&json!(cmd))).unwrap();
            assert!(command_refusal(&words).is_some(), "must refuse: {cmd}");
        }

        // File edits: inside project vs secrets vs outside
        assert_eq!(
            pat("Edit", json!({"file_path": "/tmp/my-app/src/web/app.ts"})),
            Some(ApprovalPattern {
                kind: "file_edit",
                pattern: "src/web/".into(),
                label: "Edit files in src/web/".into(),
            })
        );
        assert_eq!(
            pat("Write", json!({"file_path": "/tmp/my-app/README.md"})),
            Some(ApprovalPattern {
                kind: "file_edit",
                pattern: "".into(),
                label: "Edit files at the project's top level".into(),
            })
        );
        assert_eq!(
            pat("Edit", json!({"files": ["/tmp/my-app/src/a/x.ts", "/tmp/my-app/src/b/y.ts"]})),
            Some(ApprovalPattern {
                kind: "file_edit",
                pattern: "src/".into(),
                label: "Edit files in src/".into(),
            })
        );
        for bad_path in [
            "/tmp/other/a.ts",
            "/tmp/my-app/../other/a.ts",
            "/tmp/my-app/.env",
            "/tmp/my-app/.env.local",
            "/tmp/my-app/.git/config",
            "/tmp/my-app/.ssh/id_rsa",
            "/tmp/my-app/node_modules/pkg/index.js",
            "/tmp/my-app/keys/cert.pem",
        ] {
            assert_eq!(pat("Edit", json!({"file_path": bad_path})), None, "must deny path: {bad_path}");
        }

        // Built-in & MCP & Collab tools
        assert_eq!(pat("Read", json!({})).unwrap().kind, "tool");
        assert_eq!(pat("AskUserQuestion", json!({})), None);
        assert_eq!(pat("WebFetch", json!({})), None);
        assert_eq!(pat("mcp__docs__get_page", json!({})).unwrap().kind, "mcp_tool");
        assert_eq!(pat("mcp__slack__send_message", json!({})), None);
        assert_eq!(pat("mcp__db__delete_row", json!({})), None);
        assert_eq!(
            pat(SESSION_COLLAB_TOOL, json!({"kind": "create"})).unwrap().kind,
            "collab:create"
        );
        // A Codex create says what the work is beside its kind; that changes nothing about the rule.
        assert_eq!(
            pat(SESSION_COLLAB_TOOL, json!({"kind": "create", "workKind": "codex-only", "kindReason": "native video"})).unwrap().kind,
            "collab:create"
        );
        assert_eq!(
            pat(SESSION_COLLAB_TOOL, json!({"kind": "create", "workKind": "code", "moreRightsThanCreator": {"creatorMode": "default"}})),
            None
        );
        assert_eq!(pat(SESSION_COLLAB_TOOL, json!({"kind": "create", "workKind": "code", "askedBy": "assistant"})), None);
        // An older card with the work kind in `kind` is asked, not matched.
        assert_eq!(pat(SESSION_COLLAB_TOOL, json!({"kind": "code", "title": "Fix it"})), None);
        assert_eq!(
            pat(SESSION_COLLAB_TOOL, json!({"kind": "pair_limit"})).unwrap().kind,
            "collab:pair_limit"
        );
        // A create card that gives the child more than its creator carries `{ creatorMode }`: never remembered.
        assert_eq!(
            pat(SESSION_COLLAB_TOOL, json!({"kind": "create", "moreRightsThanCreator": {"creatorMode": "default"}})),
            None
        );
        assert_eq!(pat(SESSION_COLLAB_TOOL, json!({"kind": "mode", "toMode": "acceptEdits"})), None);
        assert_eq!(
            pat(SESSION_COLLAB_TOOL, json!({"kind": "create", "askedBy": "assistant"})),
            None
        );
        assert_eq!(pat(SESSION_COLLAB_TOOL, json!({"kind": "escalation"})), None);
    }

    #[test]
    fn matches_rule_rechecks_denylist_and_never_crosses_kinds() {
        let proj = "/tmp/my-app";
        let req = |tool: &'static str, input: Value| {
            (tool, input)
        };
        let check = |rk: &str, rp: &str, tool: &str, input: &Value| {
            matches_rule(rk, rp, &ApprovalRequestShape { tool, input, project_path: proj, hard_limits: &[] })
        };
        // Command prefix rule re-checks denylist on every request
        assert!(check("command", "git status", "Bash", &json!({"command": "git status --short"})));
        assert!(!check("command", "git status", "Bash", &json!({"command": "git status; rm -rf x"})));
        assert!(!check("command", "git status", "Bash", &json!({"command": "git status -f"})));
        assert!(!check("command", "git status", "Bash", &json!({"command": "git push --force"})));
        // Kind mismatch NEVER matches
        let (_t, edit_in) = req("Edit", json!({"file_path": "/tmp/my-app/src/a.ts"}));
        assert!(!check("command", "git status", "Edit", &edit_in));
        assert!(!check("file_edit", "src/", "Bash", &json!({"command": "git status"})));
        assert!(!check("collab:create", "create", SESSION_COLLAB_TOOL, &json!({"kind": "pair_limit"})));
        // Folder containment: top-level covers only top-level, subfolder covers nested
        assert!(check("file_edit", "src/", "Edit", &json!({"file_path": "/tmp/my-app/src/sub/a.ts"})));
        assert!(!check("file_edit", "src/", "Edit", &json!({"file_path": "/tmp/my-app/src/.env"})));
        assert!(check("file_edit", "", "Write", &json!({"file_path": "/tmp/my-app/a.md"})));
        assert!(!check("file_edit", "", "Write", &json!({"file_path": "/tmp/my-app/src/a.md"})));
    }

    #[test]
    fn human_only_recording_tally_suggest_and_enabled_switch() {
        let db = test_db();
        let input = json!({"command": "git status"});
        let req = RememberRequest {
            tool: "Bash",
            input: &input,
            project_path: "/tmp/app",
            project_name: "app",
            hard_limits: &[],
        };
        // Off by default: no offer, no rule recorded
        assert_eq!(offer_for_db(&db, &req), None);
        assert_eq!(record_answer_db(&db, &req, true, true, "ws", 100), None);

        set_enabled(&db, true);
        // Non-person origins NEVER create rules or bump tallies
        for bad_origin in ["assistant", "scheduler", "extension", "system", ""] {
            assert_eq!(record_answer_db(&db, &req, true, true, bad_origin, 100), None);
        }
        assert_eq!(offer_for_db(&db, &req), Some(json!({"label": "Run `git status`", "suggest": false})));

        // 3 manual human approvals -> 4th card suggests remembering
        for i in 1..=3 {
            assert_eq!(record_answer_db(&db, &req, true, false, "ws", 100 + i), None);
            let expected_suggest = i >= 3;
            assert_eq!(
                offer_for_db(&db, &req),
                Some(json!({"label": "Run `git status`", "suggest": expected_suggest}))
            );
        }

        // Human press with remember=true creates rule with created_via="chat" (or "assistant_card"/"telegram")
        let (rule_id, created) = record_answer_db(&db, &req, true, true, "ws", 200).unwrap();
        assert!(created);
        let via: String = db
            .query_row("SELECT created_via FROM approval_rules WHERE id=?1", [&rule_id], |r| r.get(0))
            .unwrap();
        assert_eq!(via, "chat");

        // Matching increments use_count and skips on extension turn or disabled switch
        let matched = rule_for_db(&db, &req, false, 300).unwrap();
        assert_eq!(matched.id, rule_id);
        let count: i64 = db
            .query_row("SELECT use_count FROM approval_rules WHERE id=?1", [&rule_id], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(rule_for_db(&db, &req, true, 301), None);

        set_enabled(&db, false);
        assert_eq!(rule_for_db(&db, &req, false, 302), None);
        assert_eq!(offer_for_db(&db, &req), None);
    }

    #[test]
    fn codex_approval_input_redacts_and_caps_each_field_before_any_reader() {
        let sk = format!("sk-{}", "A".repeat(24));
        let raw = json!({
            "command": "/bin/bash -lc 'rm -rf /'",
            "commandActions": [{"type": "unknown", "command": format!("rm -rf / --token=abcdefghijklmnopqrst {sk}")}],
            "reason": format!("api_key: {} {}", "k".repeat(20), "a".repeat(8193)),
            "itemId": "i-1",
        });
        let norm = codex_approval_input("item/commandExecution/requestApproval", &raw);
        assert_eq!(norm["command"], json!("rm -rf / --token=*** sk-***"));
        let reason = norm["reason"].as_str().unwrap();
        assert!(reason.starts_with("api_key: *** aaaa"), "{reason:.40}");
        // "api_key: *** " is 13 units, so 8192 - 13 a's are kept and 14 units are cut.
        assert!(reason.ends_with(&format!("{}… [truncated 14 chars]", "a".repeat(20))), "{}", reason.chars().rev().take(60).collect::<String>());
        // `commandActions` present but not a list: the raw command, never the legacy `parsedCmd`.
        let odd = json!({"command": "ls", "commandActions": {"x": 1}, "parsedCmd": [{"cmd": "other"}]});
        assert_eq!(codex_approval_input("execCommandApproval", &odd), json!({"command": "ls"}));
        // Any other request is redacted whole, keeping its shape.
        assert_eq!(codex_approval_input("other", &json!({"password": "abcdefghijklmnop", "n": 1})), json!({"password": "***", "n": 1}));
    }

    #[test]
    fn codex_approval_input_skips_actions_javascript_trim_finds_empty() {
        let cmd = "item/commandExecution/requestApproval";
        // A BOM-only action is blank to JavaScript's trim(): the raw command stands.
        let bom = json!({"command": "make", "commandActions": [{"type": "unknown", "command": "\u{FEFF}"}]});
        assert_eq!(codex_approval_input(cmd, &bom), json!({"command": "make"}));
        // U+0085 is not space to JavaScript: the action is kept, byte for byte.
        let nel = json!({"command": "make", "commandActions": [{"type": "unknown", "command": "\u{85}"}]});
        assert_eq!(codex_approval_input(cmd, &nel), json!({"command": "\u{85}"}));
        // The legacy frame: argv beside `parsedCmd`.
        let legacy_bom = json!({"command": ["make", "all"], "parsedCmd": [{"cmd": "\u{FEFF} "}]});
        assert_eq!(codex_approval_input("execCommandApproval", &legacy_bom), json!({"command": "make all"}));
        let legacy_nel = json!({"command": ["make"], "parsedCmd": [{"cmd": " \u{85}"}, {"cmd": "ls"}]});
        assert_eq!(codex_approval_input("execCommandApproval", &legacy_nel), json!({"command": " \u{85}\nls"}));
        // Words split as JavaScript's trim() and `\S` split them.
        assert_eq!(command_words(Some(&json!("\u{FEFF}git status\u{FEFF}"))), Some(vec!["git".into(), "status".into()]));
        assert_eq!(command_words(Some(&json!("git\u{85}status"))), Some(vec!["git\u{85}status".into()]));
    }

    #[test]
    fn codex_approval_input_unwraps_actions_and_person_origins_record_created_via() {
        // Codex wrapped /bin/bash -lc with commandActions unwraps so git status can be remembered
        let raw_cmd = json!({
            "command": "/bin/bash -lc 'git status --short'",
            "commandActions": [{"type": "unknown", "command": "git status --short"}],
            "cwd": "/tmp/app",
            "reason": "check status",
            "itemId": "i-1",
            "threadId": "t-1"
        });
        let norm = codex_approval_input("item/commandExecution/requestApproval", &raw_cmd);
        assert_eq!(
            norm,
            json!({"command": "git status --short", "cwd": "/tmp/app", "reason": "check status"})
        );
        let pat = approval_pattern_for(&ApprovalRequestShape {
            tool: "Bash",
            input: &norm,
            project_path: "/tmp/app",
            hard_limits: &[],
        })
        .unwrap();
        assert_eq!(pat.kind, "command");
        assert_eq!(pat.pattern, "git status");

        // Legacy applyPatchApproval extracts fileChanges keys into `files`
        let raw_patch = json!({
            "fileChanges": {"/tmp/app/src/a.rs": {"type": "update"}, "/tmp/app/src/b.rs": {"type": "update"}},
            "reason": "fix",
            "grantRoot": "/tmp/app"
        });
        let norm_patch = codex_approval_input("applyPatchApproval", &raw_patch);
        let edit_pat = approval_pattern_for(&ApprovalRequestShape {
            tool: "Edit",
            input: &norm_patch,
            project_path: "/tmp/app",
            hard_limits: &[],
        })
        .unwrap();
        assert_eq!(edit_pat.kind, "file_edit");
        assert_eq!(edit_pat.pattern, "src/");

        // assistant_card and telegram origins record their exact created_via
        let db = test_db();
        set_enabled(&db, true);
        let req1 = RememberRequest { tool: "Bash", input: &norm, project_path: "/tmp/app", project_name: "app", hard_limits: &[] };
        let (id1, created1) = record_answer_db(&db, &req1, true, true, "assistant_card", 500).unwrap();
        assert!(created1);
        let via1: String = db.query_row("SELECT created_via FROM approval_rules WHERE id=?1", [&id1], |r| r.get(0)).unwrap();
        assert_eq!(via1, "assistant_card");

        let req2 = RememberRequest { tool: "Edit", input: &norm_patch, project_path: "/tmp/app", project_name: "app", hard_limits: &[] };
        let (id2, created2) = record_answer_db(&db, &req2, true, true, "telegram", 501).unwrap();
        assert!(created2);
        let via2: String = db.query_row("SELECT created_via FROM approval_rules WHERE id=?1", [&id2], |r| r.get(0)).unwrap();
        assert_eq!(via2, "telegram");
    }
}
