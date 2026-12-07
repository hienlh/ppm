use super::*;
use std::io::Write;

fn line(text: &str) -> String {
    json!({"type":"assistant","timestamp":"2026-12-07T00:00:00.000Z","message":{"role":"assistant","content":[{"type":"text","text":text}]}})
        .to_string()
}

fn texts(p: &tail::Processed) -> Vec<String> {
    p.items.iter().filter_map(|i| i.envelope["ev"]["content"].as_str().map(str::to_owned)).collect()
}

#[test]
fn a_line_still_being_written_waits_and_a_broken_line_is_passed_over() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent-a.jsonl");
    let first = line("one");
    let second = line("two");
    let (head, rest) = second.split_at(second.len() / 2);
    std::fs::write(&path, format!("{first}\n{head}")).unwrap();
    let r = tail::FileRef { key: "a".into(), path: path.clone(), provider: Provider::Claude };
    let mut f = FileTail::new(r, 0, now_ms());

    let p = tail::process(&mut f, now_ms());
    assert_eq!(texts(&p), ["one"]);
    assert_eq!(f.offset, first.len() as u64 + 1, "the cursor stops at the last whole line");
    assert!(!p.more);

    // Nothing new on disk: the half line is not parsed and nothing is emitted.
    assert!(tail::process(&mut f, now_ms()).items.is_empty());

    // The writer finishes the line, then writes a line that is not JSON, then a good one.
    let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    write!(file, "{rest}\n{{\"type\":\"assistant\",\"mess\n{}\n", line("three")).unwrap();
    let p = tail::process(&mut f, now_ms());
    assert_eq!(texts(&p), ["two", "three"]);
    assert_eq!(f.offset, std::fs::metadata(&path).unwrap().len());
    // Each envelope's cursor is the end of the line it came from.
    let two_end = (first.len() + 1 + second.len() + 1) as u64;
    assert_eq!(p.items[0].consumed, two_end);
    assert_eq!(p.items[0].envelope["k"], json!(format!("a:{}:0", first.len() + 1)));
}

#[test]
fn a_file_that_shrinks_is_read_again_from_the_start() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent-a.jsonl");
    std::fs::write(&path, format!("{}\n{}\n", line("one"), line("two"))).unwrap();
    let r = tail::FileRef { key: "a".into(), path: path.clone(), provider: Provider::Claude };
    let mut f = FileTail::new(r, 0, now_ms());
    assert_eq!(texts(&tail::process(&mut f, now_ms())), ["one", "two"]);
    std::fs::write(&path, format!("{}\n", line("new"))).unwrap();
    let p = tail::process(&mut f, now_ms());
    assert!(p.reset);
    assert_eq!(texts(&p), ["new"]);
}

#[test]
fn pages_hold_500_envelopes_and_one_huge_envelope_still_gets_a_page() {
    let item = |n: usize, len: usize| Tagged {
        envelope: json!({"ev":{"type":"text","content":"x".repeat(len)},"ts":0,"k":format!("a:0:{n}")}),
        file_key: "a".into(),
        consumed: n as u64,
    };
    let pages = tail::paginate((0..1001).map(|n| item(n, 1)).collect());
    assert_eq!(pages.iter().map(Vec::len).collect::<Vec<_>>(), [500, 500, 1]);
    let pages = tail::paginate(vec![item(0, 10), item(1, 600 * 1024), item(2, 10)]);
    assert_eq!(pages.iter().map(Vec::len).collect::<Vec<_>>(), [1, 1, 1]);
}

#[test]
fn a_cursor_offset_is_trusted_only_as_a_whole_number_within_the_file() {
    assert_eq!(tail::sanitize_offset(Some(&json!(10)), 100), 10);
    assert_eq!(tail::sanitize_offset(Some(&json!(500)), 100), 100);
    for bad in [json!(-1), json!(1.5), json!("10"), json!(1e300), Value::Null] {
        assert_eq!(tail::sanitize_offset(Some(&bad), 100), 0, "{bad}");
    }
    assert_eq!(tail::sanitize_offset(None, 100), 0);
}

/// The server-wide cap is held by slots that dropping a socket's subscriptions gives back, panics included.
#[test]
fn the_server_cap_is_given_back_when_subscriptions_are_dropped() {
    let mut held: Vec<Slot> = Vec::new();
    while let Some(s) = Slot::take(&TRANSCRIPT_SUBS) {
        held.push(s);
    }
    assert!(held.len() <= MAX_SUBS_PER_SERVER);
    assert!(Slot::take(&TRANSCRIPT_SUBS).is_none());
    let one = held.pop();
    let unwound = std::panic::catch_unwind(AssertUnwindSafe(move || {
        let _keep = one;
        panic!("socket task died");
    }));
    assert!(unwound.is_err());
    let again = Slot::take(&TRANSCRIPT_SUBS).expect("a panicking holder gave its slot back");
    drop(again);
    drop(held);
    assert_eq!(TRANSCRIPT_SUBS.load(Ordering::Acquire), 0);
}

#[test]
fn a_subscribe_with_missing_fields_is_refused_before_any_file_is_named() {
    let mut subs = Subs::default();
    let silent = json!({"type":"agent-transcript:subscribe","subId":""});
    assert_eq!(message(&mut subs, &silent).err(), Some(Vec::new()));
    let bad = json!({"type":"agent-transcript:subscribe","subId":"s1","projectName":"p","providerId":"claude","sessionId":"abcdefgh","source":{"kind":"path","path":"/etc"}});
    let frames = message(&mut subs, &bad).err().unwrap();
    assert_eq!(serde_json::from_str::<Value>(&frames[0]).unwrap(), json!({"type":"agent-transcript:error","subId":"s1","code":"bad_request"}));
}
