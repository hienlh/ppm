//! Which shell commands start heavy jobs (`src/services/memory-guard/heavy-command-gate.ts`), and which running
//! processes are heavy jobs. The machine-wide queue that holds them is `heavy_queue`.

use super::heavy_kind::{HeavyJob, HeavyKind};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

/// Seconds the CLI waits for a shell call's `PreToolUse` hook in bypass mode.
pub const SHELL_GATE_HOOK_TIMEOUT_SECONDS: u64 = 600;
/// How long a command waits in the queue before it is refused.
pub const HEAVY_QUEUE_WAIT_MS: i64 = 5 * 60_000;
pub const HEAVY_QUEUE_POLL_MS: i64 = 15_000;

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

/// One simple command: its words with the quotes taken off, which of them began with a quote, which held a character
/// outside any quote, and which held a `$` or a backtick inside double quotes (where the shell still expands them).
struct Segment {
    words: Vec<String>,
    quoted: Vec<bool>,
    bare: Vec<bool>,
    expands: Vec<bool>,
}

/// Splits a shell command line into simple commands at `&&`, `||`, `;`, `|` and newlines outside
/// quotes, unquoting each word (`commandSegments`).
#[cfg(test)]
pub fn command_segments(command: &str) -> Vec<Vec<String>> {
    split_command(command).into_iter().map(|s| s.words).collect()
}

/// `command_segments`, each word paired with whether it is literal text to a POSIX shell: written wholly inside quotes
/// (no bare character, as `"$HOME"/x*` has) and with no `$` or backtick inside double quotes (`"$(ls x*)"` still runs and
/// globs). The shell expands no glob in such a word, so `sed 's/"[^"]*"/x/'` names no file.
pub fn command_segments_quoted(command: &str) -> Vec<Vec<(String, bool)>> {
    split_command(command)
        .into_iter()
        .map(|s| {
            let literal: Vec<bool> = (0..s.words.len()).map(|i| s.quoted[i] && !s.bare[i] && !s.expands[i]).collect();
            s.words.into_iter().zip(literal).collect()
        })
        .collect()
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
    let mut bare_words: Vec<bool> = Vec::new();
    let mut expanding_words: Vec<bool> = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut in_word = false;
    let mut word_quoted = false;
    let mut word_bare = false;
    let mut word_expands = false;

    /// What a word ended with: its text and the three marks `Segment` keeps per word.
    struct Marks<'a> {
        quoted: &'a mut bool,
        bare: &'a mut bool,
        expands: &'a mut bool,
    }
    #[allow(clippy::too_many_arguments)]
    fn end_word(
        words: &mut Vec<String>,
        quoted_words: &mut Vec<bool>,
        bare_words: &mut Vec<bool>,
        expanding_words: &mut Vec<bool>,
        word: &mut String,
        in_word: &mut bool,
        marks: Marks<'_>,
    ) {
        if *in_word {
            words.push(std::mem::take(word));
            quoted_words.push(*marks.quoted);
            bare_words.push(*marks.bare);
            expanding_words.push(*marks.expands);
        }
        word.clear();
        *in_word = false;
        *marks.quoted = false;
        *marks.bare = false;
        *marks.expands = false;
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
                if q == '"' && (c == '$' || c == '`') {
                    word_expands = true;
                }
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
            end_word(&mut words, &mut quoted_words, &mut bare_words, &mut expanding_words, &mut word, &mut in_word, Marks { quoted: &mut word_quoted, bare: &mut word_bare, expands: &mut word_expands });
            if !words.is_empty() {
                segments.push(Segment {
                    words: std::mem::take(&mut words),
                    quoted: std::mem::take(&mut quoted_words),
                    bare: std::mem::take(&mut bare_words),
                    expands: std::mem::take(&mut expanding_words),
                });
            }
            quoted_words.clear();
            bare_words.clear();
            expanding_words.clear();
            if (c == '&' || c == '|') && chars.get(i + 1) == Some(&c) {
                i += 1;
            }
            i += 1;
            continue;
        }
        if c.is_whitespace() {
            end_word(&mut words, &mut quoted_words, &mut bare_words, &mut expanding_words, &mut word, &mut in_word, Marks { quoted: &mut word_quoted, bare: &mut word_bare, expands: &mut word_expands });
            i += 1;
            continue;
        }
        word.push(c);
        in_word = true;
        word_bare = true;
        i += 1;
    }
    end_word(&mut words, &mut quoted_words, &mut bare_words, &mut expanding_words, &mut word, &mut in_word, Marks { quoted: &mut word_quoted, bare: &mut word_bare, expands: &mut word_expands });
    if !words.is_empty() {
        segments.push(Segment { words, quoted: quoted_words, bare: bare_words, expands: expanding_words });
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

/// What a classification may read from disk to see a job the words alone do not show (a git hook, a
/// Python script's imports): the folder the command runs in, followed through `cd`, and the variables
/// set earlier on the line (`HUSKY=0`). `cwd: None` reads the words alone.
#[derive(Debug, Clone, Default)]
pub struct Probe {
    pub cwd: Option<std::path::PathBuf>,
    pub env: Vec<(String, String)>,
    /// Hook scripts are read one level deep: a hook's own `git` commands are not followed.
    pub depth: u8,
}

impl Probe {
    pub fn words_only() -> Probe {
        Probe::default()
    }
    pub fn at(cwd: impl Into<std::path::PathBuf>) -> Probe {
        Probe { cwd: Some(cwd.into()), env: Vec::new(), depth: 0 }
    }
    /// The value a variable has for this command (the last assignment wins).
    pub fn var(&self, name: &str) -> Option<&str> {
        self.env.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    fn change_dir(&mut self, dir: &str) {
        if let Some(cwd) = self.cwd.as_mut() {
            let dir = dir.trim_matches(['"', '\'']);
            if dir.is_empty() || dir == "-" || dir.starts_with('~') || dir.starts_with('$') {
                return;
            }
            *cwd = cwd.join(dir);
        }
    }
}

/// A heavy job one simple command starts: its kind and how to name it.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub kind: HeavyKind,
    pub label: String,
}

pub(crate) fn hit(kind: HeavyKind) -> Option<Hit> {
    Some(Hit { kind, label: kind.label().to_owned() })
}

fn hit_if(cond: bool, kind: HeavyKind) -> Option<Hit> {
    if cond {
        hit(kind)
    } else {
        None
    }
}

/// The heavier of two hits, by estimate (the first on a tie).
pub(crate) fn heavier_hit(a: Option<Hit>, b: Option<Hit>) -> Option<Hit> {
    let b_heavier = matches!((&a, &b), (Some(x), Some(y)) if y.kind.estimate_gb() > x.kind.estimate_gb());
    if b_heavier || a.is_none() {
        b
    } else {
        a
    }
}

fn tool_kind(p: &str) -> HeavyKind {
    match p {
        "tsc" | "vue-tsc" => HeavyKind::TypeCheck,
        "pytest" => HeavyKind::Pytest,
        _ => HeavyKind::TestRunner,
    }
}

/// `NAME=value` and `$env:NAME=value` as one word: the name and the value.
fn env_assignment(w: &str) -> Option<(String, String)> {
    if !is_leading_env_assign(w) {
        return None;
    }
    let w = if w.as_bytes().get(..5).is_some_and(|p| p.eq_ignore_ascii_case(b"$env:")) { &w[5..] } else { w };
    let (k, v) = w.split_once('=')?;
    Some((k.to_owned(), v.to_owned()))
}

/// Whether one simple command starts a heavy job (`isHeavySegment`). `quoted` marks the words that
/// began with a quote; a shorter slice (or none) reads the rest as unquoted.
pub fn is_heavy_segment(words: &[String], quoted: &[bool]) -> bool {
    segment_hit(words, quoted, &Probe::words_only()).is_some()
}

/// The heavy job one simple command starts, if any. With a `probe` that has a folder, a `git` command
/// whose hooks run a heavy job and a Python script that imports a model library are heavy too.
pub(crate) fn segment_hit(words: &[String], quoted: &[bool], probe: &Probe) -> Option<Hit> {
    let is_quoted = |i: usize| quoted.get(i).copied().unwrap_or(false);
    let mut i = 0;
    let mut first: Option<&str> = None;
    let mut local = probe.clone();
    // Leading assignments: `FOO=1`, `$env:NODE_OPTIONS=…`, `export X=…`, `cross-env A=B`, and
    // PowerShell's `$out = node …` / `$out=node …`, which keeps a command's output in a variable. A
    // quoted word there is a string, not a command (`$tool = "tsc"`): running one takes `&`.
    loop {
        let w = words.get(i)?;
        if is_leading_env_assign(w) {
            if let Some(kv) = env_assignment(w) {
                local.env.push(kv);
            }
            i += 1;
            continue;
        }
        if is_ps_variable(w) && words.get(i + 1).map(String::as_str) == Some("=") {
            if is_quoted(i + 2) {
                return None;
            }
            i += 2;
            continue;
        }
        if let Some(value) = ps_inline_assignment_value(w) {
            if is_quoted(i) {
                return None;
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
    let probe = &local;
    let mut prog = program_name(first.unwrap_or(&words[i]));
    let mut rest: &[String] = &words[i + 1..];
    loop {
        if prog == "bun" && rest.first().map(String::as_str) == Some("x") && rest.len() > 1 {
            // `bun x tsc` is `bunx tsc`.
            prog = "bunx".to_owned();
            rest = &rest[1..];
        } else if let Some(after) = super::heavy_python_ml::python_runner_rest(&prog, rest) {
            // `uv run …`, `poetry run …`, `conda run -n env …`: the job is the command they run.
            let Some(next) = after.first() else {
                return None;
            };
            prog = program_name(next);
            rest = &after[1..];
        } else if is_wrapper(&prog) && !rest.is_empty() {
            let package_runner = is_package_runner(&prog);
            while rest.len() > 1 && rest[0].starts_with('-') {
                let skip = if package_runner && is_package_runner_flag_with_value(&rest[0]) { 2 } else { 1 };
                rest = &rest[skip.min(rest.len())..];
            }
            let Some(next) = rest.first() else {
                return None;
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
            return None;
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
            return None;
        };
        if is_shell(&prog) || at == rest.len() - 1 {
            return command_hit(&rest[at], &mut probe.clone());
        }
        // `rest` is always a tail of `words`, so its quote marks are the same tail of `quoted`.
        let offset = words.len() - rest.len() + at;
        let rest_quoted = quoted.get(offset..).unwrap_or(&[]);
        return segment_hit(&rest[at..], rest_quoted, probe);
    }
    let watching = watching_for(&prog, rest);
    if prog == "node" || prog == "bun" {
        // `node [options] node_modules/jest/bin/jest.js …`: the script names the tool.
        let (script, args, runtime_watching) = match runtime_script(&prog, rest) {
            RuntimeRun::Inline => return None,
            RuntimeRun::Nothing => (String::new(), &[] as &[String], false),
            RuntimeRun::Script { script, rest, watching } => {
                (ungrouped(script).to_ascii_lowercase().replace('\\', "/"), rest, watching)
            }
        };
        let watching_tool = |tool: &str| runtime_watching || watching_for(tool, args);
        if prog == "node" || script.contains('/') {
            if node_script_tsc_re().is_match(&script) {
                return hit_if(!watching_tool("tsc"), HeavyKind::TypeCheck);
            }
            if node_script_test_runner_re().is_match(&script) {
                return hit_if(!watching_tool(&prog), HeavyKind::TestRunner);
            }
            if node_script_bundler_re().is_match(&script) {
                return hit_if(
                    args.iter().any(|w| w == "build") || (script.contains("webpack") && !watching_tool(&prog)),
                    HeavyKind::Bundler,
                );
            }
            if node_script_playwright_re().is_match(&script) {
                return hit_if(args.first().map(String::as_str) == Some("test"), HeavyKind::BrowserTests);
            }
            if prog == "node" {
                return None;
            }
        }
    }
    if is_heavy_tool(&prog) {
        return hit_if(!watching, tool_kind(&prog));
    }
    if prog == "webpack" || prog == "webpack-cli" {
        return hit_if(!watching, HeavyKind::Bundler);
    }
    if matches!(prog.as_str(), "vite" | "next" | "nuxt" | "astro") {
        return hit_if(rest.first().map(String::as_str) == Some("build"), HeavyKind::Bundler);
    }
    if prog == "playwright" {
        return hit_if(rest.first().map(String::as_str) == Some("test"), HeavyKind::BrowserTests);
    }
    if prog == "cypress" {
        return hit_if(rest.first().map(String::as_str) == Some("run"), HeavyKind::BrowserTests);
    }
    if prog == "nx" {
        return hit_if(
            matches!(rest.first().map(String::as_str), Some("run-many" | "affected" | "test" | "build" | "e2e")),
            HeavyKind::ScriptGoal,
        );
    }
    if prog == "git" {
        return super::heavy_git_hooks::git_hook_hit(rest, probe);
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
            return hit_if(!watching, HeavyKind::BunTest);
        }
        if is_heavy_tool(&goal) {
            return hit_if(!watching, tool_kind(&goal));
        }
        if is_script_goal(&goal) {
            return hit_if(!watching, HeavyKind::ScriptGoal);
        }
        return None;
    }
    if matches!(prog.as_str(), "docker" | "docker-compose" | "podman") {
        if prog == "docker-compose" {
            return hit_if(matches!(rest.first().map(String::as_str), Some("up" | "run" | "build")), HeavyKind::Docker);
        }
        if matches!(rest.first().map(String::as_str), Some("run" | "build")) {
            return hit(HeavyKind::Docker);
        }
        return hit_if(
            rest.first().map(String::as_str) == Some("compose")
                && matches!(rest.get(1).map(String::as_str), Some("up" | "run" | "build")),
            HeavyKind::Docker,
        );
    }
    if prog == "cargo" {
        return hit_if(matches!(rest.first().map(String::as_str), Some("build" | "test")), HeavyKind::Cargo);
    }
    if prog == "dotnet" {
        return hit_if(matches!(rest.first().map(String::as_str), Some("build" | "test")), HeavyKind::JvmDotnet);
    }
    if prog == "mvn" || prog == "mvnw" {
        return hit_if(
            rest.iter().any(|w| matches!(w.as_str(), "test" | "package" | "install" | "verify" | "compile")),
            HeavyKind::JvmDotnet,
        );
    }
    if prog == "gradle" || prog == "gradlew" {
        return hit_if(rest.iter().any(|w| matches!(w.as_str(), "test" | "build" | "assemble" | "check")), HeavyKind::JvmDotnet);
    }
    if super::heavy_python_ml::is_python(&prog) {
        return super::heavy_python_ml::python_hit(rest, probe);
    }
    super::heavy_python_ml::model_cli_hit(&prog, rest)
}

/// Whether a shell command starts a heavy job in any of its simple commands (`isHeavyCommand`), from
/// its words alone.
pub fn is_heavy_command(command: &str) -> bool {
    command_hit(command, &mut Probe::words_only()).is_some()
}

/// An assignment a simple command makes for the commands after it on the line: `HUSKY=0`,
/// `export HUSKY=0`, `$env:HUSKY = '0'`, `$env:HUSKY=0`, `set HUSKY=0`.
fn line_assignments(words: &[String]) -> Option<Vec<(String, String)>> {
    let words: &[String] = match words.first().map(String::as_str) {
        Some("export" | "set") => &words[1..],
        _ => words,
    };
    if words.len() == 3 && words[1] == "=" && words[0].to_ascii_lowercase().starts_with("$env:") {
        return Some(vec![(words[0][5..].to_owned(), words[2].clone())]);
    }
    if words.is_empty() {
        return None;
    }
    words.iter().map(|w| env_assignment(w)).collect()
}

/// The heaviest job a command line starts, reading what `probe` lets it read. Folder changes (`cd`,
/// `Set-Location`, `pushd`) and assignments on the line apply to the commands after them.
pub(crate) fn command_hit(command: &str, probe: &mut Probe) -> Option<Hit> {
    let mut found = None;
    for seg in split_command(command) {
        let first = seg.words.first().map(|w| program_name(w)).unwrap_or_default();
        if matches!(first.as_str(), "cd" | "set-location" | "sl" | "pushd" | "chdir") {
            if let Some(dir) = seg.words.iter().skip(1).find(|w| !w.starts_with('-')) {
                probe.change_dir(ungrouped(dir));
            }
            continue;
        }
        if let Some(vars) = line_assignments(&seg.words) {
            probe.env.extend(vars);
            continue;
        }
        found = heavier_hit(found, segment_hit(&seg.words, &seg.quoted, probe));
    }
    found
}

/// The heavy job a shell command starts, run in `cwd`: what its words say, its git hooks and its Python
/// script's imports included. Reads the disk (and runs `git rev-parse` for a git command), so it is
/// called off the async threads.
pub fn heavy_job_for(command: &str, cwd: Option<&std::path::Path>) -> Option<HeavyJob> {
    let mut probe = match cwd {
        Some(dir) => Probe::at(dir),
        None => Probe::words_only(),
    };
    let found = command_hit(command, &mut probe)?;
    Some(HeavyJob::of(found.kind, command, found.label))
}

/// Whether a command may start a heavy job once the disk is read: heavy by its words, or a git or
/// Python command whose hooks or script decide. Cheap and pure, for the chat loop to pick the calls
/// it sends through the gate.
pub fn may_be_heavy(command: &str) -> bool {
    is_heavy_command(command)
        || split_command(command).iter().any(|seg| {
            seg.words.iter().take(8).any(|w| {
                let p = program_name(w);
                p == "git" || super::heavy_python_ml::is_python(&p)
            })
        })
}

/// Command lines of running heavy jobs, each with the kind of job it is.
fn heavy_process_res() -> &'static [(Regex, HeavyKind)] {
    static RES: OnceLock<Vec<(Regex, HeavyKind)>> = OnceLock::new();
    RES.get_or_init(|| {
        let mut patterns: Vec<(&str, HeavyKind)> = vec![
            (r"[\\/](jest|jest-cli)[\\/]bin[\\/]jest(\.js)?\b", HeavyKind::TestRunner),
            (r"[\\/]\.bin[\\/]jest(\.cmd)?\b", HeavyKind::TestRunner),
            (r"[\\/]vitest[\\/]vitest\.mjs\b", HeavyKind::TestRunner),
            (r"[\\/]\.bin[\\/]vitest(\.cmd)?\b", HeavyKind::TestRunner),
            (r"[\\/]typescript[\\/]bin[\\/]tsc\b", HeavyKind::TypeCheck),
            (r"[\\/]typescript[\\/]lib[\\/]tsc\.js\b", HeavyKind::TypeCheck),
            (r"[\\/]\.bin[\\/]tsc(\.cmd)?\b", HeavyKind::TypeCheck),
            (r"[\\/]vue-tsc[\\/]bin[\\/]", HeavyKind::TypeCheck),
            (r#"[\\/]vite[\\/]bin[\\/]vite\.js["\s]+build\b"#, HeavyKind::Bundler),
            (r#"[\\/]next[\\/]dist[\\/]bin[\\/]next["\s]+build\b"#, HeavyKind::Bundler),
            (r"[\\/]webpack(-cli)?[\\/]bin[\\/]", HeavyKind::Bundler),
            (r#"playwright[\\/]cli\.js["\s]+test\b"#, HeavyKind::BrowserTests),
            (r#"[\\/]\.bin[\\/]playwright(\.cmd)?["\s]+test\b"#, HeavyKind::BrowserTests),
            (r#"\bbun(\.exe)?"?\s+test\b"#, HeavyKind::BunTest),
            (r"[\\/]pytest(\.exe)?\b", HeavyKind::Pytest),
            (r#"^"?pytest\b"#, HeavyKind::Pytest),
            (r#"python[0-9.]*(\.exe)?"?\s+-m\s+pytest\b"#, HeavyKind::Pytest),
            (r#"[\\/]cypress(\.cmd)?"?\s+run\b"#, HeavyKind::BrowserTests),
        ];
        patterns.extend(super::heavy_python_ml::PROCESS_PATTERNS.iter().map(|p| (*p, HeavyKind::PythonMl)));
        patterns
            .into_iter()
            .map(|(p, k)| (Regex::new(&format!("(?i){p}")).expect("heavy_process_res"), k))
            .collect()
    })
}

/// The kind of heavy job a running process's command line is, if it is one.
pub fn heavy_process_kind(cmdline: &str) -> Option<HeavyKind> {
    if not_heavy_process_re().is_match(cmdline) {
        return None;
    }
    heavy_process_res().iter().find(|(re, _)| re.is_match(cmdline)).map(|(_, k)| *k)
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
    heavy_process_kind(cmdline).is_some()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcLine {
    pub pid: u32,
    pub cmdline: String,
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

    /// Each heavy command and process is named by the kind of job it is, which sets the memory held for it.
    #[test]
    fn commands_and_processes_carry_their_kind() {
        let kind = |c: &str| heavy_job_for(c, None).map(|j| j.kind);
        assert_eq!(kind("npx tsc --noEmit"), Some(HeavyKind::TypeCheck));
        assert_eq!(kind("node node_modules/jest/bin/jest.js"), Some(HeavyKind::TestRunner));
        assert_eq!(kind("npx vitest run"), Some(HeavyKind::TestRunner));
        assert_eq!(kind("bun test"), Some(HeavyKind::BunTest));
        assert_eq!(kind("npm run typecheck"), Some(HeavyKind::ScriptGoal));
        assert_eq!(kind("pnpm exec vitest"), Some(HeavyKind::TestRunner));
        assert_eq!(kind("npm run tsc"), Some(HeavyKind::TypeCheck), "a script named for a tool is that tool");
        assert_eq!(kind("vite build"), Some(HeavyKind::Bundler));
        assert_eq!(kind("npx playwright test"), Some(HeavyKind::BrowserTests));
        assert_eq!(kind("cargo test"), Some(HeavyKind::Cargo));
        assert_eq!(kind("dotnet test"), Some(HeavyKind::JvmDotnet));
        assert_eq!(kind("docker compose up"), Some(HeavyKind::Docker));
        assert_eq!(kind("python3 -m pytest"), Some(HeavyKind::Pytest));
        assert_eq!(kind("npx tsc --noEmit && npx jest"), Some(HeavyKind::TestRunner), "the heavier of the two");
        assert_eq!(kind("git status"), None);
        assert_eq!(heavy_job_for("node --max-old-space-size=6144 node_modules/typescript/bin/tsc", None).unwrap().estimate_gb, 6.5);

        assert_eq!(heavy_process_kind("node /r/node_modules/typescript/lib/tsc.js --noEmit"), Some(HeavyKind::TypeCheck));
        assert_eq!(heavy_process_kind("node /r/node_modules/vitest/vitest.mjs run"), Some(HeavyKind::TestRunner));
        assert_eq!(heavy_process_kind("bun test tests/unit"), Some(HeavyKind::BunTest));
        assert_eq!(heavy_process_kind("python -m whisper a.mp3"), Some(HeavyKind::PythonMl));
        assert_eq!(heavy_process_kind("node /r/node_modules/typescript/lib/tsc.js -w"), None);
    }

    #[test]
    fn may_be_heavy_sends_git_and_python_to_the_gate_and_little_else() {
        for c in ["npx jest", "git commit -m x", "cd x && git push", "python run.py", "uv run python x.py"] {
            assert!(may_be_heavy(c), "{c}");
        }
        for c in ["ls -la", "cat x", "echo hi", "node scripts/hello.js"] {
            assert!(!may_be_heavy(c), "{c}");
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
