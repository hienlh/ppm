//! One finished turn as the reflector reads it (ppm/154 phase B), from PPM's own session trace rather than the
//! provider's transcript: the trace is keyed by the same turn id as the run's scorecard row, is the same for Claude and
//! Codex, and its rows were already put through the vault scrubber when they were written. What it shows is what the
//! person and the AI said, which tools ran and whether each failed, and how the turn ended. Tool output is left out on
//! purpose (as `read_session_turns` leaves it out): it is untrusted text and the bulk of any turn.

use rusqlite::{params, Connection, OpenFlags};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

/// Most characters one message shows before it is cut.
const MAX_MESSAGE_CHARS: usize = 4_000;
/// Most characters the whole turn shows; a longer one keeps its start and, mostly, its end (where it went wrong).
const MAX_TURN_CHARS: usize = 40_000;
const HEAD_CHARS: usize = 12_000;
/// Rows read past the turn's first, at most: the turn itself and the person's next message.
const MAX_ROWS: i64 = 20_000;

#[derive(Debug, PartialEq)]
pub(crate) struct TurnText {
    pub turn: String,
    /// What the person wrote next (from PPM or Telegram), when they did.
    pub next_message: Option<String>,
    /// The skills the turn loaded (phase D): names given to the Skill tool, and paths of a SKILL.md it read.
    pub skills: Vec<String>,
}

/// The turn `turn_id` of `session`, or None when the trace has no row of it (a trace cleaned up, or never written).
/// Read only with a short busy wait, as the greeting's readers do: a trace another process is writing is not waited on.
pub(crate) fn read(home: &Path, session: &str, turn_id: &str) -> rusqlite::Result<Option<TurnText>> {
    let path = home.join("session-trace.db");
    if !path.is_file() {
        return Ok(None);
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    db.busy_timeout(Duration::from_millis(500))?;
    read_in(&db, session, turn_id)
}

pub(crate) fn read_in(db: &Connection, session: &str, turn_id: &str) -> rusqlite::Result<Option<TurnText>> {
    let mut stmt = db.prepare(
        "WITH t AS (SELECT coalesce((SELECT trace_id FROM trace_aliases WHERE alias_id=?1), ?1) AS id)
         SELECT turn_id, origin, type, payload_json FROM session_events, t
         WHERE trace_id=t.id AND seq >= (SELECT min(seq) FROM session_events, t WHERE trace_id=t.id AND turn_id=?2)
         ORDER BY seq LIMIT ?3",
    )?;
    let rows: Vec<(Option<String>, String, String, String)> =
        stmt.query_map(params![session, turn_id, MAX_ROWS], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<Result<_, _>>()?;
    if rows.is_empty() {
        return Ok(None);
    }
    let mut lines: Vec<String> = Vec::new();
    let mut prose = String::new();
    // (toolUseId, where its line sits, the line without its status), filled in once the results are known.
    let mut tools: Vec<(String, usize, String)> = Vec::new();
    let mut status: HashMap<String, &'static str> = HashMap::new();
    let mut next_message = None;
    let mut skills: Vec<String> = Vec::new();
    let flush = |prose: &mut String, lines: &mut Vec<String>| {
        if !prose.trim().is_empty() {
            lines.push(format!("Assistant: {}", cut(prose.trim(), MAX_MESSAGE_CHARS)));
        }
        prose.clear();
    };
    for (turn, origin, kind, payload) in &rows {
        let p: Value = serde_json::from_str(payload).unwrap_or(Value::Null);
        if turn.as_deref() != Some(turn_id) {
            // A later turn: only the person's next message is wanted from it.
            if kind == "user_message" && matches!(origin.as_str(), "ws" | "telegram") {
                next_message = Some(cut(text_of(&p).trim(), MAX_MESSAGE_CHARS));
                break;
            }
            continue;
        }
        if p["parentToolUseId"].as_str().is_some_and(|s| !s.is_empty()) {
            continue; // a subagent's own work
        }
        match kind.as_str() {
            "user_message" => {
                flush(&mut prose, &mut lines);
                lines.push(format!("User: {}", cut(text_of(&p).trim(), MAX_MESSAGE_CHARS)));
            }
            "text" => prose.push_str(&text_of(&p)),
            "tool_use" => {
                flush(&mut prose, &mut lines);
                for r in skill_refs(&p) {
                    if !skills.contains(&r) && skills.len() < 20 {
                        skills.push(r);
                    }
                }
                let tool = one_line(p["tool"].as_str().unwrap_or("tool"), 80);
                let arg = short_arg(&p["input"]);
                let id = p["toolUseId"].as_str().unwrap_or("").to_owned();
                tools.push((id, lines.len(), format!("→ {tool}{}", if arg.is_empty() { String::new() } else { format!(" {arg}") })));
                lines.push(String::new());
            }
            "tool_result" => {
                if let Some(id) = p["toolUseId"].as_str() {
                    status.insert(id.to_owned(), if p["isError"] == true { "failed" } else { "ok" });
                }
            }
            "error" => {
                flush(&mut prose, &mut lines);
                lines.push(format!("(error: {})", one_line(p["message"].as_str().unwrap_or(""), 300)));
            }
            "approval_resolved" if p["approved"] == false => {
                flush(&mut prose, &mut lines);
                lines.push("(the person denied an approval)".into());
            }
            "turn_aborted" => {
                flush(&mut prose, &mut lines);
                lines.push("(stopped by the person)".into());
            }
            "run_failed" => {
                flush(&mut prose, &mut lines);
                lines.push(format!("(the run failed: {})", one_line(p["message"].as_str().unwrap_or(""), 300)));
            }
            "done" => {
                flush(&mut prose, &mut lines);
                if let Some(sub) = p["resultSubtype"].as_str().filter(|s| *s != "success") {
                    lines.push(format!("(turn ended: {})", one_line(sub, 80)));
                }
            }
            _ => {}
        }
    }
    flush(&mut prose, &mut lines);
    for (id, at, text) in tools {
        lines[at] = format!("{text} · {}", status.get(&id).copied().unwrap_or("no result"));
    }
    let turn = lines.into_iter().filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n");
    Ok(Some(TurnText { turn: fit(&turn), next_message: next_message.filter(|m| !m.is_empty()), skills }))
}

/// The skills one tool call loaded: the Skill tool's name, or a SKILL.md read by path (a Read, or a shell command
/// such as Codex's `sed -n 1,200p …/SKILL.md`).
pub(crate) fn skill_refs(p: &Value) -> Vec<String> {
    let input = &p["input"];
    if p["tool"] == "Skill" {
        return ["skill", "command", "name"].iter().find_map(|k| input[*k].as_str()).map(|n| vec![n.trim().trim_start_matches('/').to_owned()]).unwrap_or_default();
    }
    let mut out = Vec::new();
    for key in ["file_path", "path", "command", "cmd"] {
        let text = match &input[key] {
            Value::String(s) => s.clone(),
            Value::Array(a) => a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "),
            _ => continue,
        };
        for word in text.split_whitespace() {
            let w = word.trim_matches(['"', '\'', '`', ';', ',']);
            if w.ends_with("/SKILL.md") && w.starts_with('/') {
                out.push(w.to_owned());
            }
        }
    }
    out
}

/// A message's text, or the start of a row the trace cut for its size.
fn text_of(p: &Value) -> String {
    if p["truncated"] == true {
        return format!("{}… (cut)", p["head"].as_str().unwrap_or(""));
    }
    p["text"].as_str().or_else(|| p["content"].as_str()).unwrap_or("").to_owned()
}

/// What a tool was pointed at, on one line: the command, path, pattern or address, else its first short string.
fn short_arg(input: &Value) -> String {
    for key in ["command", "file_path", "path", "pattern", "url", "query", "description"] {
        if let Some(v) = input[key].as_str().filter(|v| !v.trim().is_empty()) {
            return one_line(v, 120);
        }
    }
    input.as_object().and_then(|o| o.values().find_map(Value::as_str)).map(|v| one_line(v, 120)).unwrap_or_default()
}

fn one_line(s: &str, max: usize) -> String {
    cut(&s.split_whitespace().collect::<Vec<_>>().join(" "), max)
}

fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

/// The start of a long turn and as much of its end as fits.
fn fit(turn: &str) -> String {
    let n = turn.chars().count();
    if n <= MAX_TURN_CHARS {
        return turn.to_owned();
    }
    let head: String = turn.chars().take(HEAD_CHARS).collect();
    let tail: String = turn.chars().skip(n - (MAX_TURN_CHARS - HEAD_CHARS)).collect();
    format!("{head}\n… ({} characters of the turn left out) …\n{tail}", n - MAX_TURN_CHARS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn trace(rows: &[(&str, Option<&str>, &str, Value)]) -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE session_events (trace_id TEXT NOT NULL, seq INTEGER NOT NULL, turn_id TEXT, ts INTEGER NOT NULL, source TEXT NOT NULL,
               origin TEXT NOT NULL, provider_id TEXT, ref_id TEXT, type TEXT NOT NULL, payload_json TEXT NOT NULL, PRIMARY KEY (trace_id, seq));
             CREATE TABLE trace_aliases (alias_id TEXT PRIMARY KEY, trace_id TEXT NOT NULL, ts INTEGER NOT NULL);",
        )
        .unwrap();
        for (seq, (origin, turn, kind, payload)) in rows.iter().enumerate() {
            db.execute(
                "INSERT INTO session_events VALUES('s1',?1,?2,0,'agent',?3,'claude',NULL,?4,?5)",
                params![seq as i64, turn, origin, kind, payload.to_string()],
            )
            .unwrap();
        }
        db
    }

    #[test]
    fn a_turn_reads_as_words_tools_and_how_it_ended_without_tool_output() {
        let db = trace(&[
            ("ws", Some("t0"), "user_message", json!({"type":"user_message","text":"earlier"})),
            ("ws", Some("t1"), "user_message", json!({"type":"user_message","text":"build it"})),
            ("ws", Some("t1"), "text", json!({"type":"text","content":"Building now."})),
            ("ws", Some("t1"), "tool_use", json!({"type":"tool_use","tool":"Bash","toolUseId":"u1","input":{"command":"cargo build\n  --release"}})),
            ("ws", Some("t1"), "tool_result", json!({"type":"tool_result","toolUseId":"u1","isError":true,"output":"SECRET OUTPUT EXIT=143"})),
            ("ws", Some("t1"), "tool_use", json!({"type":"tool_use","tool":"Read","toolUseId":"u2","parentToolUseId":"x","input":{"file_path":"/a"}})),
            ("ws", Some("t1"), "approval_resolved", json!({"type":"approval_resolved","approved":false})),
            ("ws", Some("t1"), "done", json!({"type":"done","resultSubtype":"error_max_turns"})),
            ("schedule", Some("t2"), "user_message", json!({"type":"user_message","text":"a schedule"})),
            ("telegram", Some("t3"), "user_message", json!({"type":"user_message","text":"no, use the lock"})),
            ("ws", Some("t4"), "user_message", json!({"type":"user_message","text":"later still"})),
        ]);
        let got = read_in(&db, "s1", "t1").unwrap().unwrap();
        assert_eq!(
            got.turn,
            "User: build it\nAssistant: Building now.\n→ Bash cargo build --release · failed\n(the person denied an approval)\n(turn ended: error_max_turns)"
        );
        assert!(!got.turn.contains("SECRET"), "tool output is never shown");
        assert_eq!(got.next_message.as_deref(), Some("no, use the lock"), "the person's next words, not a schedule's");
        assert_eq!(read_in(&db, "s1", "nope").unwrap(), None);
    }

    /// Phase D: the skills a turn loaded, by the Skill tool or by reading a SKILL.md; a subagent's and another
    /// turn's do not count.
    #[test]
    fn the_skills_a_turn_loaded_are_named() {
        let db = trace(&[
            ("ws", Some("t1"), "user_message", json!({"type":"user_message","text":"ship it"})),
            ("ws", Some("t1"), "tool_use", json!({"type":"tool_use","tool":"Skill","toolUseId":"u1","input":{"skill":"deploy"}})),
            ("ws", Some("t1"), "tool_use", json!({"type":"tool_use","tool":"Read","toolUseId":"u2","input":{"file_path":"/p/.claude/skills/release/SKILL.md"}})),
            ("ws", Some("t1"), "tool_use", json!({"type":"tool_use","tool":"exec_command","toolUseId":"u3","input":{"cmd":"sed -n 1,200p '/p/.agents/skills/notes/SKILL.md'"}})),
            ("ws", Some("t1"), "tool_use", json!({"type":"tool_use","tool":"Skill","toolUseId":"u4","parentToolUseId":"x","input":{"skill":"sub"}})),
            ("ws", Some("t1"), "tool_use", json!({"type":"tool_use","tool":"Skill","toolUseId":"u5","input":{"skill":"deploy"}})),
            ("ws", Some("t2"), "tool_use", json!({"type":"tool_use","tool":"Skill","toolUseId":"u6","input":{"skill":"later"}})),
        ]);
        let got = read_in(&db, "s1", "t1").unwrap().unwrap();
        assert_eq!(got.skills, vec!["deploy", "/p/.claude/skills/release/SKILL.md", "/p/.agents/skills/notes/SKILL.md"]);
    }

    #[test]
    fn a_renamed_chat_is_found_through_its_alias_and_a_long_turn_keeps_its_end() {
        let mut rows = vec![("ws", Some("t1"), "user_message", json!({"type":"user_message","text":"go"}))];
        for n in 0..200 {
            rows.push(("ws", Some("t1"), "error", json!({"type":"error","message":format!("{n} {}", "x".repeat(280))})));
        }
        rows.push(("ws", Some("t1"), "error", json!({"type":"error","message":"the end"})));
        let db = trace(&rows);
        db.execute("INSERT INTO trace_aliases VALUES('new-id','s1',0)", []).unwrap();
        let got = read_in(&db, "new-id", "t1").unwrap().unwrap();
        assert!(got.turn.chars().count() <= MAX_TURN_CHARS + 100);
        assert!(got.turn.ends_with("(error: the end)"));
        assert!(got.turn.starts_with("User: go"));
        assert_eq!(got.next_message, None);
    }
}
