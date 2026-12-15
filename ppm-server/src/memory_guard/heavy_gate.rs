//! Heavy-command gate for Claude `PreToolUse` shell hooks
//! (`src/services/memory-guard/heavy-command-gate.ts`).

use super::config::{below_free_gb, fmt_gb_number, memory_guard_settings};
use crate::{api, metrics::read_system_commit, Server};
use regex::Regex;
use rusqlite::OptionalExtension;
use serde_json::Value;
use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::sync::{watch, Mutex};

/// Seconds the CLI waits for a shell call's `PreToolUse` hook in bypass mode.
pub const SHELL_GATE_HOOK_TIMEOUT_SECONDS: u64 = 600;
/// How long a command waits for another heavy job to finish before it is refused.
pub const HEAVY_QUEUE_WAIT_MS: i64 = 5 * 60_000;
pub const HEAVY_QUEUE_POLL_MS: i64 = 15_000;
/// Lease held after allowing a heavy command while its processes start up.
pub const LEASE_MS: i64 = 30_000;

pub fn is_shell_tool(tool_name: &str) -> bool {
    matches!(tool_name, "Bash" | "PowerShell")
}

pub fn shell_command_from_input(tool_input: &Value) -> Option<&str> {
    tool_input.get("command").and_then(Value::as_str)
}

/// One simple command: its words with the quotes taken off, and which of them began with a quote.
struct Segment {
    words: Vec<String>,
    quoted: Vec<bool>,
}

/// Splits a shell command line into simple commands at `&&`, `||`, `;`, `|` and newlines outside
/// quotes, unquoting each word (`commandSegments`).
#[allow(dead_code)]
pub fn command_segments(command: &str) -> Vec<Vec<String>> {
    split_command(command).into_iter().map(|s| s.words).collect()
}

/// `$name` (a PowerShell variable; `:` allowed for scopes).
fn is_ps_variable(w: &str) -> bool {
    let Some(rest) = w.strip_prefix('$') else { return false };
    let mut chars = rest.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':')
}

/// `$name=` exactly: a PowerShell assignment whose value starts here.
fn is_ps_assign_prefix(w: &str) -> bool {
    w.strip_suffix('=').is_some_and(is_ps_variable)
}

#[derive(Default)]
struct Splitter {
    segments: Vec<Segment>,
    words: Vec<String>,
    quoted: Vec<bool>,
    word: String,
    in_word: bool,
    word_quoted: bool,
}

impl Splitter {
    fn end_word(&mut self) {
        if self.in_word {
            self.words.push(std::mem::take(&mut self.word));
            self.quoted.push(self.word_quoted);
        }
        self.word.clear();
        self.in_word = false;
        self.word_quoted = false;
    }
    fn end_segment(&mut self) {
        self.end_word();
        let words = std::mem::take(&mut self.words);
        let quoted = std::mem::take(&mut self.quoted);
        if !words.is_empty() {
            self.segments.push(Segment { words, quoted });
        }
    }
}

fn split_command(command: &str) -> Vec<Segment> {
    let mut sp = Splitter::default();
    let mut quote: Option<char> = None;
    let chars: Vec<char> = command.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else {
                sp.word.push(c);
            }
            continue;
        }
        if c == '"' || c == '\'' {
            // A word that starts quoted, or a PowerShell `$x="…"` whose value is: a string, not a command.
            if !sp.in_word || is_ps_assign_prefix(&sp.word) {
                sp.word_quoted = true;
            }
            quote = Some(c);
            sp.in_word = true;
            continue;
        }
        if c == '\n' || c == ';' || c == '|' || (c == '&' && chars.get(i) == Some(&'&')) {
            sp.end_segment();
            if (c == '&' || c == '|') && chars.get(i) == Some(&c) {
                i += 1;
            }
            continue;
        }
        if c.is_whitespace() {
            sp.end_word();
            continue;
        }
        sp.word.push(c);
        sp.in_word = true;
    }
    sp.end_segment();
    sp.segments
}

/// A program's own name: the last path part, lowercased, `.exe`/`.cmd`/`.js` and the like dropped, and the
/// parentheses of a group around it (`$out = (node …) 2>&1`, `(npx tsc)`).
fn program_name(w: &str) -> String {
    let lower = w.to_ascii_lowercase();
    let lower = lower.trim_start_matches('(').trim_end_matches(')');
    let base = match lower.rfind(['/', '\\']) {
        Some(idx) => lower.get(idx + 1..).unwrap_or(""),
        None => lower,
    };
    for ext in [".exe", ".cmd", ".bat", ".ps1", ".cjs", ".mjs", ".js"] {
        if let Some(stem) = base.strip_suffix(ext) {
            return stem.to_owned();
        }
    }
    base.to_owned()
}

/// A group's closing parenthesis stuck to the last word: `(node …/tsc)`, `(cd web && <runner> test)`.
fn ungrouped(w: &str) -> &str {
    w.trim_end_matches(')')
}

fn is_wrapper(p: &str) -> bool {
    matches!(
        p,
        "npx" | "pnpx" | "bunx" | "time" | "nice" | "env" | "command" | "exec" | "&" | "call" | "start" | "sudo" | "doas"
    )
}

fn is_wrapper_with_value(p: &str) -> bool {
    matches!(p, "timeout" | "gtimeout")
}

fn is_runner_with_exec(p: &str) -> bool {
    matches!(p, "pnpm" | "yarn" | "npm")
}

fn is_heavy_tool(p: &str) -> bool {
    matches!(p, "jest" | "vitest" | "tsc" | "vue-tsc" | "pytest" | "mocha" | "ava")
}

fn is_script_goal(goal: &str) -> bool {
    const GOALS: &[&str] = &[
        "test", "build", "typecheck", "type-check", "tsc", "e2e", "lint", "jest", "vitest",
    ];
    let first = goal.split([':', '-']).next().unwrap_or("");
    GOALS.contains(&first) || GOALS.contains(&goal)
}

fn is_runner_flag_with_value(flag: &str) -> bool {
    matches!(
        flag,
        "--prefix" | "--filter" | "-F" | "--cwd" | "-C" | "--dir" | "--workspace" | "-w"
    )
}

/// Watch flags. `-w` only for `tsc`: for jest it is `--maxWorkers`, exactly the flag of a heavy run.
fn watching_for(prog: &str, rest: &[String]) -> bool {
    rest.iter().any(|word| {
        let w = ungrouped(word);
        let lw = w.to_ascii_lowercase();
        matches!(
            lw.as_str(),
            "--watch" | "--watchall" | "watch" | "serve" | "dev" | "--serve" | "dev-server"
        ) || ((prog == "tsc" || prog == "vue-tsc") && w == "-w")
    })
}

/// Package runners whose `-p <package>` names what to install, not the command (`npx -p typescript tsc`).
fn is_package_runner(p: &str) -> bool {
    matches!(p, "npx" | "pnpx" | "bunx")
}

fn is_package_runner_flag_with_value(a: &str) -> bool {
    matches!(a, "-p" | "--package")
}

/// node's and bun's own options that take the next word as their value, skipped to reach the script:
/// `node --max-old-space-size=4096 …/tsc` is how chats run a type check with a bigger heap.
fn runtime_flag_with_value(prog: &str, a: &str) -> bool {
    if prog == "node" {
        matches!(
            a,
            "-r" | "--require" | "--import" | "--loader" | "--experimental-loader" | "-C" | "--conditions" | "--title"
                | "--env-file" | "--env-file-if-exists" | "--input-type" | "--disable-warning" | "--watch-path"
                | "--inspect-port" | "--unhandled-rejections" | "--redirect-warnings"
        )
    } else {
        matches!(a, "-r" | "--preload" | "--cwd" | "--env-file" | "--tsconfig-override")
    }
}

/// Options after which no script file runs: inline code, a syntax check, a version or help query.
fn runtime_no_script(prog: &str, name: &str) -> bool {
    if prog == "node" {
        matches!(
            name,
            "-e" | "--eval" | "-p" | "--print" | "-pe" | "-c" | "--check" | "-v" | "--version" | "-h" | "--help" | "-i"
                | "--interactive"
        )
    } else {
        matches!(name, "-e" | "--eval" | "-p" | "--print" | "-v" | "--version" | "-h" | "--help")
    }
}

/// Shells whose `-c "<command>"` is itself a command line to look into.
fn is_shell(p: &str) -> bool {
    matches!(p, "sh" | "bash" | "zsh" | "dash" | "ash")
}

/// A short-option cluster carrying `-c`: `-c`, `-lc`, `-ec`.
fn is_shell_command_flag(a: &str) -> bool {
    a.strip_prefix('-')
        .is_some_and(|r| !r.is_empty() && r.contains('c') && r.chars().all(|c| c.is_ascii_alphabetic()))
}

/// sh/bash options that take the next word as their value: `-o pipefail`, and any cluster ending in `o`
/// (`-euo pipefail`), `-O`/`+O` shopt names, `--rcfile`, `--init-file`.
fn is_shell_flag_with_value(a: &str) -> bool {
    let cluster = a.strip_prefix('-').or_else(|| a.strip_prefix('+')).is_some_and(|r| {
        (r.ends_with('o') || r.ends_with('O')) && r.chars().all(|c| c.is_ascii_alphabetic())
    });
    cluster || a == "--rcfile" || a == "--init-file"
}

fn is_powershell(p: &str) -> bool {
    matches!(p, "powershell" | "pwsh")
}

/// PowerShell takes any unambiguous prefix of a parameter's name, so `-exec bypass` is `-ExecutionPolicy Bypass`.
fn is_powershell_command_flag(name: &str) -> bool {
    name == "c" || (name.len() >= 3 && "command".starts_with(name))
}

fn is_powershell_flag_with_value(name: &str) -> bool {
    const PARAMS: &[&str] = &[
        "executionpolicy", "workingdirectory", "windowstyle", "inputformat", "outputformat", "configurationname",
        "settingsfile",
    ];
    matches!(name, "ep" | "ex" | "wd" | "w" | "if" | "of") || (name.len() >= 2 && PARAMS.iter().any(|p| p.starts_with(name)))
}

enum RuntimeScript<'a> {
    /// No script file runs (`node -e …`, `bun --print …`, `node --version`): a path in the inline code is not a tool
    /// being run.
    Inline,
    /// Nothing follows the options (a bare `node`).
    Nothing,
    Script { script: &'a str, rest: &'a [String], watching: bool },
}

/// The script a `node`/`bun` command runs and the words after it, past the runtime's own options, and whether one of
/// those options is a watch mode (`node --watch`, `bun --hot`).
fn runtime_script<'a>(prog: &str, args: &'a [String]) -> RuntimeScript<'a> {
    let mut watching = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            return match args.get(i + 1) {
                Some(script) => RuntimeScript::Script { script, rest: &args[i + 2..], watching },
                None => RuntimeScript::Nothing,
            };
        }
        if !a.starts_with('-') {
            return RuntimeScript::Script { script: a, rest: &args[i + 1..], watching };
        }
        let name = a.split('=').next().unwrap_or(a);
        if runtime_no_script(prog, name) {
            return RuntimeScript::Inline;
        }
        if matches!(name, "--watch" | "--watch-path" | "--hot") {
            watching = true;
        }
        if runtime_flag_with_value(prog, a) {
            i += 1;
        }
        i += 1;
    }
    RuntimeScript::Nothing
}

/// Where the command a shell is handed starts: the word after `sh -c`, past the shell's options. `None` when it runs a
/// script file (`bash ./x.sh -c …`) or nothing.
fn shell_command_at(args: &[String]) -> Option<usize> {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if is_shell_flag_with_value(a) {
            i += 2;
            continue;
        }
        if is_shell_command_flag(a) {
            return Some(i + 1);
        }
        if a.starts_with('-') || a.starts_with('+') {
            i += 1;
            continue;
        }
        return None;
    }
    None
}

/// The words after `powershell -Command` (`pwsh -File x.ps1` runs a script file).
fn powershell_command_at(args: &[String]) -> Option<usize> {
    let mut i = 0;
    while i < args.len() {
        let name = args[i].strip_prefix('-')?.to_ascii_lowercase();
        if is_powershell_command_flag(&name) {
            return Some(i + 1);
        }
        if is_powershell_flag_with_value(&name) {
            i += 1;
        }
        i += 1;
    }
    None
}

/// The words after `cmd /c` or `/k`.
fn cmd_command_at(args: &[String]) -> Option<usize> {
    for (i, a) in args.iter().enumerate() {
        let a = a.to_ascii_lowercase();
        if a == "/c" || a == "/k" {
            return Some(i + 1);
        }
        if !a.starts_with('/') {
            return None;
        }
    }
    None
}

fn is_leading_env_assign(w: &str) -> bool {
    if w.as_bytes()
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"$env:"))
    {
        return true;
    }
    let Some((lhs, _)) = w.split_once('=') else {
        return false;
    };
    let mut chars = lhs.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn node_script_tsc_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"/typescript/(bin/tsc|lib/tsc\.js)$|/\.bin/tsc$").expect("node_script_tsc_re"))
}

fn node_script_runner_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"/(jest|jest-cli)/bin/jest|/vitest/vitest\.mjs|/\.bin/(jest|vitest)$").expect("node_script_runner_re")
    })
}

fn node_script_bundler_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"/(vite/bin/vite|next/dist/bin/next|webpack(-cli)?/bin/[^/]+)")
            .expect("node_script_bundler_re")
    })
}

fn node_script_playwright_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"playwright/cli\.js$|/\.bin/playwright$").expect("node_script_playwright_re")
    })
}

/// Whether one simple command starts a heavy job (`isHeavySegment`; TS 493c42e88, 6c1c26157, 091232d52).
#[allow(dead_code)]
pub fn is_heavy_segment(words: &[String]) -> bool {
    is_heavy_words(words, &[])
}

fn is_heavy_words(words: &[String], quoted: &[bool]) -> bool {
    let q = |i: usize| quoted.get(i).copied().unwrap_or(false);
    let mut i = 0;
    let mut first: Option<String> = None;
    // Leading assignments: `FOO=1`, `$env:NODE_OPTIONS=…`, `export X=…`, `cross-env A=B`, and PowerShell's
    // `$out = node …` / `$out=node …`, which keeps a command's output in a variable. A quoted word there is a string,
    // not a command (`$tool = "tsc"`): running one takes `&`.
    loop {
        let Some(w) = words.get(i) else {
            return false;
        };
        if is_leading_env_assign(w) {
            i += 1;
            continue;
        }
        if is_ps_variable(w) && words.get(i + 1).map(String::as_str) == Some("=") {
            if q(i + 2) {
                return false;
            }
            i += 2;
            continue;
        }
        if let Some((_, value)) = w.split_once('=').filter(|(var, value)| is_ps_variable(var) && !value.is_empty()) {
            if q(i) {
                return false;
            }
            first = Some(value.to_owned());
            break;
        }
        let pn = program_name(w);
        if w == "export" || w == "set" || pn == "cross-env" || pn == "dotenv" || w == "--" {
            i += 1;
            continue;
        }
        break;
    }
    let mut prog = program_name(first.as_deref().unwrap_or(&words[i]));
    let mut rest: &[String] = &words[i + 1..];
    loop {
        if prog == "bun" && rest.first().map(String::as_str) == Some("x") && rest.len() > 1 {
            // `bun x tsc` is `bunx tsc`.
            prog = "bunx".into();
            rest = &rest[1..];
        } else if is_wrapper(&prog) && !rest.is_empty() {
            let package_runner = is_package_runner(&prog);
            while rest.len() > 1 && rest[0].starts_with('-') {
                let skip = if package_runner && is_package_runner_flag_with_value(&rest[0]) { 2 } else { 1 };
                rest = &rest[skip.min(rest.len())..];
            }
            let Some(next) = rest.first() else {
                return false;
            };
            prog = program_name(next);
            rest = &rest[1..];
        } else if is_wrapper_with_value(&prog) && rest.len() > 1 {
            while rest.len() > 2 && rest[0].starts_with('-') {
                rest = &rest[1..];
            }
            prog = program_name(&rest[1]);
            rest = &rest[2..];
        } else {
            break;
        }
    }
    if is_runner_with_exec(&prog) && rest.len() > 1 && (rest[0] == "exec" || rest[0] == "dlx") {
        // Past `-p <package>` / `--package=…` and `--`: `npm exec -p typescript -- tsc`.
        let mut args = &rest[1..];
        while args.len() > 1 && args[0].starts_with('-') {
            let a = args[0].as_str();
            let skip = if is_package_runner_flag_with_value(a) { 2 } else { 1 };
            args = &args[skip.min(args.len())..];
            if a == "--" {
                break;
            }
        }
        let Some(next) = args.first() else {
            return false;
        };
        prog = program_name(next);
        rest = &args[1..];
    }
    // A command line handed to another shell (`sh -c "…"`, `cmd /c "…"`, `powershell -NoProfile -Command "…"`): the
    // job is that command line. One quoted word is a command line of its own; several words are already one simple
    // command (this line's operators split them), and are read as words, quotes kept, so a commit message holding a
    // separator after `cmd /c git commit -m` stays a commit, and a quoted node path with a space stays whole.
    let shell = is_shell(&prog);
    let at = if shell {
        Some(shell_command_at(rest))
    } else if is_powershell(&prog) {
        Some(powershell_command_at(rest))
    } else if prog == "cmd" {
        Some(cmd_command_at(rest))
    } else {
        None
    };
    if let Some(at) = at {
        let Some(at) = at.filter(|&a| a < rest.len()) else {
            return false;
        };
        if shell || at == rest.len() - 1 {
            return is_heavy_command(&rest[at]);
        }
        // `rest` is always a tail of `words`, so its quote marks are the same tail of `quoted`.
        let offset = words.len() - rest.len() + at;
        let rest_quoted: Vec<bool> = (offset..words.len()).map(q).collect();
        return is_heavy_words(&rest[at..], &rest_quoted);
    }
    let watching = watching_for(&prog, rest);
    if prog == "node" || prog == "bun" {
        // `node [options] node_modules/jest/bin/jest.js …`: the script names the tool.
        let (script, args, runtime_watching) = match runtime_script(&prog, rest) {
            RuntimeScript::Inline => return false,
            RuntimeScript::Nothing => ("", &[][..], false),
            RuntimeScript::Script { script, rest, watching } => (script, rest, watching),
        };
        let script = ungrouped(script).to_ascii_lowercase().replace('\\', "/");
        let watching_tool = |tool: &str| runtime_watching || watching_for(tool, args);
        if prog == "node" || script.contains('/') {
            if node_script_tsc_re().is_match(&script) {
                return !watching_tool("tsc");
            }
            if node_script_runner_re().is_match(&script) {
                return !watching_tool(&prog);
            }
            if node_script_bundler_re().is_match(&script) {
                return args.iter().any(|w| w == "build") || (script.contains("webpack") && !watching_tool(&prog));
            }
            if node_script_playwright_re().is_match(&script) {
                return args.first().map(String::as_str) == Some("test");
            }
            if prog == "node" {
                return false;
            }
        }
    }
    if is_heavy_tool(&prog) {
        return !watching;
    }
    if prog == "webpack" || prog == "webpack-cli" {
        return !watching;
    }
    if matches!(prog.as_str(), "vite" | "next" | "nuxt" | "astro") {
        return rest.first().map(String::as_str) == Some("build");
    }
    if prog == "playwright" {
        return rest.first().map(String::as_str) == Some("test");
    }
    if prog == "cypress" {
        return rest.first().map(String::as_str) == Some("run");
    }
    if prog == "nx" {
        return matches!(
            rest.first().map(String::as_str),
            Some("run-many" | "affected" | "test" | "build" | "e2e")
        );
    }
    if matches!(prog.as_str(), "npm" | "pnpm" | "yarn" | "bun") {
        // Past the runner's own flags (`-r`, `--filter web`, `--prefix web`) and `yarn workspace <name>`.
        let mut args = rest;
        while let Some(a) = args.first() {
            if is_runner_flag_with_value(a) {
                args = if args.len() >= 2 { &args[2..] } else { &[] };
                continue;
            }
            if a.starts_with('-') {
                args = &args[1..];
                continue;
            }
            if prog == "yarn" && a == "workspace" {
                args = if args.len() >= 2 { &args[2..] } else { &[] };
                continue;
            }
            if a == "run" || a == "run-script" {
                args = &args[1..];
                continue;
            }
            break;
        }
        let goal = args
            .first()
            .map(|s| ungrouped(s).to_ascii_lowercase())
            .unwrap_or_default();
        if prog == "bun" && goal == "test" {
            return !watching;
        }
        if is_script_goal(&goal) || is_heavy_tool(&goal) {
            return !watching;
        }
        return false;
    }
    if matches!(prog.as_str(), "docker" | "docker-compose" | "podman") {
        if prog == "docker-compose" {
            return matches!(rest.first().map(String::as_str), Some("up" | "run" | "build"));
        }
        if matches!(rest.first().map(String::as_str), Some("run" | "build")) {
            return true;
        }
        return rest.first().map(String::as_str) == Some("compose")
            && matches!(rest.get(1).map(String::as_str), Some("up" | "run" | "build"));
    }
    if prog == "cargo" || prog == "dotnet" {
        return matches!(rest.first().map(String::as_str), Some("build" | "test"));
    }
    if prog == "mvn" || prog == "mvnw" {
        return rest
            .iter()
            .any(|w| matches!(w.as_str(), "test" | "package" | "install" | "verify" | "compile"));
    }
    if prog == "gradle" || prog == "gradlew" {
        return rest
            .iter()
            .any(|w| matches!(w.as_str(), "test" | "build" | "assemble" | "check"));
    }
    if matches!(prog.as_str(), "python" | "python3" | "py") {
        return rest.first().map(String::as_str) == Some("-m")
            && rest.get(1).map(String::as_str) == Some("pytest");
    }
    false
}

/// Whether a shell command starts a heavy job in any of its simple commands (`isHeavyCommand`).
pub fn is_heavy_command(command: &str) -> bool {
    split_command(command).iter().any(|seg| is_heavy_words(&seg.words, &seg.quoted))
}

fn heavy_process_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let pattern = [
            r"[\\/](jest|jest-cli)[\\/]bin[\\/]jest(\.js)?\b",
            r"[\\/]\.bin[\\/]jest(\.cmd)?\b",
            r"[\\/]vitest[\\/]vitest\.mjs\b",
            r"[\\/]\.bin[\\/]vitest(\.cmd)?\b",
            r"[\\/]typescript[\\/]bin[\\/]tsc\b",
            r"[\\/]typescript[\\/]lib[\\/]tsc\.js\b",
            r"[\\/]\.bin[\\/]tsc(\.cmd)?\b",
            r"[\\/]vue-tsc[\\/]bin[\\/]",
            r#"[\\/]vite[\\/]bin[\\/]vite\.js["\s]+build\b"#,
            r#"[\\/]next[\\/]dist[\\/]bin[\\/]next["\s]+build\b"#,
            r"[\\/]webpack(-cli)?[\\/]bin[\\/]",
            r#"playwright[\\/]cli\.js["\s]+test\b"#,
            r#"[\\/]\.bin[\\/]playwright(\.cmd)?["\s]+test\b"#,
            r#"\bbun(\.exe)?"?\s+test\b"#,
            r"[\\/]pytest(\.exe)?\b",
            r#"^"?pytest\b"#,
            r#"python[0-9.]*(\.exe)?"?\s+-m\s+pytest\b"#,
            r#"[\\/]cypress(\.cmd)?"?\s+run\b"#,
        ]
        .join("|");
        Regex::new(&format!("(?i){pattern}")).expect("heavy_process_re")
    })
}

fn not_heavy_process_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)@playwright[\\/]mcp|playwright-mcp|(^|\s)(--watch|--watchAll|watch|serve|dev|--serve)(\s|$)|webpack-dev-server|[\\/](typescript[\\/]bin[\\/]tsc|typescript[\\/]lib[\\/]tsc\.js|\.bin[\\/]tsc)\S*.*\s-w(\s|$)",
        )
        .expect("not_heavy_process_re")
    })
}

/// Whether a running process command line represents an active heavy job (`isHeavyProcess`).
pub fn is_heavy_process(cmdline: &str) -> bool {
    heavy_process_re().is_match(cmdline) && !not_heavy_process_re().is_match(cmdline)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcLine {
    pub pid: u32,
    /// Parent process id; 0 when the platform did not say.
    pub ppid: u32,
    /// When the process started, in the platform's own unit (Linux: clock ticks since boot, Windows: 100 ns since
    /// 1601); only compared between processes of one list. 0 when unknown.
    pub start: u64,
    pub cmdline: String,
}

/// What the gate weighs a heavy command against (ppm-rs only: `ai.heavy_jobs_max`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GateLimits {
    /// `ai.heavy_gate_enabled`: off = a heavy command never waits for other heavy jobs (only the low-memory hold applies).
    pub enabled: bool,
    /// Under this much free memory (GB) a heavy command is refused (`ai.memory_block_free_gb`).
    pub block_gb: f64,
    /// Under this much free memory (GB) heavy jobs run one at a time (`ai.memory_warn_free_gb`).
    pub warn_gb: f64,
    /// Most heavy jobs at once while memory is at or above `warn_gb` (`ai.heavy_jobs_max`); 1 = one at a time,
    /// 0 = no limit.
    pub max_jobs: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateVerdict {
    Allow,
    Wait(Vec<ProcLine>),
    Deny(String),
}

fn short_cmd(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() > 120 {
        format!("{}…", chars[..117].iter().collect::<String>())
    } else {
        s.to_owned()
    }
}

fn fmt_gb1(mb: i64) -> String {
    format!("{:.1}", mb as f64 / 1024.0)
}

/// Pure gate decision (`decideHeavyGate`, with ppm-rs's `ai.heavy_jobs_max`).
///
/// With the queue off (`limits.enabled` false) only the low-memory hold applies. With it on:
/// `running` holds one entry per running heavy *job* (see [`filter_running_heavy_processes`]) and `leases` the
/// commands allowed in the last `LEASE_MS` whose processes may not show yet; each counts as one job. A job may start
/// while `running + leases` is under `max_jobs` (0 = no limit), but only with free memory at or above the warn threshold: under it
/// (or with the free figure unknown) the old rule holds and a job starts only when nothing else runs.
pub fn decide_heavy_gate(
    command: &str,
    free_mb: Option<i64>,
    limits: GateLimits,
    running: &[ProcLine],
    leases: usize,
    waited_ms: i64,
) -> GateVerdict {
    if !is_heavy_command(command) {
        return GateVerdict::Allow;
    }
    if let Some(mb) = free_mb {
        if below_free_gb(mb, limits.block_gb) {
            return GateVerdict::Deny(format!(
                "PPM held this command: the machine has only {} GB of memory free (under {} GB), and heavy jobs \
                 (tests, type checks, builds, e2e) are not started until memory comes back. Do not wait for it with a loop, a \
                 sleep or a background watcher: that keeps this chat's process, about 1.2 GB. Call memory_wait with the free GB \
                 this job needs and end your turn, and PPM wakes you once it is free (without that tool, end your turn and say \
                 what is waiting). Or run less at once (for jest: --maxWorkers=1, and no --max-old-space-size above 4096).",
                fmt_gb1(mb),
                fmt_gb_number(limits.block_gb)
            ));
        }
    }
    if !limits.enabled {
        return GateVerdict::Allow;
    }
    let max_jobs = limits.max_jobs;
    let roomy = free_mb.is_some_and(|mb| !below_free_gb(mb, limits.warn_gb));
    let allowed = match (roomy, max_jobs) {
        (false, _) => 1,
        (true, 0) => usize::MAX,
        (true, n) => n,
    };
    let jobs = running.len() + leases;
    if jobs < allowed {
        return GateVerdict::Allow;
    }
    if waited_ms < HEAVY_QUEUE_WAIT_MS {
        return GateVerdict::Wait(running.to_vec());
    }
    let what = if !running.is_empty() {
        let names = running
            .iter()
            .take(3)
            .map(|p| format!("pid {}: {}", p.pid, short_cmd(&p.cmdline)))
            .collect::<Vec<_>>()
            .join("; ");
        format!("{names} is")
    } else {
        "a heavy command another chat just started is".into()
    };
    let rule = if max_jobs == 1 {
        "only one heavy job (tests, type checks, builds, e2e) runs on this machine at a time".to_owned()
    } else if !roomy {
        format!(
            "{jobs} heavy job{} already running, and with free memory under {} GB only one heavy job (tests, type checks, \
             builds, e2e) runs at a time",
            if jobs == 1 { "" } else { "s" },
            fmt_gb_number(limits.warn_gb)
        )
    } else {
        format!(
            "{jobs} heavy jobs (tests, type checks, builds, e2e) already running, the most this machine allows at once \
             (Settings → AI Provider → Heavy jobs at once, now {max_jobs})"
        )
    };
    let mins = (waited_ms as f64 / 60_000.0).round() as i64;
    GateVerdict::Deny(format!(
        "PPM held this command: {rule}, and {what} still running after {mins} min. Try again once one has finished."
    ))
}

/// Every running process's command line (`listCommandLines`).
/// - Linux: `/proc/<pid>/cmdline`
/// - Windows: native `NtQuerySystemInformation(5)` + `NtQueryInformationProcess(ProcessCommandLineInformation)`
/// - macOS: `ps -axo pid=,command=`
pub fn list_command_lines() -> Vec<ProcLine> {
    #[cfg(target_os = "linux")]
    {
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return out;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(pid) = name.parse::<u32>() else {
                continue;
            };
            let Ok(bytes) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
                continue;
            };
            if bytes.is_empty() {
                continue;
            }
            let cmdline = bytes
                .split(|&b| b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8_lossy(s))
                .collect::<Vec<_>>()
                .join(" ");
            if !cmdline.is_empty() {
                let (ppid, start) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                    .ok()
                    .and_then(|stat| ppid_and_start_from_proc_stat(&stat))
                    .unwrap_or((0, 0));
                out.push(ProcLine { pid, ppid, start, cmdline });
            }
        }
        out
    }
    #[cfg(windows)]
    {
        let Some(list) = crate::metrics_full::win_collect::read_windows_full_process_list() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for p in list {
            let Ok(pid) = u32::try_from(p.pid) else {
                continue;
            };
            if let Some(cmdline) = crate::metrics_full::win_collect::read_process_command_line(
                pid,
                p.create_time_100ns,
            ) {
                if !cmdline.is_empty() {
                    out.push(ProcLine {
                        pid,
                        ppid: u32::try_from(p.ppid).unwrap_or(0),
                        start: p.create_time_100ns,
                        cmdline,
                    });
                }
            }
        }
        out
    }
    #[cfg(target_os = "macos")]
    {
        let Ok(output) = std::process::Command::new("ps")
            .args(["-axo", "pid=,ppid=,command="])
            .output()
        else {
            return Vec::new();
        };
        let text = String::from_utf8_lossy(&output.stdout);
        text.lines()
            .filter_map(|line| {
                let trimmed = line.trim();
                let mut parts = trimmed.splitn(2, char::is_whitespace);
                let pid = parts.next()?.parse::<u32>().ok()?;
                let rest = parts.next()?.trim_start();
                let mut parts = rest.splitn(2, char::is_whitespace);
                let ppid = parts.next()?.parse::<u32>().ok()?;
                let cmdline = parts.next()?.trim().to_owned();
                (!cmdline.is_empty()).then_some(ProcLine { pid, ppid, start: 0, cmdline })
            })
            .collect()
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        Vec::new()
    }
}

/// The parent id and the start time (clock ticks since boot, field 22) in `/proc/<pid>/stat`: the fields after the
/// state, which follows the `(comm)` that may itself hold spaces and parentheses, so they are found from the last `)`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn ppid_and_start_from_proc_stat(stat: &str) -> Option<(u32, u64)> {
    let after = &stat[stat.rfind(')')? + 1..];
    let mut fields = after.split_whitespace();
    let ppid = fields.nth(1)?.parse().ok()?;
    // state is field 3, ppid field 4; starttime is field 22, the 18th after ppid.
    let start = fields.nth(17)?.parse().ok()?;
    Some((ppid, start))
}

/// Longest parent chain followed when looking for a heavy ancestor; a loop in stale parent ids ends here.
const MAX_ANCESTOR_STEPS: usize = 64;

/// Filters a system process list down to the running heavy *jobs*, excluding `own_pid`
/// (`p.pid !== ownPid && isHeavyProcess(p.cmdline)` in `heavy-command-gate.ts`).
///
/// ppm-rs counts jobs, not processes: a wrapper and the tool it starts (`sh -c "bun test"` → `bun test`,
/// `npm test` → `node …/jest`, a runner that forks workers carrying the same command line) are one job. A heavy
/// process is dropped when any ancestor, found through the parent ids of the whole `procs` list (a plain `bash
/// run.sh` between the two does not break the chain), is a heavy process itself; the outermost one is the job's
/// entry. A parent id of 0, or one with no entry in the list, ends the walk.
///
/// A parent id is a claim about a process that may be gone (Windows does not reparent, and ids are reused), so a link
/// counts only when the parent started no later than its child, as `descendantsByLineage` does in TS; with a start
/// time unknown on either side the link is accepted.
pub fn filter_running_heavy_processes(procs: Vec<ProcLine>, own_pid: u32) -> Vec<ProcLine> {
    let heavy: std::collections::HashSet<u32> = procs
        .iter()
        .filter(|p| p.pid != own_pid && is_heavy_process(&p.cmdline))
        .map(|p| p.pid)
        .collect();
    let info: std::collections::HashMap<u32, (u32, u64)> = procs.iter().map(|p| (p.pid, (p.ppid, p.start))).collect();
    let has_heavy_ancestor = |pid: u32| {
        let mut child = pid;
        for _ in 0..MAX_ANCESTOR_STEPS {
            let Some(&(parent, child_start)) = info.get(&child) else { return false };
            if parent == 0 || parent == child || parent == pid {
                return false; // no parent, itself, or a loop back to where the walk began
            }
            let Some(&(_, parent_start)) = info.get(&parent) else { return false };
            if child_start != 0 && parent_start != 0 && parent_start > child_start {
                return false; // the id now names a newer process than the child: not its parent
            }
            if heavy.contains(&parent) {
                return true;
            }
            child = parent;
        }
        false
    };
    procs
        .into_iter()
        .filter(|p| heavy.contains(&p.pid) && !has_heavy_ancestor(p.pid))
        .collect()
}

/// Milliseconds on the monotonic clock since the first call: orders scans, which the wall clock (set by NTP, a
/// person, a VM resume) cannot be trusted to do.
fn monotonic_ms() -> i64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    i64::try_from(START.get_or_init(std::time::Instant::now).elapsed().as_millis()).unwrap_or(i64::MAX)
}

/// The commands allowed in the last `LEASE_MS`, whose processes may not show in a scan yet; each counts as one job.
#[derive(Default)]
struct LeaseBook {
    /// Expiry (ms) of each lease.
    leases: Vec<i64>,
    /// Jobs the newest scan seen so far saw, to tell when a lease's job has started.
    last_running: usize,
    /// When that scan began (`monotonic_ms`).
    last_scan_at: i64,
}

impl LeaseBook {
    /// Takes in a scan of `running` jobs begun at `scanned_at` (`monotonic_ms`, while `now` is wall-clock time for the lease expiry): expired leases go, and for each job that has started
    /// since the previous scan the oldest lease ends. Scans run outside the gate's lock, so one that began before the
    /// newest one seen says nothing new and is ignored: it must not move `last_running` backwards, or the next scan
    /// would count already-running jobs as new and end leases whose jobs have not started.
    fn observe(&mut self, now: i64, scanned_at: i64, running: usize) {
        self.leases.retain(|&until| now < until);
        if scanned_at < self.last_scan_at {
            return;
        }
        let started = running.saturating_sub(self.last_running).min(self.leases.len());
        self.leases.drain(..started);
        self.last_running = running;
        self.last_scan_at = scanned_at;
    }

    fn count(&self) -> usize {
        self.leases.len()
    }

    fn grant(&mut self, now: i64) {
        self.leases.push(now + LEASE_MS);
    }
}

/// Live server heavy-command gate, serializing checks across concurrent chats.
#[derive(Clone, Default)]
pub struct HeavyCommandGate(Arc<Mutex<LeaseBook>>);

impl HeavyCommandGate {
    /// Returns `None` to allow the command, or `Some(reason)` to deny it.
    /// Returns `None` immediately if `cancel` fires while waiting in queue.
    pub async fn check(
        &self,
        server: &Server,
        command: &str,
        mut cancel: watch::Receiver<bool>,
    ) -> Option<String> {
        if !is_heavy_command(command) {
            return None;
        }
        let started_ms = jiff::Timestamp::now().as_millisecond();
        loop {
            if *cancel.borrow() {
                return None;
            }
            let limits = api::db(server.clone(), |db| {
                let raw: Option<String> = db
                    .query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0))
                    .optional()?;
                let ai: Value = serde_json::from_str(raw.as_deref().unwrap_or("{}"))
                    .unwrap_or(Value::Null);
                let g = memory_guard_settings(&ai);
                Ok(GateLimits {
                    enabled: g.heavy_gate_enabled,
                    block_gb: g.block_free_gb,
                    warn_gb: g.warn_free_gb,
                    max_jobs: g.heavy_jobs_max,
                })
            })
            .await
            .unwrap_or(GateLimits {
                enabled: super::config::DEFAULT_HEAVY_GATE_ENABLED,
                block_gb: super::config::DEFAULT_MEMORY_BLOCK_FREE_GB,
                warn_gb: super::config::DEFAULT_MEMORY_WARN_FREE_GB,
                max_jobs: super::config::DEFAULT_HEAVY_JOBS_MAX,
            });

            let own_pid = std::process::id();
            let enabled = limits.enabled;
            let scanned_at = monotonic_ms();
            let (free_mb, running) = tokio::task::spawn_blocking(move || {
                let free_mb = read_system_commit().map(|c| c.free_mb);
                // With the queue off nobody is counted, so the process list is not read at all.
                let running = if enabled {
                    filter_running_heavy_processes(list_command_lines(), own_pid)
                } else {
                    Vec::new()
                };
                (free_mb, running)
            })
            .await
            .unwrap_or((None, Vec::new()));

            if *cancel.borrow() {
                return None;
            }

            if !enabled {
                let v = decide_heavy_gate(command, free_mb, limits, &[], 0, 0);
                return match v {
                    GateVerdict::Deny(reason) => Some(reason),
                    _ => None,
                };
            }

            let verdict = {
                let mut book = self.0.lock().await;
                let now = jiff::Timestamp::now().as_millisecond();
                book.observe(now, scanned_at, running.len());
                let waited = now.saturating_sub(started_ms);
                let v = decide_heavy_gate(command, free_mb, limits, &running, book.count(), waited);
                if matches!(v, GateVerdict::Allow) {
                    book.grant(now);
                }
                v
            };

            match verdict {
                GateVerdict::Allow => return None,
                GateVerdict::Deny(reason) => return Some(reason),
                GateVerdict::Wait(_) => {
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(HEAVY_QUEUE_POLL_MS as u64)) => {}
                        _ = cancel.changed() => {
                            if *cancel.borrow() {
                                return None;
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_detection_matches_ts_for_bash_and_powershell() {
        for heavy in [
            "npx jest",
            "timeout 600 npx jest --maxWorkers=2",
            "$env:NODE_OPTIONS='--max-old-space-size=8192'; node node_modules/jest/bin/jest.js --maxWorkers=2",
            "NODE_ENV=test pnpm --filter web test:unit",
            "yarn workspace web run build:prod",
            "bun test",
            "npx tsc --noEmit",
            "npx jest -w 2",
            "cargo test",
            "docker compose up",
            "python3 -m pytest",
            "npx playwright test",
            "echo hi && npm run typecheck",
        ] {
            assert!(is_heavy_command(heavy), "expected heavy: {heavy}");
        }

        for light in [
            "git status",
            "ls -la",
            "npx tsc --watch",
            "npx tsc -w",
            "npx jest --watch",
            "npm run dev",
            "vite dev",
            "node scripts/hello.js",
            "cargo --version",
            "docker ps",
            "echo 'npx jest'",
        ] {
            assert!(!is_heavy_command(light), "expected light: {light}");
        }
    }

    /// TS 493c42e88: tsc however a chat starts it, past node's options, through package runners, PowerShell, a shell.
    #[test]
    fn knows_tsc_however_a_chat_starts_it() {
        for c in [
            r"node --max-old-space-size=4096 C:\Users\PC\ppm\node_modules\typescript\bin\tsc --noEmit",
            "node --max-old-space-size=4096 node_modules/typescript/bin/tsc -p .",
            r#"node --max-old-space-size=4096 "C:\Program Files\x\node_modules\typescript\bin\tsc" --noEmit"#,
            "node '--max-old-space-size=4096' './node_modules/typescript/bin/tsc' --noEmit",
            r#""C:\Program Files\nodejs\node.exe" --max-old-space-size=4096 --stack-size=4000 node_modules\typescript\bin\tsc --noEmit"#,
            "node -r ts-node/register --max-old-space-size=4096 node_modules/typescript/bin/tsc --noEmit",
            "node --max-old-space-size=4096 -- node_modules/typescript/bin/tsc --noEmit",
            "node node_modules/typescript/lib/tsc.js --noEmit",
            "node node_modules/.bin/tsc --noEmit",
            "bun --smol node_modules/typescript/bin/tsc --noEmit",
            r"Set-Location C:\Users\PC\ppm; node --max-old-space-size=4096 node_modules\typescript\bin\tsc --noEmit -p tsconfig.json",
            r"$out = node --max-old-space-size=4096 node_modules\typescript\bin\tsc --noEmit 2>&1",
            "bunx tsc --noEmit",
            "npx tsc",
            "bun x tsc --noEmit",
            "bunx --bun tsc",
            "npx --yes tsc -p .",
            "npx -p typescript tsc --noEmit",
            "bun x -p typescript tsc",
            "pnpm exec tsc",
            "pnpm dlx tsc --noEmit",
            r#"docker run --rm -v "$PWD:/w" -w /w node:20 sh -c "npm ci && npx tsc --noEmit""#,
            r#"sh -c "npm ci && npx tsc --noEmit""#,
            "bash -lc 'cd /w && node --max-old-space-size=4096 node_modules/typescript/bin/tsc'",
        ] {
            assert!(is_heavy_command(c), "expected heavy: {c}");
        }
        for c in [
            "node --max-old-space-size=4096 node_modules/typescript/bin/tsc -w",
            r"node --max-old-space-size=4096 C:\x\node_modules\typescript\bin\tsc --watch -p .",
            "bunx tsc -w",
            "bun x tsc --watch",
            "npx -p typescript tsc --watch",
            "pnpm exec tsc -w",
            r#"sh -c "npx tsc --watch""#,
            "$out = node node_modules/typescript/bin/tsc -w",
            "grep tsc package.json",
            "cat node_modules/typescript/bin/tsc",
            r"cat C:\x\node_modules\typescript\bin\tsc",
            "ls node_modules/.bin/tsc",
            "rg -n typescript/bin/tsc src",
            "echo node node_modules/typescript/bin/tsc",
            r#"git commit -m "node --max-old-space-size=4096 node_modules/typescript/bin/tsc""#,
            "node --version",
            r#"node -e "require('./node_modules/typescript/bin/tsc')""#,
            "node --check node_modules/typescript/bin/tsc",
            "node -p process.version",
            "node --max-old-space-size=4096 scripts/build-docs.js tsc",
            "node -r node_modules/typescript/bin/tsc server.js",
            "npx -p typescript",
            "bun x",
            "bun x prettier --check .",
            r#"sh -c "ls node_modules/.bin/tsc""#,
            "bash -l",
            "$out = git status",
        ] {
            assert!(!is_heavy_command(c), "expected light: {c}");
        }
    }

    /// TS 6c1c26157 + 091232d52: past node's options for the other tools, into PowerShell and cmd, quotes kept.
    #[test]
    fn looks_past_node_options_and_into_powershell_and_cmd() {
        for c in [
            "node --max-old-space-size=8192 node_modules/jest/bin/jest.js --forceExit -w 2",
            "node --disable-warning ExperimentalWarning node_modules/typescript/bin/tsc --noEmit",
            "$out=node --max-old-space-size=4096 node_modules/typescript/bin/tsc --noEmit",
            "$out = (node node_modules/typescript/bin/tsc --noEmit) 2>&1",
            "$out = & node node_modules/typescript/bin/tsc",
            "npm exec -p typescript -- tsc --noEmit",
            "npm exec --package=typescript -- tsc",
            "pnpm dlx -p typescript tsc",
            r#"bash -o pipefail -c "npx tsc --noEmit | tee log""#,
            r#"cmd /c "npx tsc --noEmit""#,
            "cmd /s /c npx tsc",
            r#"powershell -NoProfile -Command "npx tsc --noEmit""#,
            r#"pwsh -Command & "C:\Program Files\nodejs\node.exe" --max-old-space-size=4096 C:\x\node_modules\typescript\bin\tsc --noEmit"#,
            r#"powershell -exec bypass -c "npx tsc --noEmit""#,
            r#"bash -euo pipefail -c "npm test""#,
            "$out = (node node_modules/typescript/bin/tsc)",
            "(cd web && npm test)",
            "(npx tsc --noEmit)",
            r#"pwsh -NoProfile -ExecutionPolicy Bypass -c "Set-Location C:\x; node --max-old-space-size=4096 node_modules\typescript\bin\tsc""#,
            "bun --cwd web test",
            "bun --filter ./packages/web test",
            "bun run build",
        ] {
            assert!(is_heavy_command(c), "expected heavy: {c}");
        }
        for c in [
            r#"bun -e "import {isHeavyCommand} from './src/x.ts'; console.log(isHeavyCommand('node node_modules/jest/bin/jest.js'))""#,
            r#"bun --print "require.resolve('./node_modules/vitest/vitest.mjs')""#,
            r#"node -pe "fs.statSync('./node_modules/webpack/bin/webpack.js').size""#,
            r#"$tool = "tsc""#,
            "$t = 'jest'",
            r#"$t="tsc""#,
            r#"bash ./scripts/run.sh -c "npm test""#,
            "pwsh -File build.ps1 -c tsc",
            "cmd /c dir",
            r#"cmd /c git commit -m "fix; npm test""#,
            r#"powershell -NoProfile -Command git commit -m "wip; npm test""#,
            "(npx tsc --watch)",
            "node --watch node_modules/.bin/jest",
            "node --watch-path src node_modules/typescript/bin/tsc",
            "bun --hot node_modules/.bin/vitest",
        ] {
            assert!(!is_heavy_command(c), "expected light: {c}");
        }
        assert!(is_heavy_process(r#""node" --max-old-space-size=4096 C:\r\node_modules\typescript\lib\tsc.js --noEmit"#));
        assert!(!is_heavy_process("node /r/node_modules/typescript/lib/tsc.js -w"));
    }

    #[test]
    fn process_detection_matches_ts() {
        assert!(is_heavy_process("node /repo/node_modules/jest/bin/jest.js --maxWorkers=2"));
        assert!(is_heavy_process(r"C:\proj\node_modules\.bin\tsc.cmd --noEmit"));
        assert!(is_heavy_process("bun test tests/unit"));
        assert!(is_heavy_process("python3 -m pytest -q"));
        assert!(!is_heavy_process("node /repo/node_modules/@playwright/mcp/cli.js"));
        assert!(!is_heavy_process("node /repo/node_modules/typescript/bin/tsc -w"));
        assert!(!is_heavy_process("node /repo/node_modules/jest/bin/jest.js --watch"));
        assert!(!is_heavy_process("git commit -m 'fix jest runner'"));
    }

    const GB: i64 = 1024;

    fn limits(max_jobs: usize) -> GateLimits {
        GateLimits { enabled: true, block_gb: 10.0, warn_gb: 15.0, max_jobs }
    }

    fn job(pid: u32, cmdline: &str) -> ProcLine {
        ProcLine { pid, ppid: 1, start: 0, cmdline: cmdline.into() }
    }

    fn jobs(n: u32) -> Vec<ProcLine> {
        (0..n).map(|i| job(100 + i, "bun test")).collect()
    }

    fn verdict(free_gb: i64, max_jobs: usize, running: &[ProcLine], leases: usize, waited_ms: i64) -> GateVerdict {
        decide_heavy_gate("npx jest", Some(free_gb * GB), limits(max_jobs), running, leases, waited_ms)
    }

    #[test]
    fn decide_heavy_gate_covers_allow_low_memory_wait_and_timeout() {
        assert_eq!(
            decide_heavy_gate("git status", Some(500), limits(3), &[], 0, 0),
            GateVerdict::Allow
        );
        match decide_heavy_gate("npx jest", Some(5 * GB), limits(3), &[], 0, 0) {
            GateVerdict::Deny(r) => {
                assert!(r.contains("5.0 GB of memory free (under 10 GB)"));
                assert!(r.contains("Call memory_wait"));
                assert!(r.contains("--maxWorkers=1"));
            }
            other => panic!("expected deny, got {other:?}"),
        }
        // block_gb = 0 disables low-memory refusal
        let no_block = GateLimits { enabled: true, block_gb: 0.0, warn_gb: 15.0, max_jobs: 3 };
        assert_eq!(decide_heavy_gate("npx jest", Some(500), no_block, &[], 0, 0), GateVerdict::Allow);
        // An active heavy job with one slot (the old rule) -> wait, then deny after HEAVY_QUEUE_WAIT_MS
        let running = vec![ProcLine { pid: 123, ppid: 1, start: 0, cmdline: "bun test".into() }];
        assert!(matches!(verdict(20, 1, &running, 0, 30_000), GateVerdict::Wait(_)));
        match verdict(20, 1, &running, 0, HEAVY_QUEUE_WAIT_MS) {
            GateVerdict::Deny(r) => {
                assert!(r.contains("pid 123: bun test"));
                assert!(r.contains("after 5 min"));
                assert!(r.contains("only one heavy job"));
            }
            other => panic!("expected queue deny, got {other:?}"),
        }
    }

    #[test]
    fn below_the_job_limit_with_memory_to_spare_a_heavy_job_starts() {
        assert_eq!(verdict(20, 3, &[], 0, 0), GateVerdict::Allow);
        assert_eq!(verdict(20, 3, &jobs(1), 0, 0), GateVerdict::Allow);
        assert_eq!(verdict(20, 3, &jobs(2), 0, 0), GateVerdict::Allow);
        // exactly at the warn threshold counts as enough
        assert_eq!(verdict(15, 3, &jobs(2), 0, 0), GateVerdict::Allow);
    }

    #[test]
    fn at_the_job_limit_a_heavy_job_waits_then_is_refused() {
        assert!(matches!(verdict(20, 3, &jobs(3), 0, 30_000), GateVerdict::Wait(w) if w.len() == 3));
        match verdict(20, 3, &jobs(3), 0, HEAVY_QUEUE_WAIT_MS) {
            GateVerdict::Deny(r) => {
                assert!(r.contains("3 heavy jobs"), "{r}");
                assert!(r.contains("at once"), "{r}");
                assert!(r.contains("now 3"), "{r}");
                assert!(r.contains("after 5 min"), "{r}");
            }
            other => panic!("expected deny, got {other:?}"),
        }
        // over the limit (the setting was lowered while jobs ran) waits too
        assert!(matches!(verdict(20, 2, &jobs(3), 0, 0), GateVerdict::Wait(_)));
    }

    #[test]
    fn under_the_warn_threshold_one_job_at_a_time_as_before() {
        assert_eq!(verdict(14, 3, &[], 0, 0), GateVerdict::Allow);
        assert!(matches!(verdict(14, 3, &jobs(1), 0, 0), GateVerdict::Wait(_)));
        match verdict(12, 3, &jobs(1), 0, HEAVY_QUEUE_WAIT_MS) {
            GateVerdict::Deny(r) => {
                assert!(r.contains("1 heavy job already running"), "{r}");
                assert!(r.contains("under 15 GB only one heavy job"), "{r}");
            }
            other => panic!("expected deny, got {other:?}"),
        }
        // an unknown free figure is not "enough memory"
        assert!(matches!(
            decide_heavy_gate("npx jest", None, limits(3), &jobs(1), 0, 0),
            GateVerdict::Wait(_)
        ));
        // warn threshold 0 (off) never narrows the limit
        let warn_off = GateLimits { enabled: true, block_gb: 0.0, warn_gb: 0.0, max_jobs: 3 };
        assert_eq!(decide_heavy_gate("npx jest", Some(2 * GB), warn_off, &jobs(2), 0, 0), GateVerdict::Allow);
    }

    #[test]
    fn under_the_block_threshold_a_heavy_job_is_refused_whatever_the_limit() {
        for max in [1, 3, 8] {
            for running in [jobs(0), jobs(1)] {
                assert!(matches!(verdict(9, max, &running, 0, 0), GateVerdict::Deny(r) if r.contains("memory_wait")));
            }
        }
    }

    #[test]
    fn a_lease_counts_as_one_running_job() {
        // one lease + one running job fills a limit of 2, but not 3
        assert!(matches!(verdict(20, 2, &jobs(1), 1, 0), GateVerdict::Wait(_)));
        assert_eq!(verdict(20, 3, &jobs(1), 1, 0), GateVerdict::Allow);
        // a lease alone no longer blocks everything
        assert_eq!(verdict(20, 3, &[], 1, 0), GateVerdict::Allow);
        assert_eq!(verdict(20, 3, &[], 2, 0), GateVerdict::Allow);
        assert!(matches!(verdict(20, 3, &[], 3, 0), GateVerdict::Wait(_)));
        // with one slot a lease is the old rule: wait, and the refusal names the command just started
        assert!(matches!(verdict(20, 1, &[], 1, 0), GateVerdict::Wait(_)));
        match verdict(20, 1, &[], 1, HEAVY_QUEUE_WAIT_MS) {
            GateVerdict::Deny(r) => assert!(r.contains("a heavy command another chat just started"), "{r}"),
            other => panic!("expected deny, got {other:?}"),
        }
    }

    #[test]
    fn one_job_slot_is_the_old_behaviour_at_any_memory() {
        for free in [11, 15, 64] {
            assert_eq!(verdict(free, 1, &[], 0, 0), GateVerdict::Allow);
            assert!(matches!(verdict(free, 1, &jobs(1), 0, 0), GateVerdict::Wait(_)));
            assert!(matches!(verdict(free, 1, &[], 1, 0), GateVerdict::Wait(_)));
        }
    }

    #[test]
    fn a_limit_of_zero_is_no_limit_while_memory_is_plentiful() {
        assert_eq!(verdict(20, 0, &jobs(8), 4, 0), GateVerdict::Allow);
        assert_eq!(verdict(15, 0, &jobs(20), 0, 0), GateVerdict::Allow);
        // under the warn threshold the one-at-a-time rule still holds, and under the block threshold the hold
        assert!(matches!(verdict(14, 0, &jobs(1), 0, 0), GateVerdict::Wait(_)));
        assert!(matches!(verdict(9, 0, &[], 0, 0), GateVerdict::Deny(r) if r.contains("memory_wait")));
    }

    #[test]
    fn with_the_queue_off_a_heavy_job_never_waits_but_the_memory_hold_stays() {
        let off = GateLimits { enabled: false, block_gb: 10.0, warn_gb: 15.0, max_jobs: 1 };
        let heavy = |free_gb: i64, running: &[ProcLine], leases: usize| {
            decide_heavy_gate("npx jest", Some(free_gb * GB), off, running, leases, 0)
        };
        assert_eq!(heavy(20, &jobs(5), 3), GateVerdict::Allow);
        assert_eq!(heavy(12, &jobs(1), 1), GateVerdict::Allow); // under warn, still no queue
        assert!(matches!(heavy(9, &[], 0), GateVerdict::Deny(r) if r.contains("memory_wait")));
        // block threshold 0 turns the hold off too: nothing is ever refused
        let all_off = GateLimits { block_gb: 0.0, ..off };
        assert_eq!(decide_heavy_gate("npx jest", Some(GB), all_off, &jobs(5), 3, 0), GateVerdict::Allow);
        assert_eq!(decide_heavy_gate("npx jest", None, all_off, &jobs(5), 3, 0), GateVerdict::Allow);
        // a light command is never held, queue on or off
        assert_eq!(decide_heavy_gate("git status", Some(GB), off, &[], 0, 0), GateVerdict::Allow);
    }

    fn proc(pid: u32, ppid: u32, cmdline: &str) -> ProcLine {
        ProcLine { pid, ppid, start: 0, cmdline: cmdline.into() }
    }

    fn proc_at(pid: u32, ppid: u32, start: u64, cmdline: &str) -> ProcLine {
        ProcLine { pid, ppid, start, cmdline: cmdline.into() }
    }

    #[test]
    fn filter_running_heavy_processes_excludes_own_pid() {
        let procs = vec![
            proc(42, 1, "bun test tests/unit"),
            proc(99, 1, "python3 -m pytest -q"),
            proc(100, 1, "git status"),
        ];
        let running = filter_running_heavy_processes(procs, 42);
        assert_eq!(running.len(), 1);
        assert_eq!(running[0].pid, 99);
    }

    #[test]
    fn a_wrapper_and_the_tool_it_starts_are_one_job() {
        let jest = "node /repo/node_modules/jest/bin/jest.js --runInBand";
        let procs = vec![
            // sh -c "bun test" → bun test: both look heavy, one job
            proc(10, 1, "sh -c bun test tests/a.test.ts"),
            proc(11, 10, "bun test tests/a.test.ts"),
            // bash run-integ.sh (not heavy itself) → node jest → a jest worker with the same command line
            proc(20, 1, "bash run-integ.sh"),
            proc(21, 20, jest),
            proc(22, 21, jest),
            // `sh -c npx jest` and `npm exec jest` are not heavy process lines themselves, so the jest below them
            // is the job's entry
            proc(30, 1, "sh -c npx jest --ci"),
            proc(31, 30, "npm exec jest"),
            proc(32, 31, jest),
            // an unrelated job
            proc(40, 1, "python3 -m pytest -q"),
            proc(50, 1, "git status"),
        ];
        let mut pids: Vec<u32> = filter_running_heavy_processes(procs, 0).iter().map(|p| p.pid).collect();
        pids.sort();
        assert_eq!(pids, vec![10, 21, 32, 40]);
    }

    #[test]
    fn a_heavy_ancestor_two_plain_levels_up_still_merges() {
        let procs = vec![
            proc(1, 0, "init"),
            proc(10, 1, "bun test tests/a.test.ts"),
            proc(11, 10, "bash helper.sh"),
            proc(12, 11, "bun test tests/b.test.ts"),
        ];
        let running = filter_running_heavy_processes(procs, 0);
        assert_eq!(running.iter().map(|p| p.pid).collect::<Vec<_>>(), vec![10]);
    }

    #[test]
    fn jobs_with_no_shared_ancestor_count_separately_and_a_parent_loop_ends() {
        let procs = vec![proc(10, 1, "bun test a"), proc(20, 1, "bun test b"), proc(30, 31, "bun test c"), proc(31, 30, "x")];
        let mut pids: Vec<u32> = filter_running_heavy_processes(procs, 0).iter().map(|p| p.pid).collect();
        pids.sort();
        assert_eq!(pids, vec![10, 20, 30]);
        // no parent ids known (0): every heavy process is its own job, as before
        let flat = vec![proc(1, 0, "bun test a"), proc(2, 0, "bun test b")];
        assert_eq!(filter_running_heavy_processes(flat, 0).len(), 2);
    }

    #[test]
    fn parent_id_and_start_are_read_from_proc_stat_even_with_parentheses_in_the_name() {
        let tail = "S 77 1234 1234 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654 1000 200";
        assert_eq!(ppid_and_start_from_proc_stat(&format!("1234 (bun) {tail}")), Some((77, 987654)));
        assert_eq!(ppid_and_start_from_proc_stat(&format!("1234 (a) b (c) {tail}")), Some((77, 987654)));
        assert_eq!(ppid_and_start_from_proc_stat("garbage"), None);
        assert_eq!(ppid_and_start_from_proc_stat("1234 (bun) S 77 1234"), None);
    }

    #[test]
    fn a_reused_parent_id_naming_a_newer_heavy_process_does_not_merge_jobs() {
        // 10 was a `bash` that exited; its id now belongs to a newer heavy process (start 500). The child 11 started
        // at 200 and still reports 10 as its parent: not its parent, so 11 is a job of its own.
        let procs = vec![proc_at(10, 1, 500, "bun test tests/new.test.ts"), proc_at(11, 10, 200, "bun test tests/old.test.ts")];
        let mut pids: Vec<u32> = filter_running_heavy_processes(procs, 0).iter().map(|p| p.pid).collect();
        pids.sort();
        assert_eq!(pids, vec![10, 11]);
        // the same shape with a real parent (started first) merges
        let real = vec![proc_at(10, 1, 100, "bun test tests/a.test.ts"), proc_at(11, 10, 200, "bun test tests/a.test.ts")];
        assert_eq!(filter_running_heavy_processes(real, 0).iter().map(|p| p.pid).collect::<Vec<_>>(), vec![10]);
        // equal start counts as a parent; an unknown start on either side accepts the link
        let same = vec![proc_at(10, 1, 200, "bun test a"), proc_at(11, 10, 200, "bun test a")];
        assert_eq!(filter_running_heavy_processes(same, 0).len(), 1);
        let unknown = vec![proc_at(10, 1, 0, "bun test a"), proc_at(11, 10, 200, "bun test a")];
        assert_eq!(filter_running_heavy_processes(unknown, 0).len(), 1);
    }

    #[test]
    fn a_stale_link_in_the_middle_of_a_chain_ends_the_walk() {
        // 30 (heavy) → 20 (plain, but its id was reused by a process newer than 21) → 21 → 22 (heavy, no real heavy
        // ancestor): 22 must not merge into 30 through a link that is not real.
        let procs = vec![
            proc_at(30, 1, 100, "bun test a"),
            proc_at(20, 30, 900, "bash x"),
            proc_at(21, 20, 300, "bash y"),
            proc_at(22, 21, 400, "bun test b"),
        ];
        let mut pids: Vec<u32> = filter_running_heavy_processes(procs, 0).iter().map(|p| p.pid).collect();
        pids.sort();
        assert_eq!(pids, vec![22, 30]);
    }

    #[test]
    fn an_older_scan_does_not_move_the_lease_book_backwards() {
        let mut book = LeaseBook::default();
        book.grant(1_000); // a job allowed at t=1000, not visible yet
        // a scan begun at 1_100 sees it running: its lease ends
        book.observe(1_200, 1_100, 1);
        assert_eq!(book.count(), 0);
        assert_eq!(book.last_running, 1);
        // a second job allowed at 1_300
        book.grant(1_300);
        // an OLDER scan (begun 1_050, before the first job started: it saw 0 jobs) is handled after the newer one
        book.observe(1_400, 1_050, 0);
        assert_eq!(book.last_running, 1, "an older scan must not lower last_running");
        assert_eq!(book.last_scan_at, 1_100);
        assert_eq!(book.count(), 1, "and must not end or keep leases on its own");
        // the next scan sees the first job and the second one: exactly one new job, so exactly one lease ends
        book.observe(1_500, 1_450, 2);
        assert_eq!(book.count(), 0);
        assert_eq!(book.last_running, 2);
    }

    #[test]
    fn without_the_guard_an_older_scan_would_end_a_lease_twice() {
        // the failure the guard prevents, spelled out: one job running, two leases granted for jobs not started
        let mut book = LeaseBook::default();
        book.observe(1_000, 1_000, 1);
        book.grant(1_001);
        book.grant(1_002);
        book.observe(1_010, 900, 0); // stale scan: ignored
        book.observe(1_020, 1_015, 1); // the newest scan still sees 1 job: nothing new started
        assert_eq!(book.count(), 2);
    }

    #[test]
    fn the_scan_clock_never_goes_backwards() {
        let a = monotonic_ms();
        let b = monotonic_ms();
        assert!(b >= a && a >= 0);
    }

    #[test]
    fn leases_expire_even_when_the_scan_is_old() {
        let mut book = LeaseBook::default();
        book.observe(0, 100, 0);
        book.grant(0);
        book.observe(LEASE_MS + 1, 50, 0); // old scan, but the clock has passed the lease
        assert_eq!(book.count(), 0);
    }

    #[test]
    fn non_ascii_first_word_does_not_panic_in_command_classifier() {
        for cmd in [
            "./éé",
            "./éé --help",
            "./測試器",
            "./工具",
            "ééééé",
            "$ENV:FOO=1 ./éé",
        ] {
            assert!(
                !is_heavy_command(cmd),
                "expected non-heavy without panic: {cmd}"
            );
        }
        assert!(is_heavy_command(
            "$ENV:NODE_OPTIONS='--max-old-space-size=4096' npx jest"
        ));
        assert!(is_heavy_command("./éé && npx jest"));
    }
}
