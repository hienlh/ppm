//! Read-only bash and PowerShell command classifiers for the PPM Assistant.
//! Port of `services/assistant/readonly-shell/` (pin `b22b8718`).
pub(crate) mod argv;
#[cfg(test)]
mod bash_classifier_tests;
pub(crate) mod command_specs;
pub(crate) mod git_spec;
#[cfg(test)]
mod git_spec_tests;
pub(crate) mod lexer;
pub(crate) mod powershell;
mod smart_git_spec;
pub(crate) mod tool_specs;

use super::{
    private_paths::{canonical_path, is_inside, is_private_path, private_root_within},
    tool_policy::{assistant_read_roots, PolicyContext},
};
use lexer::{lex_bash, BashOp, BashToken, BashWord};
use std::path::PathBuf;

const MAX_COMMAND_LENGTH: usize = 4096;
const UNJUDGED_SYNTAX: &str = "the command uses shell syntax PPM does not judge (expansion, substitution, globbing, redirection or escapes)";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ShellVerdict {
    Readonly(String),
    Ask(String),
}

impl ShellVerdict {
    pub(crate) fn readonly(reason: impl Into<String>) -> Self {
        Self::Readonly(reason.into())
    }
    pub(crate) fn ask(reason: impl Into<String>) -> Self {
        Self::Ask(reason.into())
    }
    pub(crate) fn is_ask(&self) -> bool {
        matches!(self, Self::Ask(_))
    }
}

fn expand_path(raw: &str, home: &std::path::Path, platform: &str) -> String {
    if raw == "~" {
        return home.to_string_lossy().into_owned();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home.join(rest).to_string_lossy().into_owned();
    }
    if platform == "win32" {
        if let Some(rest) = raw.strip_prefix("~\\") {
            return home.join(rest).to_string_lossy().into_owned();
        }
        let b = raw.as_bytes();
        if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b'/' {
            let drive = (b[1] as char).to_ascii_uppercase();
            return format!("{drive}:\\{}", raw[3..].replace('/', "\\"));
        }
    }
    raw.to_owned()
}

fn windows_text_refusal(raw: &str, target: &str) -> Option<&'static str> {
    let rb = raw.as_bytes();
    if rb.len() >= 2 && matches!(rb[0], b'/' | b'\\') && matches!(rb[1], b'/' | b'\\') {
        return Some("it names a network or device path");
    }
    let tb = target.as_bytes();
    let has_drive = tb.len() >= 3 && tb[0].is_ascii_alphabetic() && tb[1] == b':' && matches!(tb[2], b'\\' | b'/');
    if !has_drive {
        return Some("it does not start with a drive (a relative, network or device path)");
    }
    if target[3..].contains(':') {
        return Some("it names an NTFS alternate data stream");
    }
    let after_home = if raw == "~" {
        ""
    } else if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        rest
    } else {
        raw
    };
    if after_home.contains('~') {
        return Some("a `~` inside a Windows path may be a short 8.3 name for another folder");
    }
    None
}

/// Whether `raw` — a path exactly as the program will receive it — may be read unasked.
/// Matches `readonly-path-check.ts:judgeReadPath`.
pub(crate) fn judge_read_path(raw: &str, ctx: &PolicyContext, recursive: bool) -> ShellVerdict {
    judge_read_path_as(raw, ctx, recursive, false)
}

/// `judge_read_path` for a program that `parses` the file rather than only printing it (`sqlite3`
/// runs a database's own views and triggers through SQLite's parser, `file` runs libmagic over it):
/// a file the user sent, which may be someone else's and built to attack that parser, is never
/// granted to it. `recursive`: the program walks the folder (`find`, `grep -r`, `du`, `git`).
pub(crate) fn judge_read_path_as(raw: &str, ctx: &PolicyContext, recursive: bool, parses: bool) -> ShellVerdict {
    if raw.is_empty() || raw != raw.trim() {
        return ShellVerdict::ask("a path is blank or has surrounding whitespace");
    }
    let platform = ctx.effective_platform();
    let target_str = expand_path(raw, &ctx.places.home, platform);
    if platform == "win32" {
        if let Some(refusal) = windows_text_refusal(raw, &target_str) {
            return ShellVerdict::ask(format!("{raw}: {refusal}"));
        }
    }
    let target = PathBuf::from(&target_str);
    if !target.is_absolute() {
        return ShellVerdict::ask(format!("{raw} is a relative path, judged against a working directory PPM cannot vouch for"));
    }
    let Some(resolved) = canonical_path(&target) else {
        return ShellVerdict::ask(format!("{raw} cannot be resolved"));
    };
    if !recursive && !parses && ctx.granted_files.iter().any(|g| *g == resolved) {
        return ShellVerdict::readonly(format!("{raw} is a file the user sent to this conversation"));
    }
    let roots = assistant_read_roots(&ctx.project_roots, &ctx.places, &ctx.install_root);
    if is_private_path(&resolved, &ctx.places, &roots) {
        return ShellVerdict::ask(format!("{raw} is private to the user"));
    }
    if !roots.iter().any(|root| is_inside(&resolved, root)) {
        return ShellVerdict::ask(format!("{raw} is outside every registered project and PPM's install folder"));
    }
    if recursive && private_root_within(&resolved, &ctx.places).is_some() {
        return ShellVerdict::ask(format!("{raw} holds a private folder that a recursive read would walk into"));
    }
    ShellVerdict::readonly(format!("{raw} is inside a read root"))
}

pub(crate) fn judge_read_paths(paths: &[String], ctx: &PolicyContext, recursive: bool) -> ShellVerdict {
    judge_read_paths_as(paths, ctx, recursive, false)
}

pub(crate) fn judge_read_paths_as(paths: &[String], ctx: &PolicyContext, recursive: bool, parses: bool) -> ShellVerdict {
    for p in paths {
        let v = judge_read_path_as(p, ctx, recursive, parses);
        if v.is_ask() {
            return v;
        }
    }
    ShellVerdict::readonly("every part of the command only reads")
}

pub(crate) fn judge_working_directory(ctx: &PolicyContext, recursive: bool) -> ShellVerdict {
    let Some(cwd) = ctx.cwd.as_deref().and_then(|p| p.to_str()) else {
        return ShellVerdict::ask("it acts on a working directory PPM cannot vouch for");
    };
    judge_read_path(cwd, ctx, recursive)
}

/// Whether a bash command only reads what the Assistant may read unasked.
/// Port of `bash-readonly-classifier.ts:classifyBashCommand`, which also asks about a double-quoted
/// backslash and `grep`'s unquoted `--include=*.md` (see `docs/deviations.md`).
pub(crate) fn classify_bash_command(command: &str, ctx: &PolicyContext) -> ShellVerdict {
    classify_bash_command_with_policy(command, ctx, false)
}

/// Same bash classifier under Smart approvals' wider `policy: "smart"` rule (`git fetch`,
/// extra read-only `git` subcommands, and `gh` read commands).
pub(crate) fn classify_bash_command_smart(command: &str, ctx: &PolicyContext) -> ShellVerdict {
    classify_bash_command_with_policy(command, ctx, true)
}

fn classify_bash_command_with_policy(
    command: &str,
    ctx: &PolicyContext,
    smart_policy: bool,
) -> ShellVerdict {
    if command.trim().is_empty() {
        return ShellVerdict::ask("the command is empty");
    }
    if command.len() > MAX_COMMAND_LENGTH {
        return ShellVerdict::ask("the command is longer than PPM judges");
    }
    let Some(tokens) = lex_bash(command) else {
        return ShellVerdict::ask(UNJUDGED_SYNTAX);
    };
    let mut segments: Vec<(Vec<BashWord>, bool)> = vec![(Vec::new(), false)];
    for tok in tokens {
        match tok {
            BashToken::Op(op) => segments.push((Vec::new(), op == BashOp::Pipe)),
            BashToken::Word(word) => segments.last_mut().unwrap().0.push(word),
            BashToken::Redirect(_) => {}
        }
    }
    for (words, piped) in segments {
        let verdict = judge_segment(&words, piped, ctx, smart_policy);
        if verdict.is_ask() {
            return verdict;
        }
    }
    ShellVerdict::readonly("every part of the command only reads inside a read root")
}

fn judge_segment(
    words: &[BashWord],
    piped: bool,
    ctx: &PolicyContext,
    smart_policy: bool,
) -> ShellVerdict {
    let Some(BashWord { value: name, quoted, .. }) = words.first() else {
        return ShellVerdict::ask("a part of the command is empty");
    };
    if *quoted {
        return ShellVerdict::ask("the program name is quoted");
    }
    if name.contains('=') {
        return ShellVerdict::ask("the command starts with a variable assignment");
    }
    if name.contains('/') {
        return ShellVerdict::ask(format!("{name} is a path, which may name a program other than the one listed"));
    }
    if !command_specs::is_known_readonly_command(name) {
        return ShellVerdict::ask(format!("{name} is not a program PPM knows to only read"));
    }
    if piped && !command_specs::is_pipe_filter(name) {
        return ShellVerdict::ask(format!("{name} after | is not a filter that only reads its input"));
    }
    let argv: Vec<String> = words.iter().map(|w| w.value.clone()).collect();
    let globs_only_filter = words[1..].iter().enumerate().all(|(i, word)| {
        !word.globbed || (name == "grep" && command_specs::is_grep_name_filter(&argv[1..], i, ctx))
    });
    if !globs_only_filter {
        return ShellVerdict::ask(UNJUDGED_SYNTAX);
    }
    command_specs::judge_native_argv_with_policy(&argv, ctx, smart_policy)
}
