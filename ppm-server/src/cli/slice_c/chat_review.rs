//! `ppm chat changes`, `ppm chat turns` and `ppm chat revert-turn` (`chat-cmd-review.ts`,
//! `chat-cmd-review-read.ts`, `chat-cmd-turns.ts`): the files a chat changed and the Review tab's
//! answers — keep, reopen, revert, undo — through the routes that tab calls. Each answer goes with
//! the version of every file just read, so a file that moved meanwhile is left alone and named as
//! stale. A turn's revert is previewed first and written only with `--yes`.

use super::chat::{request, session_sub, PROJECT_FLAG};
use super::project_ctx::{encode_uri_component, fail, path_resolve, ChatTarget, C_CYAN, C_DIM, C_GREEN, C_RED, C_RESET, C_YELLOW};
use super::schedule::js_num;
use crate::{
    assistant::chat_tools::{describe_turn_revert_file, find_turn},
    basic::file_changes::comparison::compute_review_blocks,
    cli::{
        client::CliClient,
        slice_d::{
            cmdr::{Cmd, Matches},
            js_field, js_truthy, pretty_json,
        },
    },
    schedules::definition::js_number_text,
};
use serde_json::{json, Map, Value};
use std::collections::HashSet;

const CHAT_PROJECT: &str = "The chat's project (default: the one PPM recorded for it)";

fn chat_cmd(spec: &str, description: &str) -> Cmd {
    Cmd::new(spec, description).opt(PROJECT_FLAG, CHAT_PROJECT)
}

pub(super) fn changes_command() -> Cmd {
    Cmd::new("changes", "Review the files a chat changed, as its Review tab does")
        .sub(chat_cmd("list <session-id>", "List the files a chat changed: lines, open blocks, reviewed").opt("--json", "Print the list as JSON"))
        .sub(chat_cmd("diff <session-id> <path>", "Show one changed file's blocks (with their keys) as a diff"))
        .sub(answer_command("keep", "Keep a chat's changes (every unreviewed file when no path is given)"))
        .sub(answer_command(
            "reopen",
            "Open kept changes for review again (every kept or reviewed file when no path is given)",
        ))
        .sub(answer_command(
            "revert",
            "Put files back as they were before the chat changed them; undo is offered afterwards",
        ))
        .sub(chat_cmd("undo <session-id> <undo-id>", "Undo an earlier keep, reopen or revert by the id it printed"))
}

fn answer_command(verb: &str, description: &str) -> Cmd {
    let spec = if verb == "revert" { "revert <session-id> <paths...>".to_owned() } else { format!("{verb} <session-id> [paths...]") };
    chat_cmd(&spec, description)
        .opt("--block <keys...>", "Only these blocks of the one file named (keys from `ppm chat changes diff`)")
}

pub(super) fn turns_command() -> Cmd {
    chat_cmd("turns <session-id>", "List a chat's newest turns with their numbers and how many calls each made")
        .opt("--json", "Print the turns as JSON")
        .opt_default("--limit <n>", "How many of the newest turns (at most 50)", "\"20\"")
}

pub(super) fn revert_turn_command() -> Cmd {
    chat_cmd("revert-turn <session-id> <n>", "Put back what one turn changed: prints the preview, and writes only with --yes")
        .opt("--yes", "Write the changes the preview shows")
}

fn review_sub(t: &ChatTarget, rest: &str) -> String {
    session_sub(&t.id, &format!("/file-changes{rest}"))
}

/// The turns route: `?limit=<n>` (a number the way JavaScript prints it) then `providerId`.
async fn read_turns(c: &mut CliClient, t: &ChatTarget, limit: Option<f64>) -> Value {
    let mut query = Vec::new();
    if let Some(n) = limit {
        query.push(format!("limit={}", if n.is_nan() { "NaN".to_owned() } else { js_number_text(n) }));
    }
    if let Some(p) = t.provider_id.as_deref().filter(|p| !p.is_empty()) {
        query.push(format!("providerId={}", form_encode(p)));
    }
    let q = if query.is_empty() { String::new() } else { format!("?{}", query.join("&")) };
    request(c, "GET", &t.project, &format!("{}{q}", review_sub(t, "/turns")), None).await
}

/// `URLSearchParams` encoding: unreserved bytes stay, a space is `+`, the rest `%XX`.
fn form_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The listed files, asked for with the paths the chat's own tool calls name, as the browser does.
async fn read_files(c: &mut CliClient, t: &ChatTarget) -> Vec<Value> {
    let turns = read_turns(c, t, None).await;
    let r = request(c, "POST", &t.project, &review_sub(t, ""), Some(json!({ "paths": turns["paths"] }))).await;
    r["files"].as_array().cloned().unwrap_or_default()
}

/// The registered folder of the chat's project, which relative paths are read against.
fn project_path_of(c: &CliClient, project: &str) -> String {
    let ctx = c.context();
    match super::project_ctx::read_projects_readonly(ctx) {
        Ok(projects) => projects.into_iter().find(|(name, _)| name == project).map(|(_, path)| path),
        Err(e) => fail(&e),
    }
    .unwrap_or_else(|| crate::api::assistant_work_dir(&ctx.home).to_string_lossy().into_owned())
}

/// The listed file `path` names (absolute, relative to the project, or to the current folder).
fn pick_listed<'a>(files: &'a [Value], project_path: &str, path: &str) -> &'a Value {
    let wanted = [
        path.to_owned(),
        path_resolve(&format!("{}/{path}", project_path.trim_end_matches('/'))).to_string_lossy().into_owned(),
        path_resolve(path).to_string_lossy().into_owned(),
    ];
    files
        .iter()
        .find(|f| wanted.iter().any(|w| f["path"].as_str() == Some(w.as_str())))
        .unwrap_or_else(|| fail(&format!("\"{path}\" is not among this chat's changed files; see `ppm chat changes list`")))
}

/// The path as a list shows it: relative to the project when inside it.
fn shown_path(path: &str, project_path: &str) -> String {
    let root = project_path.trim_end_matches(['/', '\\']);
    if path.len() > root.len() && path.starts_with(root) && matches!(path.as_bytes()[root.len()], b'/' | b'\\') {
        path[root.len() + 1..].to_owned()
    } else {
        path.to_owned()
    }
}

/// `+3 −1`, or what stands in for line counts that could not be taken.
fn line_counts(f: &Value) -> String {
    if f.get("additions").is_none_or(Value::is_null) && f.get("deletions").is_none_or(Value::is_null) {
        return "binary or too large".into();
    }
    let n = |k: &str| if f.get(k).is_none_or(Value::is_null) { "0".to_owned() } else { js_field(f, k) };
    format!("+{} −{}", n("additions"), n("deletions"))
}

fn pad_end(s: &str, width: usize) -> String {
    let len = s.encode_utf16().count();
    format!("{s}{}", " ".repeat(width.saturating_sub(len)))
}

fn print_list(files: &[Value], project_path: &str) {
    if files.is_empty() {
        println!("{C_DIM}This chat changed no files PPM can see.{C_RESET}");
        return;
    }
    for f in files {
        let open = match f["blocks"].as_array() {
            Some(blocks) => {
                let open = blocks.iter().filter(|b| !js_truthy(&b["kept"])).count();
                format!("{open}/{} open", blocks.len())
            }
            None => "whole file".to_owned(),
        };
        let mark = if js_truthy(&f["reviewed"]) { format!(" {C_GREEN}reviewed{C_RESET}") } else { String::new() };
        println!(
            "{} {} {}{mark}",
            pad_end(&line_counts(f), 12),
            pad_end(&open, 10),
            shown_path(f["path"].as_str().unwrap_or(""), project_path)
        );
    }
}

fn print_diff(diff: &Value) {
    let cut = if js_truthy(&diff["binary"]) || js_truthy(&diff["tooLarge"]) {
        None
    } else {
        compute_review_blocks(diff["original"].as_str().unwrap_or(""), diff["modified"].as_str().unwrap_or(""), 1000)
    };
    let Some(cut) = cut else {
        println!("{C_DIM}Binary, too large or too slow to diff; it can only be answered whole.{C_RESET}");
        return;
    };
    let kept: HashSet<&str> = diff["blocks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| js_truthy(&b["kept"]))
        .filter_map(|b| b["key"].as_str())
        .collect();
    for b in &cut {
        println!(
            "{C_CYAN}@@ -{},{} +{},{} @@ block {}{}{C_RESET}",
            b.old_from + 1,
            b.old_to - b.old_from,
            b.new_from + 1,
            b.new_to - b.new_from,
            b.key,
            if kept.contains(b.key.as_str()) { " (kept)" } else { "" }
        );
        for row in &b.rows {
            let colour = match row.k {
                '+' => C_GREEN,
                '-' => C_RED,
                _ => "",
            };
            println!("{colour}{}{}{C_RESET}", row.k, row.text);
        }
    }
}

fn print_answer(r: &Value, project_path: &str, verb: &str, t: &ChatTarget) {
    for f in r["files"].as_array().into_iter().flatten() {
        let path = shown_path(f["path"].as_str().unwrap_or(""), project_path);
        if js_truthy(&f["stale"]) {
            println!("{C_YELLOW}stale:{C_RESET} {path} changed since it was read; nothing was done to it");
        } else if js_truthy(&f["error"]) {
            println!("{C_RED}not {verb}:{C_RESET} {path}: {}", js_field(f, "error"));
        } else {
            println!("{C_GREEN}{verb}:{C_RESET} {path}");
        }
    }
    if js_truthy(&r["undoId"]) {
        println!("{C_DIM}Undo: ppm chat changes undo {} {}{C_RESET}", t.id, js_field(r, "undoId"));
    }
}

pub(super) async fn changes(c: &mut CliClient, t: &ChatTarget, m: &Matches, verb: &str) {
    match verb {
        "list" => {
            let files = read_files(c, t).await;
            if m.flag("--json") {
                println!("{}", pretty_json(&json!({ "files": files })));
                return;
            }
            print_list(&files, &project_path_of(c, &t.project));
        }
        "diff" => {
            let project_path = project_path_of(c, &t.project);
            let files = read_files(c, t).await;
            let file = pick_listed(&files, &project_path, m.arg(1).unwrap_or_default());
            let path = encode_uri_component(file["path"].as_str().unwrap_or(""));
            let diff = request(c, "GET", &t.project, &format!("{}?path={path}", review_sub(t, "/diff")), None).await;
            print_diff(&diff);
        }
        "keep" | "reopen" | "revert" => answer(c, t, m, verb).await,
        "undo" => {
            let undo_id = m.arg(1).unwrap_or_default();
            let r = request(c, "POST", &t.project, &review_sub(t, "/undo"), Some(json!({ "undoId": undo_id }))).await;
            if js_truthy(&r["stale"]) {
                fail("Not undone: a file changed since that answer; nothing was put back");
            }
            println!("{C_GREEN}Undone:{C_RESET} {} file(s)", r["files"].as_array().map(Vec::len).unwrap_or(0));
        }
        other => unreachable!("cmdr matched a changes path no handler owns: {other:?}"),
    }
}

/// Every file of an answer, at the version just read; `--block` narrows the one file named.
async fn answer(c: &mut CliClient, t: &ChatTarget, m: &Matches, verb: &str) {
    let paths: Vec<&str> = m.args.iter().skip(1).map(String::as_str).collect();
    let blocks: &[String] = m.many("--block").unwrap_or(&[]);
    let files = read_files(c, t).await;
    let project_path = project_path_of(c, &t.project);
    if !blocks.is_empty() && paths.len() != 1 {
        fail("--block names blocks of one file: give exactly one path with it");
    }
    let any_kept = |f: &Value| f["blocks"].as_array().is_some_and(|b| b.iter().any(|b| js_truthy(&b["kept"])));
    let picked: Vec<&Value> = if paths.is_empty() {
        files
            .iter()
            .filter(|f| match verb {
                "keep" => !js_truthy(&f["reviewed"]),
                _ => js_truthy(&f["reviewed"]) || any_kept(f),
            })
            .collect()
    } else {
        paths.iter().map(|p| pick_listed(&files, &project_path, p)).collect()
    };
    // A Set of the file objects: the same file named twice is answered once, in first-seen order.
    let mut seen: Vec<*const Value> = Vec::new();
    let mut entries = Vec::new();
    for f in picked {
        if seen.contains(&(f as *const Value)) {
            continue;
        }
        seen.push(f as *const Value);
        let mut entry = Map::new();
        entry.insert("path".into(), f["path"].clone());
        entry.insert("version".into(), f["version"].clone());
        if !blocks.is_empty() {
            let known: HashSet<&str> =
                f["blocks"].as_array().into_iter().flatten().filter_map(|b| b["key"].as_str()).collect();
            if let Some(unknown) = blocks.iter().find(|k| !known.contains(k.as_str())) {
                fail(&format!(
                    "{} has no block {unknown}; see `ppm chat changes diff`",
                    shown_path(f["path"].as_str().unwrap_or(""), &project_path)
                ));
            }
            entry.insert("keys".into(), json!(blocks));
        }
        entries.push(Value::Object(entry));
    }
    if entries.is_empty() {
        println!("{C_DIM}Nothing to {verb}.{C_RESET}");
        return;
    }
    let answer = if verb == "reopen" { "open" } else { verb };
    let r = request(c, "POST", &t.project, &review_sub(t, "/answer"), Some(json!({ "answer": answer, "files": entries }))).await;
    let done = match verb {
        "keep" => "kept",
        "reopen" => "reopened",
        _ => "reverted",
    };
    print_answer(&r, &project_path, done, t);
}

pub(super) async fn turns(c: &mut CliClient, t: &ChatTarget, m: &Matches) {
    let limit = m.value("--limit").filter(|l| !l.is_empty()).map(js_num);
    let r = read_turns(c, t, limit).await;
    if m.flag("--json") {
        println!("{}", pretty_json(&r));
        return;
    }
    let turns = r["turns"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if turns.is_empty() {
        println!("{C_DIM}This chat has no turns yet.{C_RESET}");
        return;
    }
    for turn in turns {
        let n = if js_truthy(&turn["unnumbered"]) { "?".to_owned() } else { js_field(turn, "n") };
        let calls = turn["calls"].as_array().map(Vec::len).unwrap_or(0).to_string();
        println!(
            "{C_CYAN}{}{C_RESET}  {}  {} calls  {}",
            pad_start(&n, 4),
            js_field(turn, "at"),
            pad_start(&calls, 3),
            first_line(&js_field(turn, "prompt"))
        );
    }
    let total = r["total"].as_u64().unwrap_or(0) as usize;
    if total > turns.len() {
        println!("{C_DIM}{} older turns are not listed.{C_RESET}", total - turns.len());
    }
}

fn pad_start(s: &str, width: usize) -> String {
    let len = s.encode_utf16().count();
    format!("{}{s}", " ".repeat(width.saturating_sub(len)))
}

fn first_line(s: &str) -> &str {
    s.split('\n').next().unwrap_or("")
}

pub(super) async fn revert_turn(c: &mut CliClient, t: &ChatTarget, m: &Matches) {
    let raw = m.arg(1).unwrap_or_default();
    let n = js_num(raw);
    if !(n.is_finite() && n.fract() == 0.0) || n < 1.0 {
        fail("<n> must be a turn's number, as `ppm chat turns` prints it");
    }
    let turns = read_turns(c, t, None).await;
    let listed = turns["turns"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let turn = match find_turn(listed, n as u64) {
        Ok(turn) => turn,
        Err(why) => fail(&why),
    };
    let calls = turn["calls"].clone();
    if calls.as_array().is_none_or(Vec::is_empty) {
        fail(&format!("Turn {} made no tool calls; there is nothing of it to put back", js_number_text(n)));
    }
    let project_path = project_path_of(c, &t.project);
    let preview = request(c, "POST", &t.project, &review_sub(t, "/revert-turn"), Some(json!({ "calls": calls }))).await;
    println!("Turn {} ({}): {}", js_number_text(n), js_field(turn, "at"), first_line(&js_field(turn, "prompt")));
    let files = preview["files"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    for f in files {
        println!("  {}: {}", shown_path(f["path"].as_str().unwrap_or(""), &project_path), describe_turn_revert_file(f));
    }
    if !files.iter().any(|f| f["action"].as_str() != Some("none") && !js_truthy(&f["error"])) {
        println!("{C_DIM}Nothing of this turn can be put back.{C_RESET}");
        return;
    }
    if !m.flag("--yes") {
        println!("{C_YELLOW}Nothing was written.{C_RESET} Run again with --yes to put these back.");
        return;
    }
    let apply: Vec<Value> = files.iter().map(|f| json!({ "path": f["path"], "version": f["version"] })).collect();
    let applied = request(
        c,
        "POST",
        &t.project,
        &review_sub(t, "/revert-turn"),
        Some(json!({ "calls": turn["calls"], "apply": apply })),
    )
    .await;
    if js_truthy(&applied["stale"]) {
        fail("Not reverted: a file changed since the preview; nothing was written");
    }
    println!("{C_GREEN}Reverted turn {}.{C_RESET}", js_number_text(n));
    if js_truthy(&applied["undoId"]) {
        println!("{C_DIM}Undo: ppm chat changes undo {} {}{C_RESET}", t.id, js_field(&applied, "undoId"));
    }
}
