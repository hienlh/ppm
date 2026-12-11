//! `transcript-progress-reader.test.ts`.
use super::*;
use serde_json::json;
use std::io::Write;

fn at(iso: &str) -> i64 {
    iso.parse::<jiff::Timestamp>().unwrap().as_millisecond()
}
fn rec(v: Value) -> String {
    format!("{v}\n")
}
fn assistant_text(text: &str, ts: &str) -> String {
    rec(json!({"type":"assistant","timestamp":ts,"message":{"content":[{"type":"text","text":text}]}}))
}
fn append(path: &std::path::Path, s: &str) {
    std::fs::OpenOptions::new().append(true).create(true).open(path).unwrap().write_all(s.as_bytes()).unwrap();
}
fn texts(r: &AppendedRead) -> Vec<&str> {
    r.lines.iter().map(|l| l.text.as_str()).collect()
}

#[test]
fn takes_assistant_text_tool_names_with_their_input_s_first_line_and_tool_results() {
    let got = claude_record_lines(&json!({"type":"assistant","message":{"content":[
        {"type":"text","text":"Checking\nagain"},
        {"type":"tool_use","name":"Bash","input":{"command":"bun test\n--watch"}},
        {"type":"thinking","thinking":"secret plan"}
    ]}}));
    assert_eq!(got, RecordLines { lines: vec![("Checking".into(), true), ("again".into(), true), ("Bash bun test".into(), true)], unknown: false });
    let many = (0..30).map(|i| format!("l{i}")).collect::<Vec<_>>().join("\n");
    let result = claude_record_lines(&json!({"type":"user","message":{"content":[{"type":"tool_result","content":[{"type":"text","text":many}]}]}})).lines;
    assert_eq!(result.len(), 20);
    // Tool output is what the child read: never quoted to the manager.
    assert!(result.iter().all(|(_, quotable)| !quotable));
    // An input with no command is its JSON, first line only.
    let call = claude_record_lines(&json!({"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{"file_path":"/a"}}]}}));
    assert_eq!(call.lines, vec![("Read {\"file_path\":\"/a\"}".into(), true)]);
}

#[test]
fn skips_the_user_s_own_words_and_bookkeeping_records() {
    assert!(claude_record_lines(&json!({"type":"user","message":{"content":"please do it"}})).lines.is_empty());
    assert!(claude_record_lines(&json!({"type":"user","message":{"content":[{"type":"text","text":"nudge"}]}})).lines.is_empty());
    assert_eq!(claude_record_lines(&json!({"type":"api-request","message":{"content":[{"type":"weird"}]}})), RecordLines::default());
    assert_eq!(claude_record_lines(&json!({"type":"ai-title","title":"x"})), RecordLines::default());
}

#[test]
fn flags_an_unknown_content_block_counts_as_progress() {
    assert!(claude_record_lines(&json!({"type":"assistant","message":{"content":[{"type":"hologram"}]}})).unknown);
    assert!(claude_record_lines(&json!({"type":"assistant","message":{"content":[{"text":"no type"}]}})).unknown);
}

#[test]
fn codex_reads_agent_messages_calls_and_their_output() {
    let t = |r: Value| codex_record_lines(&r).lines.into_iter().map(|l| l.0).collect::<Vec<_>>();
    assert_eq!(t(json!({"type":"event_msg","payload":{"type":"agent_message","message":"done step"}})), ["done step"]);
    assert_eq!(t(json!({"type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{\"cmd\":\"ls\"}"}})), ["shell {\"cmd\":\"ls\"}"]);
    assert_eq!(
        codex_record_lines(&json!({"type":"response_item","payload":{"type":"function_call_output","output":"a\nb"}})).lines,
        vec![("a".into(), false), ("b".into(), false)]
    );
    assert_eq!(codex_record_lines(&json!({"type":"event_msg","payload":{"type":"token_count"}})), RecordLines::default());
    assert!(codex_record_lines(&json!({"type":"response_item","payload":{"type":"brand_new"}})).unknown);
    assert_eq!(t(json!({"type":"response_item","payload":{"type":"message","role":"user","content":"hi"}})), Vec::<String>::new());
    assert_eq!(t(json!({"type":"response_item","payload":{"type":"function_call_output","output":{"content":"x\ny"}}})), ["x", "y"]);
}

#[test]
fn reads_only_what_was_appended_since_the_offset_complete_lines_only() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.jsonl");
    std::fs::write(&file, assistant_text("one", "2026-01-01T00:00:00Z")).unwrap();
    let first = read_appended(&file, 0, "claude", 0).unwrap();
    assert_eq!(texts(&first), ["one"]);
    append(&file, &(assistant_text("two", "2026-01-01T00:01:00Z") + r#"{"type":"assistant","partial"#));
    let second = read_appended(&file, first.offset, "claude", 0).unwrap();
    assert_eq!(texts(&second), ["two"]);
    assert_eq!(second.lines[0].at, Some(at("2026-01-01T00:01:00Z")));
    // The partial record is read once it is complete.
    append(&file, "\"}\n");
    assert!(read_appended(&file, second.offset, "claude", 0).unwrap().lines.is_empty());
}

#[test]
fn leaves_out_records_from_before_the_hand_off() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.jsonl");
    std::fs::write(&file, assistant_text("old", "2026-01-01T00:00:00Z") + &assistant_text("new", "2026-01-01T02:00:00Z")).unwrap();
    assert_eq!(texts(&read_appended(&file, 0, "claude", at("2026-01-01T01:00:00Z")).unwrap()), ["new"]);
}

#[test]
fn reads_at_most_256_kb_keeping_the_tail_so_a_10_mb_file_is_not_read_whole() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.jsonl");
    let filler = assistant_text(&"x".repeat(1000), "2026-01-01T00:00:00Z");
    let n = (10 * 1024 * 1024usize).div_ceil(filler.len());
    std::fs::write(&file, filler.repeat(n) + &assistant_text("tail line", "2026-01-01T00:00:01Z")).unwrap();
    let read = read_appended(&file, 0, "claude", 0).unwrap();
    assert_eq!(read.lines.last().unwrap().text, "tail line");
    assert!(read.lines.len() <= (MAX_READ_BYTES as usize).div_ceil(filler.len()) * 40);
}

#[test]
fn starts_over_when_the_file_shrank_and_answers_none_for_a_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.jsonl");
    std::fs::write(&file, assistant_text("a", "2026-01-01T00:00:00Z").repeat(5)).unwrap();
    let big = read_appended(&file, 0, "claude", 0).unwrap();
    std::fs::write(&file, assistant_text("b", "2026-01-01T00:00:00Z")).unwrap();
    assert_eq!(texts(&read_appended(&file, big.offset, "claude", 0).unwrap()), ["b"]);
    assert!(read_appended(&dir.path().join("nope.jsonl"), 0, "claude", 0).is_none());
}

const N: i64 = 30 * 60_000;

fn line(text: &str, at: i64) -> TranscriptLine {
    TranscriptLine { text: text.into(), at: Some(at), quotable: false }
}

#[test]
fn counts_a_new_form_as_progress_and_a_repeat_as_none() {
    let t0 = 1_000_000;
    let (progress, recent) = judge_progress(&[line("memory 86% waiting", t0)], &vec![], t0, 3 * N);
    assert_eq!(progress, Some(t0));
    let (again, _) = judge_progress(&[line("memory 87% waiting", t0 + 5 * 60_000)], &recent, t0 + 5 * 60_000, 3 * N);
    assert_eq!(again, None);
}

#[test]
fn treats_a_form_last_seen_more_than_3_intervals_before_the_line_as_new_again() {
    let t0 = 1_000_000;
    let (_, recent) = judge_progress(&[line("ping", t0)], &vec![], t0, 3 * N);
    assert_eq!(judge_progress(&[line("ping", t0 + 3 * N)], &recent, t0 + 3 * N, 3 * N).0, Some(t0 + 3 * N));
}

#[test]
fn keeps_at_most_64_forms() {
    let lines: Vec<_> = (0..100u8).map(|i| line(&format!("step {}{}", (65 + i % 26) as char, (65 + i / 26) as char), i as i64)).collect();
    assert_eq!(judge_progress(&lines, &vec![], 100, 3 * N).1.len(), 64);
}

#[test]
fn forms_the_reference_stored_read_back_and_round_trip() {
    // TS writes `JSON.stringify([...map])`, with times that may carry a fraction (a file's mtime).
    let stored = r#"[["memory # waiting",1765432100123.4567],["ping",5],["bad"],[1,2],"x"]"#;
    let forms = parse_recent_forms(Some(stored));
    assert_eq!(forms, vec![("memory # waiting".to_owned(), 1765432100123), ("ping".to_owned(), 5)]);
    assert_eq!(recent_forms_json(&forms), r#"[["memory # waiting",1765432100123],["ping",5]]"#);
    assert_eq!(parse_recent_forms(Some("not json")), vec![]);
    assert_eq!(parse_recent_forms(None), vec![]);
}
