//! The run scorecard (ppm/154 phase A): one row per finished turn in `run_outcomes`, graded `clean`, `rough`, `failed`
//! or `cancelled` from what the session trace already sees. Nothing here asks a model.
//!
//! The trace's `Recorder` feeds a [`Tally`] with every event of the running turn and hands the finished [`Outcome`] to
//! the chat's sink (`chat/socket.rs`), which grades it ([`grade`]) and stores it ([`insert`]). A correction is learned
//! one message later: the next person message in the same chat, within [`CORRECTION_WINDOW_MS`], that reads as one
//! ([`is_correction`]) marks the turn before it ([`mark_corrected`]).
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

/// How long after a turn ends a person's next message can still be a correction of it.
pub(crate) const CORRECTION_WINDOW_MS: i64 = 30 * 60 * 1000;
/// Tool errors in one turn from which the turn counts as rough.
pub(crate) const ROUGH_TOOL_ERRORS: u32 = 3;
/// Rows are kept this long; §3's effect windows need months, the session trace is pruned much sooner.
pub(crate) const RETENTION_MS: i64 = 180 * 24 * 60 * 60 * 1000;

/// What one turn did, counted while it ran.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Tally {
    pub started_at: i64,
    /// Which door the turn's message came through (the trace's origin: `ws`, `telegram`, `scheduler`, `session`…).
    pub origin: String,
    pub tool_errors: u32,
    pub errors: u32,
    pub approvals_denied: u32,
    pub hard_limits: u32,
    pub cancelled: bool,
    pub subtype: Option<String>,
    pub cost_usd: Option<f64>,
    pub tokens_in: Option<i64>,
    pub tokens_out: Option<i64>,
    /// Memories the turn read (`m-…` ids named by a `memory_read` / `memory_search` call or its result), for the
    /// effect lines (phase C: a memory is judged only on the runs that used it).
    pub memory_refs: Vec<String>,
    /// Project skills the turn loaded (phase D: a skill lesson is judged only on the runs that loaded its skill): the
    /// Skill tool's name, or a SKILL.md read by path.
    pub skill_refs: Vec<String>,
    /// The tool-use ids of this turn's memory calls, so their results are read for ids too.
    pub memory_calls: Vec<String>,
    /// The person wrote a correction while this turn was running (ppm/196); graded like a correction one message later.
    pub corrected: bool,
    /// The shell commands of this turn's calls still waiting for their result (toolUseId → command), so a result of
    /// `Exit code N` can be read against the program that gave it. Forgotten when the result arrives.
    pub tool_commands: HashMap<String, String>,
}

/// Commands kept per turn while waiting for results, and the longest one kept: past either the call simply counts.
const MAX_PENDING_COMMANDS: usize = 500;
const MAX_COMMAND_CHARS: usize = 8000;

impl Tally {
    pub(crate) fn new(started_at: i64, origin: &str) -> Self {
        Self { started_at, origin: origin.to_owned(), ..Self::default() }
    }

    /// One provider event of this turn.
    pub(crate) fn see(&mut self, event: &Value) {
        if event["type"] == "tool_use" {
            for r in super::turn_text::skill_refs(event) {
                if !self.skill_refs.contains(&r) && self.skill_refs.len() < 50 {
                    self.skill_refs.push(r);
                }
            }
        }
        if event["type"] == "tool_use" {
            if let (Some(id), Some(cmd)) = (event["toolUseId"].as_str(), event["input"]["command"].as_str()) {
                if self.tool_commands.len() < MAX_PENDING_COMMANDS && cmd.len() <= MAX_COMMAND_CHARS {
                    self.tool_commands.insert(id.to_owned(), cmd.to_owned());
                }
            }
        }
        match event["type"].as_str() {
            Some("tool_use") if is_memory_call(event) => {
                if let Some(id) = event["toolUseId"].as_str() {
                    self.memory_calls.push(id.to_owned());
                }
                self.note_memory_ids(&event["input"].to_string());
            }
            Some("tool_result") => {
                let command = event["toolUseId"].as_str().and_then(|id| self.tool_commands.remove(id));
                if event["isError"] == true {
                    let output = event["output"].as_str().unwrap_or("");
                    if !command.is_some_and(|c| exit_is_no_error(&c, output)) {
                        self.tool_errors += 1;
                    }
                } else if event["toolUseId"].as_str().is_some_and(|id| self.memory_calls.iter().any(|c| c == id)) {
                    let output = event["output"].as_str().map(str::to_owned).unwrap_or_else(|| event["output"].to_string());
                    self.note_memory_ids(&output);
                }
            }
            Some("error") => self.errors += 1,
            Some("done") => {
                if let Some(sub) = event["resultSubtype"].as_str() {
                    self.subtype = Some(sub.to_owned());
                }
                if event["cancelledBy"].is_string() || event["resultSubtype"] == "interrupted" {
                    self.cancelled = true;
                }
                if let Some(cost) = event["costUsd"].as_f64().filter(|c| *c > 0.0) {
                    self.cost_usd = Some(cost);
                }
                let usage = &event["usage"];
                if let Some(n) = usage["input_tokens"].as_i64().or_else(|| usage["inputTokens"].as_i64()) {
                    self.tokens_in = Some(n);
                }
                if let Some(n) = usage["output_tokens"].as_i64().or_else(|| usage["outputTokens"].as_i64()) {
                    self.tokens_out = Some(n);
                }
            }
            _ => {}
        }
    }

    fn note_memory_ids(&mut self, text: &str) {
        for id in memory_ids(text) {
            if !self.memory_refs.contains(&id) && self.memory_refs.len() < 200 {
                self.memory_refs.push(id);
            }
        }
    }

    pub(crate) fn finish(self, turn_id: Option<String>, end_kind: &'static str, ended_at: i64) -> Outcome {
        Outcome { turn_id, origin: self.origin.clone(), end_kind, ended_at, tally: self }
    }
}

/// A PPM memory read: `mcp__ppm-tabs__memory_read`, Codex's `ppm_tabs:memory_search`, or a call wrapped as
/// `{server, tool, arguments}`.
fn is_memory_call(event: &Value) -> bool {
    let named = |v: &Value| v.as_str().is_some_and(|t| t.ends_with("memory_read") || t.ends_with("memory_search"));
    named(&event["tool"]) || named(&event["input"]["tool"])
}

/// Every `m-` + 8 hex digits in `text` standing as a word of its own.
pub(crate) fn memory_ids(text: &str) -> Vec<String> {
    let b = text.as_bytes();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i + 10 <= b.len() {
        let starts = b[i] == b'm' && b[i + 1] == b'-' && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'-'));
        let hex = starts && b[i + 2..i + 10].iter().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase());
        let ends = hex && b.get(i + 10).is_none_or(|c| !(c.is_ascii_alphanumeric() || *c == b'-'));
        if ends {
            let id = text[i..i + 10].to_owned();
            if !out.contains(&id) {
                out.push(id);
            }
            i += 10;
        } else {
            i += 1;
        }
    }
    out
}

/// A finished turn as the trace saw it. `end_kind`: `done` (the provider said so), `run_failed`, `no_done` (the
/// provider returned mid-turn) or `consumer_closed` (the reader stopped).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Outcome {
    pub turn_id: Option<String>,
    pub origin: String,
    pub end_kind: &'static str,
    pub ended_at: i64,
    pub tally: Tally,
}

/// What the trace hands the chat's sink.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ScoreEvent {
    Finished(Outcome),
    /// The person's next message corrected the turn with this id.
    Corrected { turn_id: String },
}

pub(crate) type ScoreSink = std::sync::Arc<dyn Fn(ScoreEvent) + Send + Sync>;

/// `clean`, `rough`, `failed` or `cancelled`.
pub(crate) fn grade(o: &Outcome, corrected: bool, spec_verdict: Option<&str>) -> &'static str {
    let sub = o.tally.subtype.as_deref().unwrap_or("");
    if o.tally.cancelled || o.end_kind == "consumer_closed" {
        return "cancelled";
    }
    if o.end_kind == "run_failed" || o.end_kind == "no_done" || sub.starts_with("error") {
        return "failed";
    }
    let spec_bad = spec_verdict.is_some_and(|v| v.ends_with(":broken") || v.ends_with(":empty") || v.ends_with(":timeout"));
    if corrected || o.tally.approvals_denied > 0 || o.tally.errors > 0 || o.tally.tool_errors >= ROUGH_TOOL_ERRORS || spec_bad {
        return "rough";
    }
    "clean"
}

/// What follows a command in a shell line.
#[derive(Clone, Copy, PartialEq)]
enum Sep {
    Pipe,
    And,
    /// `;`, `||`, a newline or a `&` that backgrounds: the next command runs whatever this one did.
    Other,
    End,
}

/// The commands of a shell line, each with its separator. A separator inside quotes, backticks or parentheses does
/// not split, nor does the `&` of a redirect (`2>&1`). None when the line cannot be read (an open quote or paren).
fn split_commands(line: &str) -> Option<Vec<(String, Sep)>> {
    let mut out: Vec<(String, Sep)> = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut depth = 0i32;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            cur.push(c);
            if c == '\\' && q == '"' {
                cur.extend(chars.next());
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\\' => {
                cur.push(c);
                cur.extend(chars.next());
            }
            '\'' | '"' | '`' => {
                quote = Some(c);
                cur.push(c);
            }
            '(' => {
                depth += 1;
                cur.push(c);
            }
            ')' => {
                depth -= 1;
                cur.push(c);
            }
            '|' | '&' | ';' | '\n' if depth == 0 => {
                let redirect = c == '&' && (cur.ends_with('>') || cur.ends_with('<') || chars.peek() == Some(&'>'));
                if redirect {
                    cur.push(c);
                    continue;
                }
                let sep = match c {
                    '|' if chars.peek() == Some(&'|') => {
                        chars.next();
                        Sep::Other
                    }
                    '|' => Sep::Pipe,
                    '&' if chars.peek() == Some(&'&') => {
                        chars.next();
                        Sep::And
                    }
                    _ => Sep::Other,
                };
                if cur.trim().is_empty() {
                    // `a &&\n b`, `;;`, a blank line: no command here, the separator before it stands.
                    cur.clear();
                    continue;
                }
                out.push((std::mem::take(&mut cur), sep));
            }
            _ => cur.push(c),
        }
    }
    if quote.is_some() || depth != 0 {
        return None;
    }
    if !cur.trim().is_empty() {
        out.push((cur, Sep::End));
    }
    Some(out)
}

/// The words of one command, quotes removed.
fn shell_words(cmd: &str) -> Vec<String> {
    let (mut words, mut cur, mut quote, mut open) = (Vec::new(), String::new(), None::<char>, false);
    for c in cmd.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                open = true;
            }
            (None, c) if c.is_whitespace() => {
                if open || !cur.is_empty() {
                    words.push(std::mem::take(&mut cur));
                    open = false;
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if open || !cur.is_empty() {
        words.push(cur);
    }
    words
}

fn is_assignment(w: &str) -> bool {
    w.split_once('=').is_some_and(|(name, _)| !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !name.starts_with(|c: char| c.is_ascii_digit()))
}

fn basename(w: &str) -> &str {
    w.rsplit('/').next().unwrap_or(w)
}

/// The program a command runs and its arguments, past `VAR=x`, `env [-i] [-u NAME] [VAR=x]`, `timeout [opts] N`,
/// `time`, `nice [-n N]`, `command` and `npx`.
fn program_of(words: &[String]) -> Option<(String, Vec<String>)> {
    let mut i = 0;
    loop {
        let w = words.get(i)?;
        if is_assignment(w) {
            i += 1;
            continue;
        }
        match basename(w) {
            "env" => {
                i += 1;
                while let Some(a) = words.get(i) {
                    if matches!(a.as_str(), "-u" | "-C" | "-S") {
                        i += 2;
                    } else if a.starts_with('-') || is_assignment(a) {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            "timeout" => {
                i += 1;
                while let Some(a) = words.get(i).filter(|a| a.starts_with('-')) {
                    i += if matches!(a.as_str(), "-k" | "-s" | "--kill-after" | "--signal") { 2 } else { 1 };
                }
                i += 1; // the duration
            }
            "time" | "command" | "npx" | "nice" => {
                let nice = basename(w) == "nice";
                i += 1;
                while let Some(a) = words.get(i).filter(|a| a.starts_with('-')) {
                    i += if nice && a == "-n" { 2 } else { 1 };
                }
            }
            prog => return Some((prog.to_owned(), words.get(i + 1..).unwrap_or_default().to_vec())),
        }
    }
}

/// A command that cannot fail in a way worth a word, so a `&&` chain it leads is judged by what follows.
fn is_harmless(words: &[String]) -> bool {
    words.iter().all(|w| is_assignment(w))
        || program_of(words).is_some_and(|(p, _)| matches!(p.as_str(), "cd" | "echo" | "printf" | "export" | "sleep" | "true" | ":" | "pwd" | "unset"))
}

/// Whether this program's exit status `code` (1..=123) is its answer rather than a failure: "no match" and "differs"
/// for the programs that say it with 1, "tests failed" for a test runner, "not active" for `systemctl is-active`.
fn is_answer(words: &[String], code: u32) -> bool {
    let Some((prog, args)) = program_of(words) else { return false };
    let arg = |n: usize| args.get(n).map(String::as_str);
    match prog.as_str() {
        "grep" | "egrep" | "fgrep" | "rg" | "diff" | "cmp" | "test" | "[" | "[[" => code == 1,
        "pytest" | "jest" | "vitest" => true,
        "cargo" => matches!(arg(0), Some("test" | "nextest")),
        "bun" | "go" | "yarn" | "pnpm" => arg(0) == Some("test"),
        "npm" => arg(0) == Some("test") || (arg(0) == Some("run") && arg(1) == Some("test")),
        "systemctl" => args.iter().any(|a| matches!(a.as_str(), "is-active" | "is-enabled" | "is-failed")),
        _ => false,
    }
}

/// Whether a Bash result of Claude's `Exit code N` form (the only form read) is an answer, not a failure (ppm/196).
/// The status is that of the command's LAST pipeline's last program (bash gives a pipeline its last member's status
/// without `pipefail`), and of an earlier link of a `&&` chain when that one failed and stopped the chain, so every
/// link before must be harmless or an answer itself. `pipefail` and `set -e` anywhere: never. 124 and up (a timeout,
/// a program that would not run, a signal) is never an answer.
pub(crate) fn exit_is_no_error(command: &str, output: &str) -> bool {
    let Some(rest) = output.strip_prefix("Exit code ") else { return false };
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let Ok(code) = digits.parse::<u32>() else { return false };
    if code == 0 || code >= 124 || command.contains("pipefail") {
        return false;
    }
    let Some(commands) = split_commands(command) else { return false };
    // Pipelines: the words of the last member of each, and the separator after the pipeline.
    let mut pipelines: Vec<(Vec<String>, Sep)> = Vec::new();
    for (cmd, sep) in &commands {
        let words = shell_words(cmd);
        if words.first().is_some_and(|w| w == "set") && words.iter().skip(1).any(|a| (a.starts_with('-') && !a.starts_with("--") && a.contains('e')) || a == "errexit") {
            return false;
        }
        if matches!(pipelines.last(), Some((_, Sep::Pipe))) {
            pipelines.pop();
        }
        pipelines.push((words, *sep));
    }
    let Some((last, _)) = pipelines.last() else { return false };
    if !is_answer(last, code) {
        return false;
    }
    let mut i = pipelines.len() - 1;
    while i > 0 && pipelines[i - 1].1 == Sep::And {
        let before = &pipelines[i - 1].0;
        if !(is_harmless(before) || is_answer(before, code)) {
            return false;
        }
        i -= 1;
    }
    true
}

/// Openings that, at the start of a person's message, mean "that was not right". Bare "sai" is not one: "sai đệ làm"
/// is an order ("have the junior do it").
const STARTS: &[&str] = &[
    "sai rồi", "sai hết", "sai,", "sai.", "không phải", "ko phải", "k phải", "không đúng", "ko đúng", "chưa đúng", "làm lại",
    "nhầm", "đã bảo", "đã nói", "đừng", "sao lại", "sao em", "ủa sao", "ủa em", "ủa,", "đâu phải", "ý anh là", "mà cái đó",
    "tại sao bị", "không, ", "no,", "no.", "no ", "wrong", "that's not", "that is not", "thats not", "not what", "i said",
    "i told you", "undo", "revert", "stop",
];
/// Phrases that mean it anywhere in the message.
const ANYWHERE: &[&str] = &[
    "sai rồi", "sai hết", "hiểu sai", "hiểu nhầm", "không đúng ý", "ko đúng ý", "không phải thế", "không phải vậy",
    "ko phải thế", "ko phải vậy", "đã bảo", "anh đã nói", "nói nhầm", "nói rồi mà", "làm sai", "làm lại", "ko đúng",
    "không đúng", "chưa đúng", "overthinking", "đâu phải", "ai yêu cầu", "ai bảo em", "sao em cứ", "sao lại",
    "ko cần sao", "không cần sao", "đừng có", "mà cha", "cứ đòi", "bực", "that's wrong", "that is wrong",
    "not what i asked", "i told you", "you broke", "you misunderstood",
];
/// Openings that look like a correction and are not one.
const NOT: &[&str] = &[
    "không phải lo", "không sao", "ko sao", "no problem", "no worries", "no need", "nope, all good", "stop the server",
    "sai số", "đừng lo", "đừng quên", "đừng ngại",
];
/// A message longer than this is judged by its first line only, and only a short one.
const MAX_WHOLE_MESSAGE_CHARS: usize = 400;
const MAX_FIRST_LINE_CHARS: usize = 80;

/// The part of a message a correction is looked for in (ppm/196): the person's own words. Nothing for automated text
/// (`[Tự động …`, a continue nudge), a pasted link, a TL;DR or a Markdown document (`# `…`###### ` heading, not a
/// `#204` ticket). A message over [`MAX_WHOLE_MESSAGE_CHARS`] is a short line in front of something pasted or a paste:
/// only its first line counts, and only when that is short. A correction written after a long paste is missed on
/// purpose.
fn words_to_judge(text: &str) -> Option<String> {
    let text = text.split("<ppm-reply-v1>").next().unwrap_or("");
    let kept: Vec<&str> = text.lines().filter(|l| !l.trim_start().starts_with("[Attached ")).collect();
    let t = kept.join("\n");
    let t = t.trim();
    let lower = t.to_lowercase();
    let hashes = lower.chars().take_while(|c| *c == '#').count();
    if lower.is_empty()
        || ["[tự động", "continue from where", "tl;dr", "http"].iter().any(|p| lower.starts_with(p))
        || ((1..=6).contains(&hashes) && lower[hashes..].starts_with(' '))
    {
        return None;
    }
    if lower.chars().count() <= MAX_WHOLE_MESSAGE_CHARS {
        return Some(lower.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    let first = lower.lines().next().unwrap_or("").trim();
    (first.chars().count() <= MAX_FIRST_LINE_CHARS).then(|| first.to_owned())
}

/// Whether a person's message reads as a correction of the answer before it. Word lists only, no model.
pub(crate) fn is_correction(text: &str) -> bool {
    let Some(t) = words_to_judge(text) else { return false };
    if NOT.iter().any(|p| t.starts_with(p)) {
        return false;
    }
    let head: String = t.chars().take(60).collect();
    STARTS.iter().any(|p| head.starts_with(p) && word_ends(&head, p.len())) || ANYWHERE.iter().any(|p| mentions(&t, p))
}

/// `pattern` occurs in `text` and ends at a word boundary ("mà cha" is not in "mà chat kia xong chưa").
fn mentions(text: &str, pattern: &str) -> bool {
    text.match_indices(pattern).any(|(at, _)| word_ends(text, at + pattern.len()))
}

/// The pattern ends at a word boundary ("no " but not "notes", "sai rồi" but not "sai rồix"); a pattern that ends in
/// punctuation or a space already did.
fn word_ends(text: &str, at: usize) -> bool {
    text[..at].chars().next_back().is_some_and(|c| !c.is_alphanumeric()) || text[at..].chars().next().is_none_or(|c| !c.is_alphanumeric())
}

/// The last spec gate each task ran in this process, keyed by (project, slug, task id): `"<kind>:<outcome>"`.
static SPEC_VERDICTS: LazyLock<Mutex<HashMap<(String, String, String), String>>> = LazyLock::new(Mutex::default);

/// `specs/testing.rs` after a red or green check ran.
pub(crate) fn note_spec_verdict(project: &str, slug: &str, task: &str, kind: &str, outcome: &str) {
    let mut map = SPEC_VERDICTS.lock().unwrap();
    if map.len() > 512 {
        map.clear();
    }
    map.insert((project.to_owned(), slug.to_owned(), task.to_owned()), format!("{kind}:{outcome}"));
}

/// The spec task this chat works on, with the verdict its last gate gave (taken: a verdict counts for one turn).
fn take_spec(db: &Connection, session: &str) -> rusqlite::Result<Option<(String, String, Option<String>)>> {
    let bound: Option<(String, String, Option<String>)> = db
        .query_row("SELECT project,slug,task_id FROM spec_session_bindings WHERE session_id=?", [session], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    let Some((project, slug, Some(task))) = bound else { return Ok(None) };
    let verdict = SPEC_VERDICTS.lock().unwrap().remove(&(project, slug.clone(), task.clone()));
    Ok(Some((slug, task, verdict)))
}

/// The scorecard switch (`learn.scorecard`, on unless set off).
pub(crate) fn enabled(db: &Connection) -> bool {
    super::settings::read(db).scorecard
}

/// Stores one finished turn and answers the row as the browser gets it.
pub(crate) fn insert(db: &Connection, session: &str, project: &str, provider: &str, o: &Outcome) -> rusqlite::Result<Value> {
    let spec = take_spec(db, session)?;
    let verdict = spec.as_ref().and_then(|s| s.2.clone());
    let grade = grade(o, o.tally.corrected, verdict.as_deref());
    let t = &o.tally;
    let in_force = super::effects::in_force_json(db, session, project, &t.memory_refs, &t.skill_refs)?;
    // Claude reports the chat's running cost (`total_cost_usd`, kept across a restart), not the turn's own: the row keeps
    // the turn's part and the total it was taken from. The tokens on `done.usage` are already the turn's own part
    // (`turn_usage::record` reads them against the turns before it), so they are kept as they are, with no total.
    // provider-lint: allow(only Claude reports running totals; every other provider reports the turn's own)
    let (cost, tokens_in, tokens_out, totals) = if provider == "claude" {
        let (c, _, _) = claude_part(db, session, t.started_at, o.ended_at, (t.cost_usd, None, None))?;
        (c, t.tokens_in, t.tokens_out, (t.cost_usd, None::<i64>, None::<i64>))
    } else {
        (t.cost_usd, t.tokens_in, t.tokens_out, (None, None, None))
    };
    db.execute(
        "INSERT INTO run_outcomes(session_id,project,provider_id,turn_id,origin,started_at,ended_at,grade,end_kind,subtype,
           tool_errors,errors,approvals_denied,hard_limits,corrected,cost_usd,tokens_in,tokens_out,spec_slug,spec_task,spec_verdict,in_force_json,
           cost_total_usd,tokens_in_total,tokens_out_total)
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        params![
            session, project, provider, o.turn_id, o.origin, t.started_at, o.ended_at, grade, o.end_kind, t.subtype,
            t.tool_errors, t.errors, t.approvals_denied, t.hard_limits, t.corrected, cost, tokens_in, tokens_out,
            spec.as_ref().map(|s| &s.0), spec.as_ref().map(|s| &s.1), verdict, in_force, totals.0, totals.1, totals.2
        ],
    )?;
    let id = db.last_insert_rowid();
    maybe_prune(db, o.ended_at);
    row_by_id(db, id).map(|r| r.unwrap_or(Value::Null))
}

/// A Claude turn's own cost and tokens from the running totals it reported (each when known), against the totals
/// `turn_usage` holds from the turns before it (`basic::turn_usage::turn_part`).
fn claude_part(
    db: &Connection,
    session: &str,
    started_at: i64,
    ended_at: i64,
    (cost, tin, tout): (Option<f64>, Option<i64>, Option<i64>),
) -> rusqlite::Result<(Option<f64>, Option<i64>, Option<i64>)> {
    use crate::basic::turn_usage::{totals_before, turn_part, Totals};
    let (tin, tout) = (tin.map(|n| n as f64), tout.map(|n| n as f64));
    let earlier = totals_before(db, session, started_at, ended_at, (cost, tin))?;
    let part = turn_part(&earlier, Totals { cost: cost.unwrap_or(0.0), input: tin.unwrap_or(0.0), output: tout.unwrap_or(0.0), ..Totals::default() });
    Ok((cost.map(|_| part.cost), tin.map(|_| part.input.round() as i64), tout.map(|_| part.output.round() as i64)))
}

/// Rows stored before the totals had columns hold Claude's running totals as their cost and tokens: keep those as the
/// totals and put each row's own part in their place, read against the `turn_usage` rows recorded before it.
pub(crate) fn backfill_turn_parts(db: &Connection) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE run_outcomes SET cost_total_usd=cost_usd, tokens_in_total=tokens_in, tokens_out_total=tokens_out
         WHERE provider_id='claude' AND cost_total_usd IS NULL AND tokens_in_total IS NULL AND tokens_out_total IS NULL",
        [],
    )?;
    let rows: Vec<(i64, String, i64, i64, Option<f64>, Option<i64>, Option<i64>)> = db
        .prepare(
            "SELECT id, session_id, started_at, ended_at, cost_total_usd, tokens_in_total, tokens_out_total
             FROM run_outcomes WHERE provider_id='claude'",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, session, started, ended, cost, tin, tout) in rows {
        let (c, i, o) = claude_part(db, &session, started, ended, (cost, tin, tout))?;
        db.execute("UPDATE run_outcomes SET cost_usd=?2, tokens_in=?3, tokens_out=?4 WHERE id=?1", params![id, c, i, o])?;
    }
    Ok(())
}

/// The turn `turn_id` of `session` was corrected; a clean turn becomes rough. Answers the row when there was one.
pub(crate) fn mark_corrected(db: &Connection, session: &str, turn_id: &str) -> rusqlite::Result<Option<Value>> {
    let id: Option<i64> = db
        .query_row(
            "SELECT id FROM run_outcomes WHERE session_id=? AND turn_id=? ORDER BY id DESC LIMIT 1",
            params![session, turn_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(id) = id else { return Ok(None) };
    db.execute(
        "UPDATE run_outcomes SET corrected=1, grade=CASE WHEN grade='clean' THEN 'rough' ELSE grade END WHERE id=?",
        [id],
    )?;
    row_by_id(db, id)
}

const COLUMNS: &str = "id,session_id,project,provider_id,turn_id,origin,started_at,ended_at,grade,end_kind,subtype,
  tool_errors,errors,approvals_denied,hard_limits,corrected,cost_usd,tokens_in,tokens_out,spec_slug,spec_task,spec_verdict";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let mut v = json!({
        "id": r.get::<_, i64>(0)?, "sessionId": r.get::<_, String>(1)?, "project": r.get::<_, String>(2)?,
        "providerId": r.get::<_, String>(3)?, "turnId": r.get::<_, Option<String>>(4)?, "origin": r.get::<_, String>(5)?,
        "startedAt": r.get::<_, i64>(6)?, "endedAt": r.get::<_, i64>(7)?, "grade": r.get::<_, String>(8)?,
        "endKind": r.get::<_, String>(9)?, "subtype": r.get::<_, Option<String>>(10)?,
        "toolErrors": r.get::<_, i64>(11)?, "errors": r.get::<_, i64>(12)?, "approvalsDenied": r.get::<_, i64>(13)?,
        "hardLimits": r.get::<_, i64>(14)?, "corrected": r.get::<_, bool>(15)?, "costUsd": r.get::<_, Option<f64>>(16)?,
        "tokensIn": r.get::<_, Option<i64>>(17)?, "tokensOut": r.get::<_, Option<i64>>(18)?,
    });
    if let Some(slug) = r.get::<_, Option<String>>(19)? {
        v["spec"] = json!({"slug": slug, "task": r.get::<_, Option<String>>(20)?, "verdict": r.get::<_, Option<String>>(21)?});
    }
    Ok(v)
}

fn row_by_id(db: &Connection, id: i64) -> rusqlite::Result<Option<Value>> {
    db.query_row(&format!("SELECT {COLUMNS} FROM run_outcomes WHERE id=?"), [id], row).optional()
}

/// The newest row of a chat, for the line under its last turn after a reload.
pub(crate) fn latest_for_session(db: &Connection, sessions: &[&str]) -> rusqlite::Result<Option<Value>> {
    let mut best: Option<Value> = None;
    for s in sessions {
        let found = db
            .query_row(&format!("SELECT {COLUMNS} FROM run_outcomes WHERE session_id=? ORDER BY id DESC LIMIT 1"), [s], row)
            .optional()?;
        if let Some(v) = found {
            if best.as_ref().is_none_or(|b| v["id"].as_i64() > b["id"].as_i64()) {
                best = Some(v);
            }
        }
    }
    Ok(best)
}

/// A chat's rows, newest first.
pub(crate) fn for_session(db: &Connection, session: &str, limit: i64) -> rusqlite::Result<Vec<Value>> {
    let mut st = db.prepare(&format!("SELECT {COLUMNS} FROM run_outcomes WHERE session_id=? ORDER BY id DESC LIMIT ?"))?;
    let rows = st.query_map(params![session, limit], row)?.collect();
    rows
}

/// One project's (or every project's) scorecard since `since`: counts, rates, cost per closed task, and the rough and
/// failed runs with their chat titles, newest first.
pub(crate) fn summary(db: &Connection, project: Option<&str>, since: i64, limit: i64) -> rusqlite::Result<Value> {
    let (filter, p): (&str, Vec<&dyn rusqlite::ToSql>) = match &project {
        Some(name) => ("ended_at>=? AND project=?", vec![&since, name]),
        None => ("ended_at>=?", vec![&since]),
    };
    let counts = db.query_row(
        &format!(
            "SELECT count(*), sum(grade='clean'), sum(grade='rough'), sum(grade='failed'), sum(grade='cancelled'),
               sum(corrected), sum(approvals_denied), sum(tool_errors), sum(coalesce(cost_usd,0))
             FROM run_outcomes WHERE {filter}"
        ),
        p.as_slice(),
        |r| {
            Ok(json!({
                "runs": r.get::<_, i64>(0)?, "clean": r.get::<_, Option<i64>>(1)?.unwrap_or(0),
                "rough": r.get::<_, Option<i64>>(2)?.unwrap_or(0), "failed": r.get::<_, Option<i64>>(3)?.unwrap_or(0),
                "cancelled": r.get::<_, Option<i64>>(4)?.unwrap_or(0), "corrections": r.get::<_, Option<i64>>(5)?.unwrap_or(0),
                "approvalsDenied": r.get::<_, Option<i64>>(6)?.unwrap_or(0), "toolErrors": r.get::<_, Option<i64>>(7)?.unwrap_or(0),
                "costUsd": r.get::<_, Option<f64>>(8)?.unwrap_or(0.0),
            }))
        },
    )?;
    // Cost per closed task: tasks closed in the window, each costing the runs of its linked chats made while it was
    // open. A run of a chat several open tasks link (a manager, a reviewer) is shared out between them, not charged
    // to each in full.
    let per_task: Option<f64> = db
        .query_row(
            &format!(
                "WITH share AS (
                   SELECT DISTINCT t.id task, r.id run, coalesce(r.cost_usd,0) cost FROM tasks t
                     JOIN task_links l ON l.task_id=t.id AND l.kind='session'
                     JOIN run_outcomes r ON r.session_id=l.ref AND r.ended_at>=t.created_at AND (t.closed_at IS NULL OR r.ended_at<=t.closed_at)
                   WHERE t.deleted_at IS NULL),
                 ways AS (SELECT run, count(*) n FROM share GROUP BY run)
                 SELECT avg(c) FROM (SELECT s.task, sum(s.cost / w.n) c FROM share s JOIN ways w ON w.run=s.run
                   JOIN tasks t ON t.id=s.task JOIN run_outcomes r ON r.id=s.run
                 WHERE t.closed_at>=? AND {} GROUP BY s.task)",
                if project.is_some() { "r.project=?" } else { "1" }
            ),
            p.as_slice(),
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let mut st = db.prepare(&format!(
        "SELECT {}, (SELECT title FROM chat_sessions c WHERE c.id=o.session_id) FROM run_outcomes o
         WHERE {} AND grade IN ('rough','failed') ORDER BY ended_at DESC LIMIT {}",
        COLUMNS.split(',').map(|c| format!("o.{}", c.trim())).collect::<Vec<_>>().join(","),
        filter.replace("ended_at", "o.ended_at").replace("project=", "o.project="),
        limit.clamp(1, 500)
    ))?;
    let runs = st
        .query_map(p.as_slice(), |r| {
            let mut v = row(r)?;
            v["title"] = json!(r.get::<_, Option<String>>(22)?);
            Ok(v)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut projects = db.prepare("SELECT DISTINCT project FROM run_outcomes WHERE ended_at>=? ORDER BY project")?;
    let projects = projects.query_map([since], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"since": since, "totals": counts, "costPerClosedTask": per_task, "runs": runs, "projects": projects}))
}

/// Drops rows past [`RETENTION_MS`], at most once a day per process.
fn maybe_prune(db: &Connection, now: i64) {
    static LAST: Mutex<i64> = Mutex::new(0);
    let mut last = LAST.lock().unwrap();
    if now - *last < 24 * 60 * 60 * 1000 {
        return;
    }
    *last = now;
    if let Err(e) = prune(db, now) {
        log_warn!("learn", "pruning run_outcomes failed: {e}");
    }
}

pub(crate) fn prune(db: &Connection, now: i64) -> rusqlite::Result<usize> {
    db.execute("DELETE FROM run_outcomes WHERE ended_at<?", [now - RETENTION_MS])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(end_kind: &'static str, f: impl FnOnce(&mut Tally)) -> Outcome {
        let mut t = Tally::new(1, "ws");
        f(&mut t);
        t.finish(Some("t1".into()), end_kind, 2)
    }

    #[test]
    fn grades_follow_the_table() {
        let done = |sub: &str| {
            let sub = sub.to_owned();
            outcome("done", move |t| t.see(&json!({"type": "done", "resultSubtype": sub})))
        };
        assert_eq!(grade(&done("success"), false, None), "clean");
        assert_eq!(grade(&done("error_max_turns"), false, None), "failed");
        assert_eq!(grade(&done("error_during_execution"), false, None), "failed");
        assert_eq!(grade(&done("interrupted"), false, None), "cancelled");
        assert_eq!(grade(&outcome("run_failed", |_| {}), false, None), "failed");
        assert_eq!(grade(&outcome("no_done", |_| {}), false, None), "failed");
        assert_eq!(grade(&outcome("consumer_closed", |_| {}), false, None), "cancelled");
        assert_eq!(grade(&done("success"), true, None), "rough", "a correction makes a clean turn rough");
        assert_eq!(grade(&done("success"), false, Some("red:broken")), "rough");
        assert_eq!(grade(&done("success"), false, Some("green:fail")), "clean", "a red test mid-task is work, not a problem");
        let denied = outcome("done", |t| t.approvals_denied = 1);
        assert_eq!(grade(&denied, false, None), "rough");
        let two = outcome("done", |t| t.tool_errors = 2);
        assert_eq!(grade(&two, false, None), "clean");
        let three = outcome("done", |t| t.tool_errors = 3);
        assert_eq!(grade(&three, false, None), "rough");
        let stopped = outcome("done", |t| t.see(&json!({"type": "done", "resultSubtype": "success", "cancelledBy": "user"})));
        assert_eq!(grade(&stopped, false, None), "cancelled");
    }

    #[test]
    fn a_tally_counts_errors_cost_and_tokens() {
        let mut t = Tally::new(5, "ws");
        t.see(&json!({"type": "tool_result", "isError": true}));
        t.see(&json!({"type": "tool_result", "isError": false}));
        t.see(&json!({"type": "error", "message": "x"}));
        t.see(&json!({"type": "done", "resultSubtype": "success", "costUsd": 0.12, "usage": {"input_tokens": 10, "output_tokens": 3}}));
        assert_eq!((t.tool_errors, t.errors, t.cost_usd, t.tokens_in, t.tokens_out), (1, 1, Some(0.12), Some(10), Some(3)));
        let mut codex = Tally::new(5, "ws");
        codex.see(&json!({"type": "done", "costUsd": 0}));
        assert_eq!(codex.cost_usd, None, "a provider that reports no cost stores none, not zero");
    }

    #[test]
    fn a_tally_notes_the_memories_a_turn_read() {
        let mut t = Tally::new(5, "ws");
        t.see(&json!({"type": "tool_use", "tool": "mcp__ppm-tabs__memory_read", "toolUseId": "u1", "input": {"id": "m-0a3d3309"}}));
        t.see(&json!({"type": "tool_use", "tool": "ppm_tabs:memory_search", "toolUseId": "u2", "input": {"query": "deploy"}}));
        t.see(&json!({"type": "tool_result", "toolUseId": "u2", "output": "m-d4cd7ddf  scroll jumps\nm-0a3d3309 again; xm-11111111 m-2222222 m-ABCDEF12"}));
        t.see(&json!({"type": "tool_use", "tool": "Bash", "toolUseId": "u3", "input": {"command": "echo m-99999999"}}));
        t.see(&json!({"type": "tool_result", "toolUseId": "u3", "output": "m-99999999"}));
        assert_eq!(t.memory_refs, vec!["m-0a3d3309".to_owned(), "m-d4cd7ddf".to_owned()], "only memory calls, only whole ids");
        assert_eq!(memory_ids("(m-0123abcd)"), vec!["m-0123abcd".to_owned()]);
    }

    #[test]
    fn corrections_are_read_from_words() {
        for yes in [
            "Sai rồi, file kia cơ", "không phải, ý anh là cái khác", "Làm lại đi", "nhầm rồi em", "No, I meant the other one",
            "That's not what I asked", "I said the left panel", "undo that", "em hiểu sai rồi", "đừng sửa file đó",
        ] {
            assert!(is_correction(yes), "{yes}");
        }
        for no in [
            "", "ok tốt", "không phải lo, cứ làm", "no problem, go on", "notes look good", "saigon office", "sai số 2% là được",
            "Stop the server first then deploy", "không sao", "Now add tests",
        ] {
            assert!(!is_correction(no), "{no}");
        }
    }

    /// ppm/196 (a): the wording people really use (invented lines in the same style, not copied messages).
    #[test]
    fn corrections_follow_the_vietnamese_people_really_write() {
        for yes in [
            "ko đúng rồi em", "này đâu phải cái anh nhờ", "ủa sao em lại sửa file đó", "Này overthinking quá em",
            "mà cái đó ai yêu cầu vậy em", "có logs mà cha", "đã bảo ko cần rồi sao em cứ làm", "anh đã bảo để sau",
            "chưa đúng format em sửa lại đi", "sao em ko dùng cách kia", "ý anh là làm cái khác", "thông số này ko đúng",
            "nảy nói nhầm nha em, làm theo bản mới",
        ] {
            assert!(is_correction(yes), "{yes}");
        }
        for no in [
            "sai đệ antigravity làm", "em sai session khác làm", "em cứ làm đi em", "ok em cứ làm tiếp đi", "ko cần xoá",
            "anh bị nhầm, làm giống cũ đi", "Continue from where you left off.", "[Tự động — script deploy] sai rồi",
            "TL;DR: lỗi round đã sửa, sai rồi thì báo", "# Runner brief\nlàm sai thì làm lại",
            "https://example.slack.com/archives/C1/p1 sai rồi", "mà chat kia xong chưa",
        ] {
            assert!(!is_correction(no), "{no}");
        }
    }

    /// ppm/196 (a): a pasted article or brief is no correction, but a short correction in front of a pasted log is.
    #[test]
    fn a_pasted_text_is_skipped_and_a_short_correction_before_a_log_is_not() {
        let log = "error[E0432]: unresolved import `x`\n  --> src/lib.rs:3:5\n".repeat(60);
        assert!(log.len() > 2000);
        assert!(is_correction(&format!("sai rồi\n{log}")), "the first line says it");
        assert!(is_correction(&format!("không đúng, lỗi này nè\n{log}")));
        let article = "Đừng vội bán ve chai điện thoại cũ, một lập trình viên vừa biến nó thành món đồ chơi công nghệ. ".repeat(8);
        assert!(article.len() > 400);
        assert!(!is_correction(&article), "a long first line is a paste");
        assert!(!is_correction(&format!("# Brief\n{log}sai rồi")), "words buried in a paste do not count");
        assert!(!is_correction("## Brief\nlàm sai thì làm lại"), "a Markdown heading opens a document");
        assert!(is_correction("#204 ko đúng rồi"), "a ticket number is not a heading");
        assert!(is_correction("#204 sai rồi em"));
        assert!(!is_correction(&format!("Chạy lại giúp anh\n{log}\nsai rồi")), "nor a later line of a long message");
    }

    /// ppm/196 (c): `Exit code N` from Claude's Bash tool (the only form read) is an answer for programs that use the
    /// status to say "no" and for test runners; the program is the LAST segment's, as bash gives it without pipefail.
    #[test]
    fn an_exit_status_that_is_an_answer_is_no_tool_error() {
        let ex = |cmd: &str, code: i32| exit_is_no_error(cmd, &format!("Exit code {code}\nsome output"));
        // Exit 1 only, for grep and the other "no match / differs / false" programs.
        for (cmd, code) in [
            ("cat missing | grep x", 1), ("grep -rn foo src", 1), ("/usr/bin/grep x f", 1), ("rg foo src", 1), ("diff a b", 1),
            ("cmp a b", 1), ("test -f x", 1), ("[ -f x ]", 1), ("[[ -f x ]]", 1), ("cd /tmp && env FOO=1 timeout 60 grep -q x f", 1),
            ("FOO=1 grep x f", 1), ("cat a\ngrep y z", 1), ("[ -n \"$f\" ] && grep -iE \"a|b\" log", 1),
            // A chain of `&&`: every link before must be harmless or an answer itself.
            ("cd X && cargo test", 101), ("echo hi && sleep 1 && grep x f", 1), ("export A=1 && grep x f", 1), ("A=1 && grep x f", 1),
            ("grep a f && grep b f", 1), ("cd d && env -u FOO -i grep x f", 1), ("env -u NAME timeout -k 5 60 grep x f", 1),
            ("a=1; set -x; grep x f", 1),
        ] {
            assert!(ex(cmd, code), "{cmd} exit {code}");
        }
        for (cmd, code) in [
            ("grep -P '(' f", 2), ("grep x f", 127), ("grep x f", 143), ("diff a b", 2), ("test -f x", 2), ("rg x", 2),
            // 124 and up are never an answer: a timeout, a program that would not run, a signal.
            ("pytest", 127), ("pytest", 126), ("timeout 60 bun test", 124), ("cargo test", 137), ("cargo test", 143),
            ("systemctl --user is-active x.service", 127), ("go test ./...", 124),
        ] {
            assert!(!ex(cmd, code), "{cmd} exit {code} is a real error");
        }
        // Test runners: any failure status is the tests' answer.
        for (cmd, code) in [
            ("pytest", 1), ("pytest -x tests/", 5), ("cargo test -p ppm-server", 101), ("cargo nextest run", 100), ("bun test tests/web", 1),
            ("go test ./...", 1), ("npm test", 1), ("npm run test", 1), ("yarn test", 1), ("FOO=1 pytest", 1), ("jest", 1),
            ("vitest run", 1), ("systemctl --user is-active foo.service", 3), ("systemctl --user is-active foo.service", 4),
        ] {
            assert!(ex(cmd, code), "{cmd} exit {code}");
        }
        // Not a match: substrings of other words, other programs, the wrong segment.
        for (cmd, code) in [
            ("./latest.sh", 1), ("latest", 1), ("ls [abc]", 2), ("ls [abc]", 1), ("cargo build --tests", 101), ("npm run build", 1),
            ("systemctl --user restart foo", 1), ("grep x f; rm nothing", 1), ("echo 'a | grep'", 1), ("grep foo f | wc -l", 1),
            ("false", 1), ("exit 1", 1), ("(grep x f)", 1), ("pytest_helper.sh", 1), ("make test-all", 2),
            // A failed link in a `&&` chain stops it: the status is that link's, not the last program's.
            ("cargo build && cargo test", 101), ("cargo build && cargo test", 1), ("rm x && grep y f", 1), ("mkdir d && pytest", 1),
            ("grep a f && rm x", 1),
            // `pipefail` and `set -e` change whose status it is.
            ("set -o pipefail; cat a | grep x", 1), ("set -eo pipefail\ngrep x f", 1), ("set -e; grep x f", 1),
            ("set -euo pipefail && pytest", 1),
        ] {
            assert!(!ex(cmd, code), "{cmd} exit {code} stays an error");
        }
        // Only the `Exit code N` form: a signal, a held command, a tool error or plain text is not read.
        assert!(!exit_is_no_error("grep x f", "Command was terminated by signal or canceled."));
        assert!(!exit_is_no_error("grep x f", "<tool_use_error>Blocked: sleep 60</tool_use_error>"));
        assert!(!exit_is_no_error("grep x f", "PreToolUse:Bash hook error: PPM held this command"));
        assert!(!exit_is_no_error("grep x f", "no matches"));
    }

    #[test]
    fn a_tally_counts_only_real_tool_errors() {
        let mut t = Tally::new(5, "ws");
        let mut call = |id: &str, cmd: &str, out: &str| {
            t.see(&json!({"type": "tool_use", "tool": "Bash", "toolUseId": id, "input": {"command": cmd}}));
            t.see(&json!({"type": "tool_result", "toolUseId": id, "isError": true, "output": out}));
        };
        call("u1", "grep -rn nothing src", "Exit code 1\n");
        call("u2", "pytest", "Exit code 1\nFAILED tests/a.py");
        call("u3", "cargo test | grep -c ok; systemctl --user is-active x.service", "Exit code 3\ninactive");
        assert_eq!(t.tool_errors, 0, "answers, not failures");
        assert!(t.tool_commands.is_empty(), "a command is forgotten when its result arrives");
        let mut t2 = Tally::new(5, "ws");
        let mut call2 = |id: &str, cmd: &str, out: &str| {
            t2.see(&json!({"type": "tool_use", "tool": "Bash", "toolUseId": id, "input": {"command": cmd}}));
            t2.see(&json!({"type": "tool_result", "toolUseId": id, "isError": true, "output": out}));
        };
        call2("a", "./latest.sh", "Exit code 1\n");
        call2("b", "grep -P '(' f", "Exit code 2\ngrep: unmatched");
        call2("c", "sleep 600", "Command was terminated by signal or canceled.");
        t2.see(&json!({"type": "tool_result", "toolUseId": "unknown", "isError": true, "output": "Exit code 1\n"}));
        assert_eq!(t2.tool_errors, 4, "a real failure, a bad pattern, a kill, and a result whose call was never seen");
    }

    /// ppm/196 (a): the row carries the correction made while the turn ran.
    #[test]
    fn a_turn_corrected_while_it_ran_is_stored_corrected_and_rough() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        let mut t = Tally::new(1, "ws");
        t.see(&json!({"type": "done", "resultSubtype": "success"}));
        t.corrected = true;
        let o = t.finish(Some("t1".into()), "done", 2);
        assert_eq!(grade(&o, o.tally.corrected, None), "rough");
        let row = insert(&db, "s1", "alpha", "claude", &o).unwrap();
        assert_eq!((row["grade"].as_str(), row["corrected"].as_bool()), (Some("rough"), Some(true)));
    }

    #[test]
    fn rows_are_stored_corrected_summed_and_pruned() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        assert!(enabled(&db), "on unless set off");
        let clean = outcome("done", |t| t.see(&json!({"type": "done", "resultSubtype": "success", "costUsd": 0.5})));
        let row = insert(&db, "s1", "alpha", "claude", &clean).unwrap();
        assert_eq!(row["grade"], "clean");
        let fixed = mark_corrected(&db, "s1", "t1").unwrap().unwrap();
        assert_eq!((fixed["grade"].as_str(), fixed["corrected"].as_bool()), (Some("rough"), Some(true)));
        assert!(mark_corrected(&db, "s1", "nope").unwrap().is_none());
        let failed = outcome("run_failed", |_| {});
        insert(&db, "s2", "beta", "codex", &failed).unwrap();
        let all = summary(&db, None, 0, 50).unwrap();
        assert_eq!(all["totals"]["runs"], 2);
        assert_eq!(all["totals"]["rough"], 1);
        assert_eq!(all["totals"]["failed"], 1);
        assert_eq!(all["projects"], json!(["alpha", "beta"]));
        let alpha = summary(&db, Some("alpha"), 0, 50).unwrap();
        assert_eq!(alpha["totals"]["runs"], 1);
        assert_eq!(alpha["runs"][0]["sessionId"], "s1");
        assert_eq!(latest_for_session(&db, &["s0", "s1"]).unwrap().unwrap()["sessionId"], "s1");
        assert_eq!(prune(&db, 2 + RETENTION_MS + 1).unwrap(), 2);
    }

    /// One Claude turn as the chat handler stores it: its `turn_usage` row (summed over `models`, written before `done`,
    /// stamped one second after the turn started), then the scorecard row from `done`'s running totals.
    fn claude_turn(db: &Connection, session: &str, at_s: i64, total: f64, models: &[(&str, f64, i64)], cold: Option<&str>) -> Value {
        let usage: serde_json::Map<String, Value> =
            models.iter().map(|(m, c, i)| (format!("claude-{m}"), json!({"costUSD": c, "inputTokens": i, "outputTokens": 1}))).collect();
        let row = crate::basic::turn_usage::record(db, session, &json!({ "modelUsage": usage }), &crate::basic::turn_usage::TurnFacts { cold_reason: cold.map(str::to_owned), ..Default::default() }).unwrap().unwrap();
        db.execute("UPDATE turn_usage SET recorded_at=datetime(?1,'unixepoch') WHERE id=last_insert_rowid()", [at_s + 1]).unwrap();
        let mut t = Tally::new(at_s * 1000, "ws");
        t.see(&json!({"type": "done", "resultSubtype": "success", "costUsd": total, "usage": row}));
        insert(db, session, "alpha", "claude", &t.finish(Some(format!("t{at_s}")), "done", at_s * 1000 + 1500)).unwrap()
    }

    /// A Claude turn reports the chat's running totals; a row keeps the turn's own part, never its own row's reading of
    /// the same total, and never a mix of two CLIs' totals.
    #[test]
    fn a_claude_row_keeps_its_own_turns_cost_not_the_chats_running_total() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        let tiny = 1e-14;
        let mut got = Vec::new();
        let mut turn = |at: i64, total: f64, models: &[(&str, f64, i64)], cold: Option<&str>| {
            let r = claude_turn(&db, "s1", at, total, models, cold);
            got.push((r["costUsd"].as_f64().unwrap(), r["tokensIn"].as_i64().unwrap()));
        };
        // Two models summed land 1e-14 under `total_cost_usd`: the turn's own row is not "the total before it".
        turn(1000, 1.0, &[("opus", 0.6, 70), ("haiku", 0.4 - tiny, 30)], None);
        turn(1100, 1.5, &[("opus", 0.9, 110), ("haiku", 0.6 - tiny, 50)], None);
        turn(1200, 3.0, &[("opus", 2.0, 300), ("haiku", 1.0 - tiny, 60)], None);
        // A turn stopped before it spent anything reports the same totals: nothing more, and the next is charged once.
        turn(1300, 3.0, &[("opus", 2.0, 300), ("haiku", 1.0 - tiny, 60)], None);
        // An account switch: a new CLI counting from 0, then climbing through the old CLI's 1.5.
        turn(1400, 0.8, &[("opus", 0.8, 40)], Some("account_switch"));
        turn(1500, 1.2, &[("opus", 1.2, 60)], None);
        turn(1600, 1.9, &[("opus", 1.9, 95)], None);
        // A drop with no cold mark (a first turn after a server start): a new CLI all the same, read from the newest
        // earlier total not above it.
        turn(1700, 1.85, &[("opus", 1.85, 92)], None);
        let want = [(1.0, 100), (0.5, 60), (1.5, 200), (0.0, 0), (0.8, 40), (0.4, 20), (0.7, 35), (0.65, 32)];
        assert_eq!(got.len(), want.len());
        for (g, w) in got.iter().zip(want) {
            assert!((g.0 - w.0).abs() < 1e-9 && g.1 == w.1, "{got:?}");
        }
        // A chat older than the scorecard: its first row takes off what `turn_usage` had before this turn.
        for c in [300.0, 300.25] {
            claude_turn(&db, "s2", 500, c, &[("opus", c, 9000)], None);
            db.execute("DELETE FROM run_outcomes WHERE session_id='s2'", []).unwrap();
        }
        let first = claude_turn(&db, "s2", 900, 300.5, &[("opus", 300.5, 9000)], None);
        assert!((first["costUsd"].as_f64().unwrap() - 0.25).abs() < 1e-9, "{first}");
        // Another provider's cost is its turn's already.
        let codex = insert(&db, "s3", "alpha", "codex", &outcome("done", |t| t.see(&json!({"type": "done", "costUsd": 0.25})))).unwrap();
        assert_eq!(codex["costUsd"], 0.25);
        let summed = summary(&db, Some("alpha"), 0, 50).unwrap()["totals"]["costUsd"].as_f64().unwrap();
        assert!((summed - (5.55 + 0.25 + 0.25)).abs() < 1e-9, "{summed}");
    }

    #[test]
    fn rows_stored_with_running_totals_are_put_right_once_against_what_came_before_them() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        let usage = |at_s: i64, cost: f64, tin: i64| {
            db.execute(
                "INSERT INTO turn_usage(session_id, input_tokens, output_tokens, cost_usd, recorded_at) VALUES('s1', ?1, 1, ?2, datetime(?3,'unixepoch'))",
                params![tin, cost, at_s],
            )
            .unwrap();
        };
        let run = |at_s: i64, provider: &str, cost: f64, tin: i64| {
            db.execute(
                "INSERT INTO run_outcomes(session_id,project,provider_id,origin,started_at,ended_at,grade,end_kind,cost_usd,tokens_in,tokens_out)
                 VALUES('s1','alpha',?1,'ws',?2,?3,'clean','done',?4,?5,1)",
                params![provider, at_s * 1000, at_s * 1000 + 1500, cost, tin],
            )
            .unwrap();
        };
        usage(900, 9.5, 950);
        run(1000, "claude", 10.0, 1000);
        usage(1001, 10.0 - 1e-14, 1000);
        run(1100, "claude", 10.25, 1040);
        usage(1101, 10.25, 1040);
        // A later CLI restored 9.75 and went on to 9.9: neither is before the turns above.
        run(1200, "claude", 9.75, 980);
        usage(1201, 9.75, 980);
        usage(1300, 9.9, 990);
        run(1400, "codex", 0.5, 7);
        db.execute("UPDATE run_outcomes SET cost_total_usd=NULL, tokens_in_total=NULL, tokens_out_total=NULL", []).unwrap();
        backfill_turn_parts(&db).unwrap();
        backfill_turn_parts(&db).unwrap();
        let got: Vec<(f64, i64, Option<f64>)> = db
            .prepare("SELECT cost_usd, tokens_in, cost_total_usd FROM run_outcomes ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        // 10.0 after 9.5; 0.25 more; the restore to 9.75 added 0.25 to 9.5; codex untouched.
        let want = [(0.5, 50, Some(10.0)), (0.25, 40, Some(10.25)), (0.25, 30, Some(9.75)), (0.5, 7, None)];
        for (g, w) in got.iter().zip(want) {
            assert!((g.0 - w.0).abs() < 1e-9 && (g.1, g.2) == (w.1, w.2), "{got:?}");
        }
    }

    #[test]
    fn a_chat_linked_to_several_tasks_is_shared_out_and_only_while_each_was_open() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        let task = |id: &str, n: i64, created: i64, closed: Option<i64>| {
            db.execute(
                "INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,created_at,updated_at,closed_at)
                 VALUES(?1,'/alpha',?2,'t','done','week','should',?3,?3,?4)",
                params![id, n, created, closed],
            )
            .unwrap();
            db.execute("INSERT INTO task_links(id,task_id,kind,ref,added_at) VALUES(?1,?2,'session','reviewer',0)", params![format!("l{n}"), id]).unwrap();
        };
        let run = |at: i64, cost: f64| {
            db.execute(
                "INSERT INTO run_outcomes(session_id,project,provider_id,origin,started_at,ended_at,grade,end_kind,cost_usd)
                 VALUES('reviewer','alpha','codex','session',?1,?1,'clean','done',?2)",
                params![at, cost],
            )
            .unwrap();
        };
        // Three tasks open together, closed at 200: the reviewer's 3.0 at 150 is a third each.
        task("a", 1, 100, Some(200));
        task("b", 2, 100, Some(200));
        task("c", 3, 100, Some(200));
        run(150, 3.0);
        // After they closed, the same chat works on: none of it is theirs.
        run(500, 90.0);
        let per = summary(&db, None, 0, 50).unwrap()["costPerClosedTask"].as_f64().unwrap();
        assert!((per - 1.0).abs() < 1e-9, "{per}");
    }

    #[test]
    fn the_scorecard_switch_reads_the_learn_setting() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        crate::basic::settings_store::put(&db, "learn", &json!({"scorecard": false})).unwrap();
        assert!(!enabled(&db));
    }

    #[test]
    fn a_spec_gate_verdict_rides_on_the_next_turn_of_its_chat() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('alpha','/tmp/alpha',0)", []).unwrap();
        db.execute("INSERT INTO spec_session_bindings VALUES('s-spec','alpha','auth','3')", []).unwrap();
        note_spec_verdict("alpha", "auth", "3", "red", "broken");
        let row = insert(&db, "s-spec", "alpha", "claude", &outcome("done", |_| {})).unwrap();
        assert_eq!((row["grade"].as_str(), row["spec"]["verdict"].as_str()), (Some("rough"), Some("red:broken")));
        let next = insert(&db, "s-spec", "alpha", "claude", &outcome("done", |_| {})).unwrap();
        assert_eq!((next["grade"].as_str(), next["spec"]["verdict"].as_str()), (Some("clean"), None), "taken once");
    }
}
