//! The "before" of every file a codex patch changed (`codex-file-baselines.ts`), and the diff run backwards that works it
//! out (`reverse-unified-diff.ts`).
//!
//! Codex applies a patch before PPM hears of it, so unlike a Claude tool there is no moment to read the file first. The
//! completed item carries enough to work it out instead: an added file did not exist, a deleted file's content is in
//! the item, and an update's unified diff run backwards over the file now on disk gives the file it replaced. That last
//! one is checked line by line; a file something else has written since is left to the review's git fallback, and its
//! history gets only the state after the patch, which names no call.
use super::capture::{self, Source};
use super::shell;
use crate::chat::codex_history::diff_to_old_new;
use crate::Server;
use serde_json::Value;
use std::path::Path;

struct Hunk {
    old_count: i64,
    new_start: i64,
    new_count: i64,
    old_lines: Vec<String>,
    new_lines: Vec<String>,
}

fn digits(s: &str) -> Option<(i64, &str)> {
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    if end == 0 {
        return None;
    }
    Some((s[..end].parse().ok()?, &s[end..]))
}

/// `^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@`: (old count, new start, new count).
fn hunk_header(line: &str) -> Option<(i64, i64, i64)> {
    let rest = line.strip_prefix("@@ -")?;
    let (_, rest) = digits(rest)?;
    let (old_count, rest) = match rest.strip_prefix(',') {
        Some(r) => digits(r).map(|(n, r)| (Some(n), r))?,
        None => (None, rest),
    };
    let (new_start, rest) = digits(rest.strip_prefix(" +")?)?;
    let (new_count, rest) = match rest.strip_prefix(',') {
        Some(r) => digits(r).map(|(n, r)| (Some(n), r))?,
        None => (None, rest),
    };
    rest.starts_with(" @@").then_some((old_count.unwrap_or(1), new_start, new_count.unwrap_or(1)))
}

/// The file a unified diff was made from, given the file it produced; `None` when a line the diff says the new file
/// holds is not where it says, so the review falls back to git.
pub(crate) fn reverse_unified_diff(after: &str, diff: &str) -> Option<String> {
    #[derive(Clone, Copy, PartialEq)]
    enum Last {
        Old,
        New,
        Both,
    }
    let mut hunks: Vec<Hunk> = Vec::new();
    let mut last: Option<Last> = None;
    let (mut old_no_eol, mut new_no_eol) = (false, false);
    for line in diff.split('\n') {
        if let Some((old_count, new_start, new_count)) = hunk_header(line) {
            hunks.push(Hunk { old_count, new_start, new_count, old_lines: vec![], new_lines: vec![] });
            continue;
        }
        let Some(hunk) = hunks.last_mut() else { continue };
        if line.starts_with('\\') {
            // "\ No newline at end of file" describes the line just before it.
            if matches!(last, Some(Last::Old | Last::Both)) {
                old_no_eol = true;
            }
            if matches!(last, Some(Last::New | Last::Both)) {
                new_no_eol = true;
            }
            continue;
        }
        let body = line.get(1..).unwrap_or("").to_owned();
        if line.starts_with('+') {
            hunk.new_lines.push(body);
            last = Some(Last::New);
        } else if line.starts_with('-') {
            hunk.old_lines.push(body);
            last = Some(Last::Old);
        } else if line.starts_with(' ') || line.is_empty() {
            // A blank context line can lose its leading space on the way through.
            if line.is_empty() && hunk.old_lines.len() + hunk.new_lines.len() == 0 {
                continue;
            }
            hunk.old_lines.push(body.clone());
            hunk.new_lines.push(body);
            last = Some(Last::Both);
        } else {
            return None;
        }
    }
    if hunks.is_empty() {
        return None;
    }
    let after_eol = after.ends_with('\n');
    let mut lines: Vec<String> = after.split('\n').map(str::to_owned).collect();
    if after_eol {
        lines.pop();
    }
    // Bottom-up, so a hunk's line numbers are still those of the file it was written against.
    for h in hunks.iter_mut().rev() {
        // Trailing blank context lines are an artefact of splitting the diff text on "\n".
        while h.new_lines.len() as i64 > h.new_count
            && h.old_lines.len() as i64 > h.old_count
            && h.new_lines.last().is_some_and(String::is_empty)
            && h.old_lines.last().is_some_and(String::is_empty)
        {
            h.new_lines.pop();
            h.old_lines.pop();
        }
        if h.new_lines.len() as i64 != h.new_count || h.old_lines.len() as i64 != h.old_count {
            return None;
        }
        // A count of 0 names the line *after which* the old lines stood.
        let at = if h.new_count == 0 { h.new_start } else { h.new_start - 1 };
        if at < 0 || at + h.new_count > lines.len() as i64 {
            return None;
        }
        let at = at as usize;
        if lines[at..at + h.new_lines.len()] != h.new_lines[..] {
            return None;
        }
        lines.splice(at..at + h.new_lines.len(), h.old_lines.iter().cloned());
    }
    let before_eol = if old_no_eol { false } else if new_no_eol { true } else { after_eol };
    let body = lines.join("\n");
    Some(if before_eol && !lines.is_empty() { format!("{body}\n") } else { body })
}

/// `String(value ?? "")`.
fn js_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

struct Change {
    path: String,
    op: &'static str,
    old_string: String,
    unified_diff: Option<String>,
    move_path: Option<String>,
}

/// Live `fileChange.changes` (app-server v2): `[{ path, kind: { type, move_path }, diff }]` (`fileUpdateChanges`).
fn file_update_changes(raw: &Value) -> Vec<Change> {
    let Some(list) = raw.as_array() else { return vec![] };
    list.iter()
        .filter_map(|c| {
            let path = js_text(&c["path"]);
            if path.is_empty() {
                return None;
            }
            let text = js_text(&c["diff"]);
            let kind = c["kind"]["type"].as_str();
            Some(match kind {
                Some("add") => Change { path, op: "add", old_string: String::new(), unified_diff: None, move_path: None },
                Some("delete") => {
                    let old_string = if text.starts_with("@@") { diff_to_old_new(&text).0 } else { text };
                    Change { path, op: "delete", old_string, unified_diff: None, move_path: None }
                }
                _ => {
                    // An update's diff, without the "Moved to:" note codex appends to a moved file's.
                    let unified = text.find("\n\nMoved to: ").map_or(text.as_str(), |at| &text[..at]).to_owned();
                    let move_path = c["kind"]["move_path"].as_str().filter(|m| !m.is_empty()).map(str::to_owned);
                    Change { path, op: "update", old_string: String::new(), unified_diff: Some(unified), move_path }
                }
            })
        })
        .collect()
}

/// A completed `fileChange` item: its files' baselines are kept before this returns (`recordFileChangeBaselines`), and
/// each file's two states go in the history under the item's id. Every file is also noted as one a file tool wrote, so
/// the session's later shell brackets know its repository.
pub(crate) fn record_file_change_baselines(server: &Server, session: &str, item: &Value, cwd: &Path) {
    if item["type"] != "fileChange" {
        return;
    }
    let status = if item["status"].is_object() { &item["status"]["type"] } else { &item["status"] };
    if status != "completed" {
        return;
    }
    let call = item["id"].as_str().unwrap_or("");
    let cwd = cwd.to_string_lossy();
    for change in file_update_changes(&item["changes"]) {
        let abs = super::resolve_in(&cwd, &change.path);
        shell::note_file_tool_write(session, &abs);
        let before: Option<Source> = match change.op {
            "add" => Some(Source::Absent),
            "delete" => Some(Source::Bytes(change.old_string.into_bytes())),
            _ => change.unified_diff.as_deref().filter(|d| !d.is_empty() && change.move_path.is_none()).and_then(|diff| {
                let now = std::fs::read(&abs).ok()?;
                reverse_unified_diff(&String::from_utf8_lossy(&now), diff).map(|text| Source::Bytes(text.into_bytes()))
            }),
        };
        if shell::credential(server, &abs) {
            continue;
        }
        let path = abs.to_string_lossy();
        if let Some(source) = &before {
            if !capture::has_baseline(&server.home, session, &path) {
                capture::record_baseline(&server.home, session, &path, source);
            }
        }
        if call.is_empty() {
            continue;
        }
        if let Some(source) = &before {
            capture::observe_state(server, session, &path, call, true, Some(source));
        }
        capture::observe_state(server, session, &path, call, false, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SESSION: &str = "019a0bcb-1e03-7960-9bbb-1d8d9922eeaa";

    /// Every case TS's own tests use, 300 seeded random edits and the refusals, answered by TS's `reverseUnifiedDiff`
    /// (`tests/contracts/codex-patch-traces/reverse-unified-diff.gen.ts`): the port answers the same, null for null.
    #[test]
    fn reverse_unified_diff_answers_as_ts_on_every_recorded_case() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../../../../tests/contracts/codex-patch-traces/reverse-unified-diff.json")).unwrap();
        assert!(cases.len() > 300);
        for (i, c) in cases.iter().enumerate() {
            let got = reverse_unified_diff(c["after"].as_str().unwrap(), c["diff"].as_str().unwrap());
            assert_eq!(got.as_deref(), c["before"].as_str(), "case {i}: {c}");
        }
    }

    fn baseline(server: &Server, path: &Path) -> Option<Value> {
        let file = server.home.join("session-baselines").join(SESSION).join(super::super::record_name(&path.to_string_lossy()));
        std::fs::read_to_string(file).ok().map(|t| serde_json::from_str(&t).unwrap())
    }

    /// Each history state as (call, phase, file absent, text).
    fn states(server: &Server, path: &Path) -> Vec<(String, String, bool, Value)> {
        let name = super::super::record_name(&path.to_string_lossy());
        let file = server.home.join("session-baselines").join(SESSION).join("history").join(Path::new(&name).with_extension("jsonl"));
        let Ok(text) = std::fs::read_to_string(file) else { return vec![] };
        text.lines()
            .skip(1)
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .map(|s| (s["c"].as_str().unwrap().to_owned(), s["p"].as_str().unwrap().to_owned(), s["h"].is_null(), s["f"].clone()))
            .collect()
    }

    fn setup() -> (tempfile::TempDir, Server, tempfile::TempDir) {
        let home = tempfile::tempdir().unwrap();
        let server = crate::test_server(home.path());
        (home, server, tempfile::tempdir().unwrap())
    }

    /// TS: "works out each file's before from a completed patch that is already on disk".
    #[test]
    fn each_file_s_before_is_worked_out_from_a_completed_patch() {
        let (_home, server, work) = setup();
        let updated = work.path().join("plan.md");
        std::fs::write(&updated, "a\nB\nc\nd\nE\n").unwrap();
        let item = json!({"type":"fileChange","status":"completed","changes":[
            {"path":updated,"kind":{"type":"update","move_path":null},"diff":"@@ -1,4 +1,5 @@\n a\n-b\n+B\n c\n d\n+E\n"},
            {"path":work.path().join("new.srt"),"kind":{"type":"add"},"diff":"1\n"},
            {"path":work.path().join("gone.txt"),"kind":{"type":"delete"},"diff":"was here\n"},
        ]});
        record_file_change_baselines(&server, SESSION, &item, work.path());
        let kept = baseline(&server, &updated).unwrap();
        assert_eq!((kept["existed"].clone(), kept["content"].clone()), (json!(true), json!("a\nb\nc\nd\n")));
        assert_eq!(baseline(&server, &work.path().join("new.srt")).unwrap()["existed"], false);
        let gone = baseline(&server, &work.path().join("gone.txt")).unwrap();
        assert_eq!((gone["existed"].clone(), gone["content"].clone()), (json!(true), json!("was here\n")));
    }

    /// TS: "puts each file's two states in the history under the patch's item id".
    #[test]
    fn each_file_s_two_states_go_in_the_history_under_the_item_id() {
        let (_home, server, work) = setup();
        let updated = work.path().join("plan.md");
        std::fs::write(&updated, "a\nB\nc\nd\n").unwrap();
        let gone = work.path().join("gone.txt");
        let item = json!({"type":"fileChange","id":"item_7","status":"completed","changes":[
            {"path":updated,"kind":{"type":"update","move_path":null},"diff":"@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n"},
            {"path":gone,"kind":{"type":"delete"},"diff":"was here\n"},
        ]});
        record_file_change_baselines(&server, SESSION, &item, work.path());
        let state = |phase: &str, absent: bool, text: Value| ("item_7".to_owned(), phase.to_owned(), absent, text);
        assert_eq!(states(&server, &updated), vec![state("b", false, json!("a\nb\nc\nd\n")), state("a", false, json!("a\nB\nc\nd\n"))]);
        assert_eq!(states(&server, &gone), vec![state("b", false, json!("was here\n")), state("a", true, Value::Null)]);
    }

    /// TS: "a later patch to the same file does not replace the first before".
    #[test]
    fn a_later_patch_does_not_replace_the_first_before() {
        let (_home, server, work) = setup();
        let file = work.path().join("a.ts");
        let patch = |diff: &str| json!({"type":"fileChange","status":"completed","changes":[{"path":file,"kind":{"type":"update"},"diff":diff}]});
        std::fs::write(&file, "two\n").unwrap();
        record_file_change_baselines(&server, SESSION, &patch("@@ -1,1 +1,1 @@\n-one\n+two\n"), work.path());
        std::fs::write(&file, "three\n").unwrap();
        record_file_change_baselines(&server, SESSION, &patch("@@ -1,1 +1,1 @@\n-two\n+three\n"), work.path());
        assert_eq!(baseline(&server, &file).unwrap()["content"], "one\n");
    }

    /// TS: "keeps nothing for a patch that failed, or a file changed since by something else"; a moved file has no before.
    #[test]
    fn nothing_is_kept_for_a_failed_patch_or_a_file_changed_since() {
        let (_home, server, work) = setup();
        let file = work.path().join("a.ts");
        std::fs::write(&file, "edited by hand\n").unwrap();
        let update = |status: Value, kind: Value| json!({"type":"fileChange","status":status,"changes":[{"path":file,"kind":kind,"diff":"@@ -1,1 +1,1 @@\n-one\n+two\n"}]});
        record_file_change_baselines(&server, SESSION, &update(json!("completed"), json!({"type":"update"})), work.path());
        record_file_change_baselines(&server, SESSION, &json!({"type":"fileChange","status":"failed","changes":[{"path":work.path().join("b.ts"),"kind":{"type":"add"},"diff":"x"}]}), work.path());
        record_file_change_baselines(&server, SESSION, &json!({"type":"commandExecution","status":"completed"}), work.path());
        std::fs::write(&file, "two\n").unwrap();
        record_file_change_baselines(&server, SESSION, &update(json!("completed"), json!({"type":"update","move_path":"/elsewhere/a.ts"})), work.path());
        assert!(!server.home.join("session-baselines").join(SESSION).exists() || std::fs::read_dir(server.home.join("session-baselines").join(SESSION)).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().ends_with(".json")));
    }

    /// TS: "resolves a relative path against the thread's directory"; a status object counts as its type.
    #[test]
    fn a_relative_path_resolves_against_the_thread_s_directory() {
        let (_home, server, work) = setup();
        let item = json!({"type":"fileChange","status":{"type":"completed"},"changes":[{"path":"src/new.ts","kind":{"type":"add"},"diff":"x\n"}]});
        record_file_change_baselines(&server, SESSION, &item, work.path());
        // The record is named after the resolved path, which uses the platform's separator.
        assert_eq!(baseline(&server, &work.path().join("src").join("new.ts")).unwrap()["existed"], false);
    }
}
