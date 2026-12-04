//! `ppm git` (`b22b8718:src/cli/commands/git-cmd*.ts`): everything Source Control does, through the
//! project's git routes. Every command calls the route Source Control calls — through the running PPM
//! that holds the database, or the same route in this process after the direct-write notice — so the
//! route's checks apply. Errors pass through `hide_remote_urls`: git repeats a remote's URL, token and
//! all, in its own messages.
//!
//! This file holds what every command shares and the three reads (`status`, `log`, `diff`);
//! `git_ops.rs` has the commands that change something.

use super::project_ctx::{
    api_request, current_project_name, path_resolve, project_api_path, C_CYAN, C_DIM, C_GREEN, C_RED, C_RESET,
    C_YELLOW,
};
use super::schedule::slice16;
use super::git_ops;
use crate::{
    assistant::git_support::hide_remote_urls,
    basic::appearance::js_trim,
    cli::{
        client::{CliClient, CliContext},
        slice_d::{
            cmdr::{Cmd, Matches},
            js_field, js_truthy, js_value_string, pretty_json,
        },
    },
};
use serde_json::{Map, Value};
use std::time::Duration;

pub(super) const C_BOLD: &str = "\x1b[1m";

/// Network commands wait longer than a local one: a fetch or push can take a while.
pub(super) const REMOTE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// `-p`, `--repo` and `--json`, which every `ppm git` command takes.
pub(super) fn git_command(spec: &str, description: &str) -> Cmd {
    Cmd::new(spec, description)
        .opt("-p, --project <name>", "Project name or path (default: the project the current folder is in)")
        .opt("--repo <path>", "A repository inside the project, when the project folder holds several")
        .opt("--json", "Print the route's answer as JSON")
}

/// What `-p`, `--repo` and `--json` said.
pub(super) struct Opts {
    pub project: Option<String>,
    pub repo: Option<String>,
    pub json: bool,
}

impl Opts {
    pub(super) fn of(m: &Matches) -> Opts {
        Opts { project: m.value("--project").map(str::to_owned), repo: m.value("--repo").map(str::to_owned), json: m.flag("--json") }
    }
}

/// `fail`: the error with remote URLs hidden, exit 1.
pub(super) fn fail(message: &str) -> ! {
    eprintln!("{C_RED}Error:{C_RESET} {}", hide_remote_urls(message));
    std::process::exit(1);
}

/// The project's git route `sub`, scoped to `--repo` when given (resolved here, where it was typed).
pub(super) async fn git_request(
    client: &mut CliClient,
    method: &str,
    opts: &Opts,
    sub: &str,
    body: Option<Value>,
    mut query: Vec<(&str, String)>,
    timeout: Option<Duration>,
) -> Value {
    let project = current_project_name(client.context(), opts.project.as_deref()).unwrap_or_else(|e| fail(&e));
    if let Some(repo) = &opts.repo {
        query.push(("repo", path_resolve(repo).to_string_lossy().into_owned()));
    }
    let path = project_api_path(&project, &format!("git/{sub}"), &query);
    match api_request(client, method, &path, body, timeout.unwrap_or(super::project_ctx::DEFAULT_TIMEOUT)).await {
        Ok(v) => v,
        Err(e) => fail(&e.to_string()),
    }
}

/// The route's answer as JSON with `--json`, else the short line.
pub(super) fn report(opts: &Opts, data: &Value, line: &str) {
    if opts.json {
        println!("{}", pretty_json(data));
    } else {
        println!("{line}");
    }
}

pub(super) fn family() -> Cmd {
    let mut git = Cmd::new("git", "Git operations for a project, through the running PPM");
    git = git
        .sub(git_command("status", "Show the branch and every changed file, as Source Control does"))
        .sub(git_command("log", "Show recent commits").opt_default("-n, --count <n>", "Number of commits to show", "\"20\""))
        .sub(git_command("diff [ref1] [ref2]", "Show the diff between two refs, or of the working tree"));
    git_ops::register(git)
}

pub(super) async fn run(ctx: CliContext, m: &Matches) {
    let mut client = CliClient::new(ctx);
    let c = &mut client;
    let path: Vec<&str> = m.path.iter().skip(1).map(String::as_str).collect();
    let opts = Opts::of(m);
    match path.as_slice() {
        ["status"] => status(c, &opts).await,
        ["log"] => log(c, &opts, m.value("--count").unwrap_or("20")).await,
        ["diff"] => diff(c, &opts, m.arg(0), m.arg(1)).await,
        _ => git_ops::run(c, &opts, m, &path).await,
    }
}

// ---- status

fn counts(side: &Value) -> String {
    if js_truthy(&side["whole"]) {
        format!("{C_DIM}({}){C_RESET}", js_field(side, "whole"))
    } else {
        format!("{C_GREEN}+{}{C_RESET} {C_RED}-{}{C_RESET}", js_field(side, "added"), js_field(side, "removed"))
    }
}

fn label(f: &Value) -> String {
    if js_truthy(&f["oldPath"]) {
        format!("{} → {}", js_field(f, "oldPath"), js_field(f, "path"))
    } else {
        js_field(f, "path")
    }
}

fn section(title: &str, files: &[&Value], line: impl Fn(&Value) -> String) {
    if files.is_empty() {
        return;
    }
    println!("\n{C_BOLD}{title}:{C_RESET}");
    for f in files {
        println!("  {}", line(f));
    }
}

fn print_changes(ch: &Value) {
    let b = &ch["branch"];
    let track = if js_truthy(&b["upstream"]) {
        let state = if js_truthy(&b["upstreamGone"]) {
            " (gone)".to_owned()
        } else {
            format!(" ↑{} ↓{}", js_field(b, "ahead"), js_field(b, "behind"))
        };
        format!(" {C_DIM}→ {}{state}{C_RESET}", js_field(b, "upstream"))
    } else if js_truthy(&b["hasRemote"]) {
        format!(" {C_DIM}(not published){C_RESET}")
    } else {
        String::new()
    };
    let head = if b.get("head").map_or(true, Value::is_null) { "(detached)".to_owned() } else { js_field(b, "head") };
    println!("{C_BOLD}On branch:{C_RESET} {C_CYAN}{head}{C_RESET}{track}");
    if let Some(op) = ch.get("operation").filter(|o| js_truthy(o)) {
        println!(
            "{C_YELLOW}A {} is under way:{C_RESET} finish it with 'ppm git continue' or 'ppm git abort'",
            js_field(op, "kind")
        );
    }
    let all: Vec<&Value> = ch["files"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    let flag = |f: &Value, k: &str| js_truthy(&f[k]);
    let conflicts: Vec<&Value> = all.iter().copied().filter(|f| flag(f, "conflict")).collect();
    let staged: Vec<&Value> = all.iter().copied().filter(|f| !flag(f, "conflict") && flag(f, "staged")).collect();
    let unstaged: Vec<&Value> =
        all.iter().copied().filter(|f| !flag(f, "conflict") && !flag(f, "untracked") && flag(f, "unstaged")).collect();
    let untracked: Vec<&Value> = all.iter().copied().filter(|f| flag(f, "untracked")).collect();
    if all.is_empty() {
        println!("{C_GREEN}Nothing to commit, working tree clean{C_RESET}");
    }
    section("Conflicts", &conflicts, |f| format!("{C_RED}!{C_RESET}  {}", js_field(f, "path")));
    section("Staged changes", &staged, |f| {
        format!("{C_YELLOW}{}{C_RESET}  {}  {}", js_field(f, "x"), label(f), counts(&f["staged"]))
    });
    section("Unstaged changes", &unstaged, |f| {
        format!("{C_YELLOW}{}{C_RESET}  {}  {}", js_field(f, "y"), js_field(f, "path"), counts(&f["unstaged"]))
    });
    section("Untracked files", &untracked, |f| format!("{C_DIM}?{C_RESET}  {}", js_field(f, "path")));
    if js_truthy(&ch["stashes"]) {
        let n = js_field(ch, "stashes");
        let plural = if n == "1" { "" } else { "es" };
        println!("\n{C_DIM}{n} stash{plural} (ppm git stash list){C_RESET}");
    }
}

async fn status(c: &mut CliClient, opts: &Opts) {
    let ch = git_request(c, "GET", opts, "changes", None, Vec::new(), None).await;
    if opts.json {
        println!("{}", pretty_json(&ch));
    } else {
        print_changes(&ch);
    }
}

// ---- log

/// `parseInt(text, 10)`: the leading integer after blanks and a sign; NaN when there is none.
fn js_parse_int10(text: &str) -> f64 {
    let t = js_trim(text);
    let (sign, rest) = match t.strip_prefix('-') {
        Some(r) => (-1.0, r),
        None => (1.0, t.strip_prefix('+').unwrap_or(t)),
    };
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return f64::NAN;
    }
    sign * digits.parse::<f64>().unwrap_or(f64::INFINITY)
}

/// `Math.min(Math.max(parseInt(count, 10) || 20, 1), 500)`.
fn commit_count(text: &str) -> i64 {
    let n = js_parse_int10(text);
    let n = if n.is_nan() || n == 0.0 { 20.0 } else { n };
    n.max(1.0).min(500.0) as i64
}

/// `new Date(iso).toLocaleDateString()` in en-US (`12/4/2026`), in the machine's time zone.
fn locale_date(iso: &str) -> String {
    match chrono::DateTime::parse_from_rfc3339(iso) {
        Ok(t) => t.with_timezone(&chrono::Local).format("%-m/%-d/%Y").to_string(),
        Err(_) => "Invalid Date".into(),
    }
}

async fn log(c: &mut CliClient, opts: &Opts, count: &str) {
    let max = commit_count(count);
    let data = git_request(c, "GET", opts, "graph", None, vec![("max", max.to_string())], None).await;
    let commits = data["commits"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if opts.json {
        println!("{}", pretty_json(&data["commits"]));
        return;
    }
    if commits.is_empty() {
        println!("{C_YELLOW}No commits found.{C_RESET}");
        return;
    }
    for c in commits {
        let refs: Vec<String> = c["refs"].as_array().map(|r| r.iter().map(refs_item).collect()).unwrap_or_default();
        let refs = if refs.is_empty() { String::new() } else { format!(" {C_GREEN}({}){C_RESET}", refs.join(", ")) };
        println!("{C_YELLOW}{}{C_RESET}{refs} {}", js_field(c, "abbreviatedHash"), js_field(c, "subject"));
        println!("       {C_CYAN}{}{C_RESET} · {C_DIM}{}{C_RESET}", js_field(c, "authorName"), locale_date(&js_field(c, "authorDate")));
    }
}

/// One element of `refs.join(", ")`: null and undefined are empty, the rest print as in a template.
fn refs_item(v: &Value) -> String {
    if v.is_null() { String::new() } else { js_value_string(v) }
}

// ---- diff

fn print_diff(diff: &str) {
    if js_trim(diff).is_empty() {
        println!("{C_DIM}No differences.{C_RESET}");
        return;
    }
    for line in diff.split('\n') {
        let color = if line.starts_with("@@") {
            C_CYAN
        } else if line.starts_with('+') && !line.starts_with("+++") {
            C_GREEN
        } else if line.starts_with('-') && !line.starts_with("---") {
            C_RED
        } else {
            ""
        };
        if color.is_empty() {
            println!("{line}");
        } else {
            println!("{color}{line}{C_RESET}");
        }
    }
}

async fn diff(c: &mut CliClient, opts: &Opts, ref1: Option<&str>, ref2: Option<&str>) {
    let mut query = Vec::new();
    if let Some(r) = ref1 {
        query.push(("ref1", r.to_owned()));
    }
    if let Some(r) = ref2 {
        query.push(("ref2", r.to_owned()));
    }
    let data = git_request(c, "GET", opts, "diff", None, query, None).await;
    let text = js_field(&data, "diff");
    if opts.json {
        let mut o = Map::new();
        o.insert("diff".into(), data["diff"].clone());
        println!("{}", pretty_json(&Value::Object(o)));
    } else {
        print_diff(&text);
    }
}

/// `hash.slice(0, 7)`: seven UTF-16 units.
pub(super) fn short7(s: &str) -> String {
    slice16(s, 7)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_commit_count_is_parse_int_or_twenty_between_one_and_five_hundred() {
        for (text, want) in [("20", 20), ("5", 5), ("abc", 20), ("0", 20), ("-3", 1), ("1e3", 1), (" 7x", 7), ("+9", 9), ("99999999999999999999", 500), ("501", 500), ("", 20), ("-0", 20)] {
            assert_eq!(commit_count(text), want, "{text:?}");
        }
    }

    #[test]
    fn a_date_is_month_day_year_without_padding() {
        assert!(locale_date("2026-12-04T10:00:00+07:00").contains('/'));
        assert_eq!(locale_date("garbage"), "Invalid Date");
    }
}
