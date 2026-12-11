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

/// One simple command: its words with the quotes taken off, and which of them began with a quote.
struct Segment {
    words: Vec<String>,
    quoted: Vec<bool>,
}

/// Splits a shell command line into simple commands at `&&`, `||`, `;`, `|` and newlines outside
/// quotes, unquoting each word (`commandSegments`).
pub fn command_segments(command: &str) -> Vec<Vec<String>> {
    split_command(command).into_iter().map(|s| s.words).collect()
}

/// `$name` as PowerShell writes a variable: `$out`, `$env:X`, `$script:y`.
fn is_ps_variable(w: &str) -> bool {
    let Some(name) = w.strip_prefix('$') else {
        return false;
    };
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':')
}

/// `$out=node …` written as one word: the value after the `=`, when there is one.
fn ps_inline_assignment_value(w: &str) -> Option<&str> {
    let (lhs, value) = w.split_once('=')?;
    (is_ps_variable(lhs) && !value.is_empty()).then_some(value)
}

fn split_command(command: &str) -> Vec<Segment> {
    let mut segments: Vec<Segment> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut quoted_words: Vec<bool> = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut in_word = false;
    let mut word_quoted = false;

    fn end_word(
        words: &mut Vec<String>,
        quoted_words: &mut Vec<bool>,
        word: &mut String,
        in_word: &mut bool,
        word_quoted: &mut bool,
    ) {
        if *in_word {
            words.push(std::mem::take(word));
            quoted_words.push(*word_quoted);
        }
        word.clear();
        *in_word = false;
        *word_quoted = false;
    }

    let chars: Vec<char> = command.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else {
                word.push(c);
            }
            i += 1;
            continue;
        }
        if c == '"' || c == '\'' {
            // A word that starts quoted, or a PowerShell `$x="…"` whose value is: a string, not a command.
            if !in_word || word.strip_suffix('=').is_some_and(is_ps_variable) {
                word_quoted = true;
            }
            quote = Some(c);
            in_word = true;
            i += 1;
            continue;
        }
        if c == '\n' || c == ';' || c == '|' || (c == '&' && chars.get(i + 1) == Some(&'&')) {
            end_word(&mut words, &mut quoted_words, &mut word, &mut in_word, &mut word_quoted);
            if !words.is_empty() {
                segments.push(Segment {
                    words: std::mem::take(&mut words),
                    quoted: std::mem::take(&mut quoted_words),
                });
            }
            quoted_words.clear();
            if (c == '&' || c == '|') && chars.get(i + 1) == Some(&c) {
                i += 1;
            }
            i += 1;
            continue;
        }
        if c.is_whitespace() {
            end_word(&mut words, &mut quoted_words, &mut word, &mut in_word, &mut word_quoted);
            i += 1;
            continue;
        }
        word.push(c);
        in_word = true;
        i += 1;
    }
    end_word(&mut words, &mut quoted_words, &mut word, &mut in_word, &mut word_quoted);
    if !words.is_empty() {
        segments.push(Segment { words, quoted: quoted_words });
    }
    segments
}

/// A program's own name: the last path part, lowercased, `.exe`/`.cmd`/`.js` and the like dropped,
/// and the parentheses of a group around it (`$out = (node …) 2>&1`, `(npx tsc)`).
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

/// A group's closing parenthesis stuck to the last word: `(node …/tsc)`, `(cd web && npm test)`.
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

/// Package runners whose `-p <package>` names what to install, not the command (`npx -p typescript tsc`).
fn is_package_runner(p: &str) -> bool {
    matches!(p, "npx" | "pnpx" | "bunx")
}

fn is_package_runner_flag_with_value(a: &str) -> bool {
    matches!(a, "-p" | "--package")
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

/// node's and bun's own options that take the next word as their value, skipped to reach the
/// script: `node --max-old-space-size=4096 …/tsc` is how chats run a type check with a bigger heap.
fn is_runtime_flag_with_value(prog: &str, a: &str) -> bool {
    if prog == "node" {
        matches!(
            a,
            "-r" | "--require" | "--import" | "--loader" | "--experimental-loader" | "-C" | "--conditions"
                | "--title" | "--env-file" | "--env-file-if-exists" | "--input-type" | "--disable-warning"
                | "--watch-path" | "--inspect-port" | "--unhandled-rejections" | "--redirect-warnings"
        )
    } else {
        matches!(a, "-r" | "--preload" | "--cwd" | "--env-file" | "--tsconfig-override")
    }
}

/// Options after which no script file runs: inline code, a syntax check, a version or help query.
fn is_runtime_no_script(prog: &str, name: &str) -> bool {
    if prog == "node" {
        matches!(
            name,
            "-e" | "--eval" | "-p" | "--print" | "-pe" | "-c" | "--check" | "-v" | "--version" | "-h" | "--help"
                | "-i" | "--interactive"
        )
    } else {
        matches!(name, "-e" | "--eval" | "-p" | "--print" | "-v" | "--version" | "-h" | "--help")
    }
}

enum RuntimeRun<'a> {
    /// An option says no script file runs (`node -e …`, `bun --print …`, `node --version`).
    Inline,
    /// Nothing follows the options (a bare `node`).
    Nothing,
    Script { script: &'a str, rest: &'a [String], watching: bool },
}

/// The script a `node`/`bun` command runs and the words after it, past the runtime's own options,
/// and whether one of those options is a watch mode (`--watch`, `--watch-path`, `--hot`).
fn runtime_script<'a>(prog: &str, args: &'a [String]) -> RuntimeRun<'a> {
    let mut watching = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            return match args.get(i + 1) {
                Some(script) => RuntimeRun::Script { script, rest: &args[i + 2..], watching },
                None => RuntimeRun::Nothing,
            };
        }
        if !a.starts_with('-') {
            return RuntimeRun::Script { script: a, rest: &args[i + 1..], watching };
        }
        let name = a.split('=').next().unwrap_or(a);
        if is_runtime_no_script(prog, name) {
            return RuntimeRun::Inline;
        }
        if matches!(name, "--watch" | "--watch-path" | "--hot") {
            watching = true;
        }
        if is_runtime_flag_with_value(prog, a) {
            i += 1;
        }
        i += 1;
    }
    RuntimeRun::Nothing
}

fn is_shell(p: &str) -> bool {
    matches!(p, "sh" | "bash" | "zsh" | "dash" | "ash")
}

/// A short-option cluster carrying `-c`: `-c`, `-lc`, `-ec`.
fn is_shell_command_flag(a: &str) -> bool {
    let Some(letters) = a.strip_prefix('-') else {
        return false;
    };
    !letters.is_empty() && letters.chars().all(|c| c.is_ascii_alphabetic()) && letters.contains('c')
}

/// sh/bash options that take the next word as their value: `-o pipefail`, any cluster ending in
/// `o` (`-euo pipefail`), `-O`/`+O` shopt names, `--rcfile`, `--init-file`.
fn is_shell_flag_with_value(a: &str) -> bool {
    if a == "--rcfile" || a == "--init-file" {
        return true;
    }
    let Some(letters) = a.strip_prefix('-').or_else(|| a.strip_prefix('+')) else {
        return false;
    };
    letters.chars().all(|c| c.is_ascii_alphabetic()) && (letters.ends_with('o') || letters.ends_with('O'))
}

fn is_powershell(p: &str) -> bool {
    matches!(p, "powershell" | "pwsh")
}

fn is_powershell_command_flag(name: &str) -> bool {
    name == "c" || (name.len() >= 3 && "command".starts_with(name))
}

/// PowerShell's options that take a value, skipped on the way to `-Command`. PowerShell takes any
/// unambiguous prefix of a parameter's name, so `-exec bypass` is `-ExecutionPolicy Bypass`.
fn is_powershell_flag_with_value(name: &str) -> bool {
    const PARAMS: &[&str] = &[
        "executionpolicy", "workingdirectory", "windowstyle", "inputformat", "outputformat", "configurationname",
        "settingsfile",
    ];
    matches!(name, "ep" | "ex" | "wd" | "w" | "if" | "of")
        || (name.len() >= 2 && PARAMS.iter().any(|p| p.starts_with(name)))
}

/// Where the command a shell is handed starts among its arguments: the word after `sh -c` (past the
/// shell's options). None when it runs a script file (`bash ./x.sh -c …`) or nothing.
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

/// The words after `powershell -Command` (past its other options). None for `-File x.ps1` or nothing.
fn powershell_command_at(args: &[String]) -> Option<usize> {
    let mut i = 0;
    while i < args.len() {
        let Some(name) = args[i].strip_prefix('-') else {
            return None;
        };
        let name = name.to_ascii_lowercase();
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

/// The words after `cmd /c` or `cmd /k`.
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

fn node_script_tsc_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"/typescript/(bin/tsc|lib/tsc\.js)$|/\.bin/tsc$").expect("node_script_tsc_re")
    })
}

fn node_script_test_runner_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"/(jest|jest-cli)/bin/jest|/vitest/vitest\.mjs|/\.bin/(jest|vitest)$")
            .expect("node_script_test_runner_re")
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

/// Whether one simple command starts a heavy job (`isHeavySegment`). `quoted` marks the words that
/// began with a quote; a shorter slice (or none) reads the rest as unquoted.
pub fn is_heavy_segment(words: &[String], quoted: &[bool]) -> bool {
    let is_quoted = |i: usize| quoted.get(i).copied().unwrap_or(false);
    let mut i = 0;
    let mut first: Option<&str> = None;
    // Leading assignments: `FOO=1`, `$env:NODE_OPTIONS=…`, `export X=…`, `cross-env A=B`, and
    // PowerShell's `$out = node …` / `$out=node …`, which keeps a command's output in a variable. A
    // quoted word there is a string, not a command (`$tool = "tsc"`): running one takes `&`.
    loop {
        let Some(w) = words.get(i) else {
            return false;
        };
        if is_leading_env_assign(w) {
            i += 1;
            continue;
        }
        if is_ps_variable(w) && words.get(i + 1).map(String::as_str) == Some("=") {
            if is_quoted(i + 2) {
                return false;
            }
            i += 2;
            continue;
        }
        if let Some(value) = ps_inline_assignment_value(w) {
            if is_quoted(i) {
                return false;
            }
            first = Some(value);
            break;
        }
        let pn = program_name(w);
        if w == "export" || w == "set" || pn == "cross-env" || pn == "dotenv" || w == "--" {
            i += 1;
            continue;
        }
        break;
    }
    let mut prog = program_name(first.unwrap_or(&words[i]));
    let mut rest: &[String] = &words[i + 1..];
    loop {
        if prog == "bun" && rest.first().map(String::as_str) == Some("x") && rest.len() > 1 {
            // `bun x tsc` is `bunx tsc`.
            prog = "bunx".to_owned();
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
    // A command line handed to another shell: `sh -c "npm ci && npx tsc"`, `cmd /c "npx tsc"`,
    // `powershell -NoProfile -Command "npx tsc"`. The job is that command line. One quoted word is a
    // command line of its own; several words are already one simple command (this line's operators
    // split them), and are read as words, quotes kept, so `cmd /c git commit -m "fix; npm test"` is
    // a commit and `-Command & "C:\Program Files\nodejs\node.exe" …` keeps its path whole.
    let handed = if is_shell(&prog) {
        Some(shell_command_at(rest))
    } else if is_powershell(&prog) {
        Some(powershell_command_at(rest))
    } else if prog == "cmd" {
        Some(cmd_command_at(rest))
    } else {
        None
    };
    if let Some(at) = handed {
        let Some(at) = at.filter(|&at| at < rest.len()) else {
            return false;
        };
        if is_shell(&prog) || at == rest.len() - 1 {
            return is_heavy_command(&rest[at]);
        }
        // `rest` is always a tail of `words`, so its quote marks are the same tail of `quoted`.
        let offset = words.len() - rest.len() + at;
        let rest_quoted = quoted.get(offset..).unwrap_or(&[]);
        return is_heavy_segment(&rest[at..], rest_quoted);
    }
    let watching = watching_for(&prog, rest);
    if prog == "node" || prog == "bun" {
        // `node [options] node_modules/jest/bin/jest.js …`: the script names the tool.
        let (script, args, runtime_watching) = match runtime_script(&prog, rest) {
            RuntimeRun::Inline => return false,
            RuntimeRun::Nothing => (String::new(), &[] as &[String], false),
            RuntimeRun::Script { script, rest, watching } => {
                (ungrouped(script).to_ascii_lowercase().replace('\\', "/"), rest, watching)
            }
        };
        let watching_tool = |tool: &str| runtime_watching || watching_for(tool, args);
        if prog == "node" || script.contains('/') {
            if node_script_tsc_re().is_match(&script) {
                return !watching_tool("tsc");
            }
            if node_script_test_runner_re().is_match(&script) {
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
    split_command(command)
        .iter()
        .any(|seg| is_heavy_segment(&seg.words, &seg.quoted))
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
    pub cmdline: String,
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

/// Pure gate decision (`decideHeavyGate`).
pub fn decide_heavy_gate(
    command: &str,
    free_mb: Option<i64>,
    block_gb: f64,
    running: &[ProcLine],
    leased: bool,
    waited_ms: i64,
) -> GateVerdict {
    if !is_heavy_command(command) {
        return GateVerdict::Allow;
    }
    if let Some(mb) = free_mb {
        if below_free_gb(mb, block_gb) {
            return GateVerdict::Deny(format!(
                "PPM held this command: the machine has only {} GB of memory free (under {} GB), and heavy jobs \
                 (tests, type checks, builds, e2e) are not started until memory comes back. Do not wait for it with a loop, a \
                 sleep or a background watcher: that keeps this chat's process, about 1.2 GB. Call memory_wait with the free GB \
                 this job needs and end your turn, and PPM wakes you once it is free (without that tool, end your turn and say \
                 what is waiting). Or run less at once (for jest: --maxWorkers=1, and no --max-old-space-size above 4096).",
                fmt_gb1(mb),
                fmt_gb_number(block_gb)
            ));
        }
    }
    if running.is_empty() && !leased {
        return GateVerdict::Allow;
    }
    if waited_ms < HEAVY_QUEUE_WAIT_MS {
        return GateVerdict::Wait(running.to_vec());
    }
    let what = if !running.is_empty() {
        running
            .iter()
            .take(3)
            .map(|p| format!("pid {}: {}", p.pid, short_cmd(&p.cmdline)))
            .collect::<Vec<_>>()
            .join("; ")
    } else {
        "a heavy command another chat just started".into()
    };
    let mins = (waited_ms as f64 / 60_000.0).round() as i64;
    GateVerdict::Deny(format!(
        "PPM held this command: only one heavy job (tests, type checks, builds, e2e) runs on this machine at a time, and \
         {what} is still running after {mins} min. Try again once it has finished."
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
                out.push(ProcLine { pid, cmdline });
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
                    out.push(ProcLine { pid, cmdline });
                }
            }
        }
        out
    }
    #[cfg(target_os = "macos")]
    {
        let Ok(output) = std::process::Command::new("ps")
            .args(["-axo", "pid=,command="])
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
                let cmdline = parts.next()?.trim().to_owned();
                (!cmdline.is_empty()).then_some(ProcLine { pid, cmdline })
            })
            .collect()
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        Vec::new()
    }
}

/// Filters a system process list down to other processes running a heavy job, excluding `own_pid`
/// (`p.pid !== ownPid && isHeavyProcess(p.cmdline)` in `heavy-command-gate.ts`).
pub fn filter_running_heavy_processes(procs: Vec<ProcLine>, own_pid: u32) -> Vec<ProcLine> {
    procs
        .into_iter()
        .filter(|p| p.pid != own_pid && is_heavy_process(&p.cmdline))
        .collect()
}

struct GateState {
    lease_until: i64,
}

/// Live server heavy-command gate, serializing checks across concurrent chats.
#[derive(Clone)]
pub struct HeavyCommandGate(Arc<Mutex<GateState>>);

impl Default for HeavyCommandGate {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(GateState { lease_until: 0 })))
    }
}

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
            let block_gb = api::db(server.clone(), |db| {
                let raw: Option<String> = db
                    .query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0))
                    .optional()?;
                let ai: Value = serde_json::from_str(raw.as_deref().unwrap_or("{}"))
                    .unwrap_or(Value::Null);
                Ok(memory_guard_settings(&ai).block_free_gb)
            })
            .await
            .unwrap_or(super::config::DEFAULT_MEMORY_BLOCK_FREE_GB);

            let own_pid = std::process::id();
            let (free_mb, running) = tokio::task::spawn_blocking(move || {
                let free_mb = read_system_commit().map(|c| c.free_mb);
                let running = filter_running_heavy_processes(list_command_lines(), own_pid);
                (free_mb, running)
            })
            .await
            .unwrap_or((None, Vec::new()));

            if *cancel.borrow() {
                return None;
            }

            let verdict = {
                let mut state = self.0.lock().await;
                let now = jiff::Timestamp::now().as_millisecond();
                // Once a scan sees a running heavy process, the lease is handed over to the scan.
                if !running.is_empty() {
                    state.lease_until = 0;
                }
                let leased = now < state.lease_until;
                let waited = now.saturating_sub(started_ms);
                let v = decide_heavy_gate(command, free_mb, block_gb, &running, leased, waited);
                if matches!(v, GateVerdict::Allow) {
                    state.lease_until = now + LEASE_MS;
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

    /// The cases of `heavy-command-gate.test.ts` "knows tsc however a chat starts it" (TS 4f2929a3f).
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

    /// The cases of `heavy-command-gate.test.ts` "looks past node's options for the other tools too,
    /// and into PowerShell and cmd" (TS 4f2929a3f).
    #[test]
    fn looks_past_runtime_options_and_into_powershell_and_cmd() {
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
    }

    #[test]
    fn splits_a_command_line_at_its_operators_outside_quotes() {
        let s = |v: &[&str]| v.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        assert_eq!(
            command_segments(r#"cd x && FOO=1 npx jest "a b.spec.ts" | tee log; echo "x && y""#),
            vec![s(&["cd", "x"]), s(&["FOO=1", "npx", "jest", "a b.spec.ts"]), s(&["tee", "log"]), s(&["echo", "x && y"])]
        );
    }

    #[test]
    fn process_detection_matches_ts() {
        assert!(is_heavy_process(r#""node" --max-old-space-size=4096 C:\r\node_modules\typescript\lib\tsc.js --noEmit"#));
        assert!(!is_heavy_process("node /r/node_modules/typescript/lib/tsc.js -w"));
        assert!(is_heavy_process("node /repo/node_modules/jest/bin/jest.js --maxWorkers=2"));
        assert!(is_heavy_process(r"C:\proj\node_modules\.bin\tsc.cmd --noEmit"));
        assert!(is_heavy_process("bun test tests/unit"));
        assert!(is_heavy_process("python3 -m pytest -q"));
        assert!(!is_heavy_process("node /repo/node_modules/@playwright/mcp/cli.js"));
        assert!(!is_heavy_process("node /repo/node_modules/typescript/bin/tsc -w"));
        assert!(!is_heavy_process("node /repo/node_modules/jest/bin/jest.js --watch"));
        assert!(!is_heavy_process("git commit -m 'fix jest runner'"));
    }

    #[test]
    fn decide_heavy_gate_covers_allow_low_memory_wait_and_timeout() {
        assert_eq!(
            decide_heavy_gate("git status", Some(500), 10.0, &[], false, 0),
            GateVerdict::Allow
        );
        match decide_heavy_gate("npx jest", Some(5 * 1024), 10.0, &[], false, 0) {
            GateVerdict::Deny(r) => {
                assert!(r.contains("5.0 GB of memory free (under 10 GB)"));
                assert!(r.contains("Call memory_wait"));
                assert!(r.contains("--maxWorkers=1"));
            }
            other => panic!("expected deny, got {other:?}"),
        }
        // block_gb = 0 disables low-memory refusal
        assert_eq!(
            decide_heavy_gate("npx jest", Some(500), 0.0, &[], false, 0),
            GateVerdict::Allow
        );
        // Active heavy process -> wait, then deny after HEAVY_QUEUE_WAIT_MS
        let running = vec![ProcLine { pid: 123, cmdline: "bun test".into() }];
        assert!(matches!(
            decide_heavy_gate("npx jest", Some(20 * 1024), 10.0, &running, false, 30_000),
            GateVerdict::Wait(_)
        ));
        match decide_heavy_gate("npx jest", Some(20 * 1024), 10.0, &running, false, HEAVY_QUEUE_WAIT_MS) {
            GateVerdict::Deny(r) => {
                assert!(r.contains("pid 123: bun test"));
                assert!(r.contains("after 5 min"));
            }
            other => panic!("expected queue deny, got {other:?}"),
        }
    }

    #[test]
    fn filter_running_heavy_processes_excludes_own_pid() {
        let procs = vec![
            ProcLine { pid: 42, cmdline: "bun test tests/unit".into() },
            ProcLine { pid: 99, cmdline: "python3 -m pytest -q".into() },
            ProcLine { pid: 100, cmdline: "git status".into() },
        ];
        let running = filter_running_heavy_processes(procs, 42);
        assert_eq!(running.len(), 1);
        assert_eq!(running[0].pid, 99);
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
