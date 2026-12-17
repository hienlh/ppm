use super::*;
use serde_json::json;

fn end(id: &str, status: &str, summary: &str, command: &str) -> TaskEnd {
    TaskEnd { task_id: id.into(), status: status.into(), summary: summary.into(), output_file: String::new(), command: command.into(), at: 0 }
}

#[test]
fn a_terminal_notification_is_read_with_the_shell_bar_s_command_and_output() {
    let frame = json!({"type":"system","subtype":"task_notification","task_id":"bagc95hq2","status":"failed",
        "summary":"Background command \"Run the e2e\" failed with exit code 1","output_file":"C:\\t\\bagc95hq2.output"});
    let e = task_end_of(&frame, Some("node e2e.mjs"), None, 5).unwrap();
    assert_eq!(e.task_id, "bagc95hq2");
    assert_eq!(e.status, "failed");
    assert_eq!(e.output_file, "C:\\t\\bagc95hq2.output");
    assert_eq!(e.command, "node e2e.mjs");
    assert_eq!(e.at, 5);
    // The shell bar's output path stands in when the frame has none; no task id, no end.
    let bare = json!({"task_id":"t2","status":"completed"});
    assert_eq!(task_end_of(&bare, None, Some("/tmp/t2.output"), 0).unwrap().output_file, "/tmp/t2.output");
    assert!(task_end_of(&json!({"status":"failed"}), None, None, 0).is_none());
    assert!(task_end_of(&json!({"task_id":"","status":"failed"}), None, None, 0).is_none());
}

#[test]
fn ends_are_kept_once_per_task_and_bounded() {
    let mut ends = Vec::new();
    note(&mut ends, end("a", "failed", "", ""));
    note(&mut ends, end("a", "completed", "", ""));
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].status, "completed");
    for i in 0..30 {
        note(&mut ends, end(&format!("t{i}"), "completed", "", ""));
    }
    assert_eq!(ends.len(), MAX_TASK_ENDS);
    assert_eq!(ends.last().unwrap().task_id, "t29");
    assert_eq!(ends[0].task_id, "t10");
}

#[test]
fn exit_codes_are_read_from_the_cli_summary() {
    assert_eq!(exit_code("Background command \"x\" failed with exit code 1"), Some(1));
    assert_eq!(exit_code("Background command \"x\" completed (exit code 0)"), Some(0));
    assert_eq!(exit_code("exit code -1073741510 after a crash"), Some(-1073741510));
    assert_eq!(exit_code("Background command \"x\" was stopped"), None);
    assert_eq!(exit_code("exit code abc"), None);
}

#[test]
fn a_tail_drops_ansi_and_crlf_and_keeps_the_last_lines() {
    let text: String = (1..=30).map(|i| format!("\u{1b}[31mline {i}\u{1b}[0m\r\n")).collect();
    let t = tail_of(&text);
    assert_eq!(t.lines().count(), TAIL_LINES);
    assert!(t.starts_with("line 19"), "{t}");
    assert!(t.ends_with("line 30"), "{t}");
    assert!(!t.contains('\u{1b}') && !t.contains('\r'));
    // An OSC title sequence goes too.
    assert_eq!(strip_ansi("a\u{1b}]0;title\u{7}b"), "ab");
    // A very long last line is cut to its last characters.
    let long = "x".repeat(TAIL_CHARS * 2) + "END";
    let t = tail_of(&long);
    assert_eq!(t.chars().count(), TAIL_CHARS);
    assert!(t.ends_with("END"));
}

#[test]
fn an_output_file_is_read_only_from_its_end() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.output");
    let mut body = "y".repeat(40_000);
    body.push_str("\nfirst kept\nERR_UNSUPPORTED_ESM_URL_SCHEME\n");
    std::fs::write(&path, &body).unwrap();
    let t = read_tail(path.to_str().unwrap()).unwrap();
    assert!(t.ends_with("ERR_UNSUPPORTED_ESM_URL_SCHEME"), "{t}");
    assert!(!t.contains("yyyy"), "the cut first line is dropped");
    std::fs::write(&path, "  \n").unwrap();
    assert_eq!(read_tail(path.to_str().unwrap()), None);
    assert_eq!(read_tail(dir.path().join("missing").to_str().unwrap()), None);
    assert_eq!(read_tail(""), None);
}

#[test]
fn the_message_says_ppm_wrote_it_why_and_what_each_task_left() {
    let mut e = end("bagc95hq2", "failed", "Background command \"Run the e2e\" failed with exit code 1", "node e2e.mjs");
    e.output_file = "C:\\t\\bagc95hq2.output".into();
    e.at = 1_797_512_275_723; // 2026-12-17T12:57:55.723Z
    let msg = background_message(&[e], "your CLI could not answer it", |p| {
        assert_eq!(p, "C:\\t\\bagc95hq2.output");
        Some("exit 1 in 0s\ncode: 'ERR_UNSUPPORTED_ESM_URL_SCHEME'".into())
    });
    assert!(msg.starts_with("[PPM] This message was written by PPM"), "{msg}");
    assert!(msg.contains("Reason: a background task you started ended"));
    assert!(msg.contains("- `node e2e.mjs`: failed, exit code 1 (task bagc95hq2, ended 12:57:55Z)"), "{msg}");
    assert!(msg.contains("  ERR_UNSUPPORTED") || msg.contains("  code: 'ERR_UNSUPPORTED_ESM_URL_SCHEME'"), "{msg}");
    assert!(msg.contains("Last lines of C:\\t\\bagc95hq2.output:"));
    // No command known: the summary names it. Nothing heard: the chat is told to look.
    let only = background_message(&[end("t9", "completed", "Background command \"x\" completed (exit code 0)", "")], "why", |_| None);
    assert!(only.contains("- Background command \"x\" completed (exit code 0): completed, exit code 0 (task t9"), "{only}");
    let none = background_message(&[], "why", |_| None);
    assert!(none.contains("PPM did not hear which task it was"));
}

#[test]
fn background_wakes_are_capped_per_chat_per_hour() {
    let now = 10 * HOUR_MS;
    let rec = |s: &str, at: i64, outcome: &str| WakeRecord { at, session_id: s.into(), kind: "background", reason: String::new(), outcome: outcome.into() };
    let mut log: Vec<WakeRecord> = (0..MAX_BACKGROUND_WAKES_PER_HOUR as i64).map(|i| rec("a", now - i * 60_000, "delivered")).collect();
    assert!(!background_wake_allowed(&log, "a", now));
    assert!(background_wake_allowed(&log, "b", now), "another chat has its own cap");
    // Skipped wakes and wakes older than an hour do not count.
    log[0] = rec("a", now - HOUR_MS - 1, "delivered");
    assert!(background_wake_allowed(&log, "a", now));
    log[0] = rec("a", now, "skipped: cap");
    assert!(background_wake_allowed(&log, "a", now));
    // Memory wakes are not background wakes.
    log[0] = WakeRecord { kind: "memory", ..rec("a", now, "delivered") };
    assert!(background_wake_allowed(&log, "a", now));
}

#[test]
fn the_log_keeps_the_last_hundred() {
    // A log of its own: the server's is shared by tests running beside this one.
    let mut log = WakeLog::default();
    for i in 0..(WAKE_LOG_SIZE + 7) {
        log.push(WakeRecord { at: i as i64, session_id: "log-test".into(), kind: "stall", reason: String::new(), outcome: "delivered".into() });
    }
    let kept = log.to_vec();
    assert_eq!(kept.len(), WAKE_LOG_SIZE);
    assert_eq!(kept.first().unwrap().at, 7);
    assert_eq!(kept.last().unwrap().at, (WAKE_LOG_SIZE + 6) as i64);
}
