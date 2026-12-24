use super::*;
use std::io::{Seek, SeekFrom, Write};

const SESSION: &str = "a1000000-0000-4000-8000-000000000001";

/// A transcript written a record at a time, keeping each record's offset and the parent chain.
struct Transcript {
    file: File,
    offsets: HashMap<String, u64>,
    last: Option<String>,
    n: usize,
}

impl Transcript {
    fn new(file: File) -> Self {
        Transcript { file, offsets: HashMap::new(), last: None, n: 0 }
    }
    fn uuid(&mut self) -> String {
        self.n += 1;
        format!("b0000000-0000-4000-8000-{:012}", self.n)
    }
    fn at(&mut self) -> u64 {
        self.file.stream_position().unwrap()
    }
    fn put(&mut self, record: Value) -> String {
        let uuid = record["uuid"].as_str().unwrap_or("").to_string();
        let at = self.at();
        self.offsets.insert(uuid.clone(), at);
        writeln!(self.file, "{record}").unwrap();
        uuid
    }
    fn rec(&mut self, kind: &str, mut extra: Value) -> String {
        let uuid = extra["uuid"].as_str().map(str::to_owned).unwrap_or_else(|| self.uuid());
        let parent = if extra.get("parentUuid").is_some() { extra["parentUuid"].clone() } else { json!(self.last) };
        let n = self.n;
        let base = json!({"type": kind, "uuid": uuid, "parentUuid": parent, "sessionId": SESSION, "isSidechain": false, "timestamp": format!("2026-11-01T08:{:02}:{:02}.000Z", (n / 60) % 60, n % 60)});
        // `type` first and the record's own fields next, as Claude Code writes them: the SDK looks for
        // the boundary marker only in a line's first 256 bytes.
        let mut record = serde_json::Map::new();
        record.insert("type".into(), json!(kind));
        record.insert("parentUuid".into(), parent);
        for (k, v) in extra.as_object_mut().unwrap().iter() {
            if k != "parentUuid" {
                record.insert(k.clone(), v.clone());
            }
        }
        for (k, v) in base.as_object().unwrap() {
            record.entry(k.clone()).or_insert_with(|| v.clone());
        }
        record.insert("uuid".into(), json!(uuid));
        self.put(Value::Object(record));
        self.last = Some(uuid.clone());
        uuid
    }
    fn prompt(&mut self, text: &str) -> String {
        let id = self.uuid();
        self.rec("user", json!({"message": {"role": "user", "content": text}, "promptId": id}))
    }
    fn reply(&mut self, id: &str, blocks: Value) -> String {
        self.rec("assistant", json!({"message": {"id": id, "role": "assistant", "content": blocks}}))
    }
    fn result(&mut self, tool: &str, content: &str, extra: Value) -> String {
        let mut e = json!({"message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": tool, "content": content}]}});
        for (k, v) in extra.as_object().unwrap() {
            e[k] = v.clone();
        }
        self.rec("user", e)
    }
    /// Turns with a `pad`-byte tool output each until the file reaches `target` bytes.
    fn history(&mut self, target: u64, label: &str, pad: usize) {
        let output = "x".repeat(pad);
        let mut n = 0;
        while self.at() < target {
            n += 1;
            self.prompt(&format!("{label} question {n}"));
            self.reply(&format!("msg_{label}_{n}a"), json!([{"type": "tool_use", "id": format!("toolu_{label}_{n}"), "name": "Bash", "input": {}}]));
            self.result(&format!("toolu_{label}_{n}"), &output, json!({}));
            self.reply(&format!("msg_{label}_{n}b"), json!([{"type": "text", "text": format!("{label} answer {n}")}]));
        }
    }
    fn boundary(&mut self, meta: Value) -> String {
        let last = self.last.clone();
        let mut m = json!({"trigger": "auto", "preTokens": 1000});
        for (k, v) in meta.as_object().unwrap() {
            m[k] = v.clone();
        }
        self.rec("system", json!({"parentUuid": null, "logicalParentUuid": last, "subtype": "compact_boundary", "content": "Conversation compacted", "compactMetadata": m}))
    }
    fn summary(&mut self, boundary: &str, uuid: Option<String>) -> String {
        let mut e = json!({"parentUuid": boundary, "isCompactSummary": true, "message": {"role": "user", "content": "Summary."}});
        if let Some(u) = uuid {
            e["uuid"] = json!(u);
        }
        self.rec("user", e)
    }
    fn size(&mut self) -> u64 {
        self.file.flush().unwrap();
        self.file.metadata().unwrap().len()
    }
}

fn transcript() -> (tempfile::NamedTempFile, Transcript) {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let file = tmp.reopen().unwrap();
    (tmp, Transcript::new(file))
}

fn uuids(messages: &[Value]) -> Vec<String> {
    messages.iter().map(|m| m["uuid"].as_str().unwrap_or("").to_string()).collect()
}

#[test]
fn segment_read_start_is_the_newest_boundary_that_preserves_nothing() {
    let (tmp, mut t) = transcript();
    t.history(2 << 20, "a", 64 * 1024);
    let first = t.boundary(json!({}));
    t.summary(&first, None);
    t.history(4 << 20, "b", 64 * 1024);
    let newest = t.boundary(json!({}));
    t.summary(&newest, None);
    t.history(6 << 20, "c", 64 * 1024);
    let size = t.size();
    let file = File::open(tmp.path()).unwrap();
    assert_eq!(segment_read_start(&file, size).unwrap(), t.offsets[&newest]);
}

#[test]
fn segment_read_start_reaches_back_to_the_earliest_preserved_record() {
    let (tmp, mut t) = transcript();
    t.history(3 << 20, "a", 64 * 1024);
    let head = t.prompt("kept question");
    let call = t.reply("msg_kept", json!([{"type": "tool_use", "id": "toolu_kept", "name": "Read", "input": {}}]));
    let tail = t.result("toolu_kept", "kept output", json!({}));
    t.history(5 << 20, "b", 64 * 1024);
    let anchor = t.uuid();
    let b = t.boundary(json!({"preservedMessages": {"anchorUuid": anchor, "uuids": [call, head, tail]}}));
    t.summary(&b, Some(anchor));
    t.history(6 << 20, "c", 64 * 1024);
    let size = t.size();
    let file = File::open(tmp.path()).unwrap();
    assert_eq!(segment_read_start(&file, size).unwrap(), t.offsets[&head]);
}

#[test]
fn segment_read_start_gives_up_when_a_preserved_record_is_missing() {
    let (tmp, mut t) = transcript();
    t.history(3 << 20, "a", 64 * 1024);
    let anchor = t.uuid();
    let b = t.boundary(json!({"preservedMessages": {"anchorUuid": anchor, "uuids": ["deadbeef-0000-4000-8000-000000000000"]}}));
    t.summary(&b, Some(anchor));
    t.history(6 << 20, "c", 64 * 1024);
    let size = t.size();
    let file = File::open(tmp.path()).unwrap();
    assert_eq!(segment_read_start(&file, size).unwrap(), 0);
    let (tmp2, mut none) = transcript();
    none.history(6 << 20, "z", 64 * 1024);
    let size = none.size();
    assert_eq!(segment_read_start(&File::open(tmp2.path()).unwrap(), size).unwrap(), 0, "no boundary at all");
}

#[test]
fn segment_read_start_finds_a_boundary_cut_by_a_read() {
    // A tool output sized so the boundary line straddles the 1 MiB read that walks back from the end.
    let (tmp, mut t) = transcript();
    t.history(2 << 20, "a", 64 * 1024);
    let b = t.boundary(json!({}));
    t.summary(&b, None);
    let boundary_at = t.offsets[&b];
    let boundary_end = boundary_at + 100;
    assert!(t.offsets[&t.last.clone().unwrap()] > boundary_end, "the boundary line is longer than 100 bytes");
    // One last line that ends the file exactly a read's length after the boundary's 100th byte.
    let line_len = boundary_end + CHUNK as u64 - t.size();
    let pad = "y".repeat(line_len as usize - "{\"type\":\"user\",\"pad\":\"\"}\n".len());
    writeln!(t.file, "{}", json!({"type": "user", "pad": pad})).unwrap();
    let size = t.size();
    assert_eq!(size - CHUNK as u64, boundary_end, "the last read starts inside the boundary line");
    assert_eq!(segment_read_start(&File::open(tmp.path()).unwrap(), size).unwrap(), boundary_at);
}

#[test]
fn precompact_skip_takes_the_newest_boundary_that_preserves_nothing() {
    let (tmp, mut t) = transcript();
    t.history(2 << 20, "a", 64 * 1024);
    let reset = t.boundary(json!({}));
    t.summary(&reset, None);
    t.history(4 << 20, "b", 64 * 1024);
    let anchor = t.uuid();
    let keep = t.boundary(json!({"preservedMessages": {"anchorUuid": anchor, "uuids": ["deadbeef-0000-4000-8000-000000000000"]}}));
    t.summary(&keep, Some(anchor));
    // A record quoting the marker past its first 256 bytes is not a boundary candidate.
    let quoted = format!("{} \"compact_boundary\"", "q".repeat(400));
    t.prompt(&quoted);
    t.history(6 << 20, "c", 64 * 1024);
    let size = t.size();
    let file = File::open(tmp.path()).unwrap();
    assert_eq!(precompact_skip_start(&file, size).unwrap(), t.offsets[&reset]);
}

#[test]
fn precompact_skip_reads_a_cut_boundary_only_by_its_system_prefix_and_never_the_unfinished_last_line() {
    // The boundary line starts 100 bytes before the 1 MiB read ends: its head (`carry`) is 100 bytes
    // and starts `{"type":"system"`, so it is joined and tested.
    let mut f = tempfile::tempfile().unwrap();
    let line = |v: Value| format!("{v}\n");
    let boundary = json!({"type": "system", "subtype": "compact_boundary", "uuid": "c0000000-0000-4000-8000-000000000001", "parentUuid": null, "compactMetadata": {}});
    let filler_len = CHUNK - 100;
    let filler = line(json!({"type": "user", "pad": "f".repeat(filler_len - 25)}));
    assert_eq!(filler.len(), filler_len);
    f.write_all(filler.as_bytes()).unwrap();
    f.write_all(line(boundary.clone()).as_bytes()).unwrap();
    f.write_all(line(json!({"type": "user", "pad": "g".repeat(4096)})).as_bytes()).unwrap();
    let size = f.metadata().unwrap().len();
    assert_eq!(precompact_skip_start(&f, size).unwrap(), filler_len as u64);
    // The same boundary written with its keys in another order (`{"subtype"…`) is skipped when cut.
    let mut g = tempfile::tempfile().unwrap();
    g.write_all(filler.as_bytes()).unwrap();
    // Longer than the 100 bytes left in the first read, so it is cut.
    g.write_all(b"{\"subtype\":\"compact_boundary\",\"type\":\"system\",\"uuid\":\"c1000000-0000-4000-8000-000000000002\",\"parentUuid\":null,\"compactMetadata\":{}}\n").unwrap();
    g.write_all(line(json!({"type": "user", "pad": "g".repeat(4096)})).as_bytes()).unwrap();
    let size = g.metadata().unwrap().len();
    assert_eq!(precompact_skip_start(&g, size).unwrap(), 0);
    // A boundary that is the last line with no newline is never tested.
    let mut h = tempfile::tempfile().unwrap();
    h.write_all(line(json!({"type": "user", "pad": "g".repeat(4096)})).as_bytes()).unwrap();
    h.write_all(boundary.to_string().as_bytes()).unwrap();
    let size = h.metadata().unwrap().len();
    assert_eq!(precompact_skip_start(&h, size).unwrap(), 0);
}

#[test]
fn read_session_messages_relinks_what_a_compaction_preserves_and_reads_only_from_it() {
    let (tmp, mut t) = transcript();
    t.history(6 << 20, "a", 64 * 1024);
    let head = t.prompt("kept question");
    let tail = t.reply("msg_kept", json!([{"type": "text", "text": "kept answer"}]));
    let anchor = t.uuid();
    let b = t.boundary(json!({"preservedSegment": {"headUuid": head, "anchorUuid": anchor, "tailUuid": tail}}));
    let summary = t.summary(&b, Some(anchor));
    let after = t.prompt("after question");
    let answer = t.reply("msg_after", json!([{"type": "text", "text": "after answer"}]));
    let size = t.size();
    let file = File::open(tmp.path()).unwrap();
    let (messages, from) = read_session_messages(&file, size, SESSION).unwrap();
    assert_eq!(from, t.offsets[&head]);
    // The summary first, then what it preserves hung beneath it, then what followed.
    assert_eq!(uuids(&messages), vec![summary, head, tail, after, answer]);
    assert!(read_session_messages(&file, size, "not-a-uuid").unwrap().0.is_empty());
}

#[test]
fn read_session_messages_skips_to_the_boundary_the_sdk_finds_itself() {
    // The newest compaction names a record that is not there, so the tail read cannot bound the
    // read; the SDK then starts at the older compaction that preserves nothing.
    let (tmp, mut t) = transcript();
    t.history(3 << 20, "a", 64 * 1024);
    let reset = t.boundary(json!({}));
    let first_summary = t.summary(&reset, None);
    t.history(6 << 20, "b", 64 * 1024);
    let anchor = t.uuid();
    let b = t.boundary(json!({"preservedMessages": {"anchorUuid": anchor, "uuids": ["deadbeef-0000-4000-8000-000000000000"]}}));
    let summary = t.summary(&b, Some(anchor));
    let last = t.prompt("last question");
    let size = t.size();
    let file = File::open(tmp.path()).unwrap();
    let (messages, from) = read_session_messages(&file, size, SESSION).unwrap();
    assert_eq!(from, 0, "the tail read found no bound");
    let ids = uuids(&messages);
    assert!(!ids.iter().any(|u| t.offsets[u] < t.offsets[&reset]), "nothing before the reset boundary");
    assert!(!ids.contains(&first_summary), "the walk stops at the newest compaction");
    assert_eq!(ids.first(), Some(&summary));
    assert_eq!(ids.last(), Some(&last));
}

#[test]
fn read_session_messages_puts_back_parallel_calls_and_delivers_a_queued_command() {
    let (tmp, mut t) = transcript();
    t.prompt("search both");
    let a1 = t.reply("msg_par", json!([{"type": "tool_use", "id": "toolu_x", "name": "Grep", "input": {}}]));
    let a2 = t.reply("msg_par", json!([{"type": "tool_use", "id": "toolu_y", "name": "Grep", "input": {}}]));
    let r1 = t.result("toolu_x", "first", json!({"sourceToolAssistantUUID": a1}));
    // The second result hangs off the second call: a branch the parent walk does not take.
    let r2 = t.result("toolu_y", "second", json!({"parentUuid": a2, "sourceToolAssistantUUID": a2}));
    t.last = Some(r1.clone());
    t.reply("msg_after", json!([{"type": "text", "text": "both searched"}]));
    let queued = t.rec("attachment", json!({"attachment": {"type": "queued_command", "prompt": "typed while busy", "commandMode": "prompt"}}));
    t.reply("msg_queued", json!([{"type": "text", "text": "answering the queued one"}]));
    let size = t.size();
    let file = File::open(tmp.path()).unwrap();
    let (messages, _) = read_session_messages(&file, size, SESSION).unwrap();
    let ids = uuids(&messages);
    for u in [&a1, &a2, &r1, &r2] {
        assert!(ids.contains(u), "{u} missing from {ids:?}");
    }
    let prompt = messages.iter().find(|m| m["uuid"] == json!(queued)).expect("the queued command is listed");
    assert_eq!(prompt["type"], "user");
    assert_eq!(prompt["message"]["content"], "typed while busy");
}

#[test]
fn a_cross_session_message_reaches_the_history_with_its_sender_whether_the_chat_was_idle_or_busy() {
    let (tmp, mut t) = transcript();
    let block = |body: &str| format!("<cross-session-message from=\"uds:/x\" from-name=\"work-a8\">\n{body}\n</cross-session-message>");
    let origin = |body: &str| json!({"kind": "peer", "name": "work-a8", "body": body});
    t.prompt("start");
    let queued = t.rec("attachment", json!({"attachment": {"type": "queued_command", "prompt": block("while busy"), "commandMode": "prompt", "isMeta": true, "origin": origin("while busy")}}));
    t.reply("msg_busy", json!([{"type": "text", "text": "noted"}]));
    let idle = t.rec("user", json!({"isMeta": true, "origin": origin("while idle"), "message": {"role": "user", "content": format!("Another Claude session sent a message:\n{}\n\nNote.", block("while idle"))}}));
    t.reply("msg_idle", json!([{"type": "text", "text": "read"}]));
    let file = File::open(tmp.path()).unwrap();
    let (messages, _) = read_session_messages(&file, t.size(), SESSION).unwrap();
    for (uuid, text) in [(&queued, "while busy"), (&idle, "while idle")] {
        let record = messages.iter().find(|m| m["uuid"] == json!(uuid)).expect("listed");
        let msg = crate::basic::jsonl_parse::parse_sdk_message(record).to_value();
        assert_eq!(msg["peer"], json!({"name": "work-a8", "text": text}));
        assert_eq!(msg["notPrompt"], true);
    }
}

#[test]
fn a_two_gib_transcript_is_read_from_its_tail_in_bounded_memory() {
    // Sparse: two GiB of hole, then a compacted conversation. Only the tail is ever read.
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let mut file = tmp.reopen().unwrap();
    file.set_len(2 << 30).unwrap();
    file.seek(SeekFrom::End(0)).unwrap();
    writeln!(file).unwrap();
    let mut t = Transcript::new(file);
    t.history((2 << 30) + (2 << 20), "a", 64 * 1024);
    let b = t.boundary(json!({}));
    let summary = t.summary(&b, None);
    t.history((2 << 30) + (4 << 20), "b", 64 * 1024);
    let last = t.prompt("last question");
    let size = t.size();
    let file = File::open(tmp.path()).unwrap();
    let ((messages, from), bytes) = crate::test_alloc::allocated_bytes(|| read_session_messages(&file, size, SESSION).unwrap());
    assert_eq!(from, t.offsets[&b]);
    assert_eq!(messages.first().map(|m| m["uuid"].clone()), Some(json!(summary)));
    assert_eq!(messages.last().map(|m| m["uuid"].clone()), Some(json!(last)));
    // The answer itself is ~2 MiB of tool output, held a few times over while it is shaped.
    assert!(bytes < 64 << 20, "allocated {bytes} bytes for a {size}-byte transcript");
    let (found, bytes) = crate::test_alloc::allocated_bytes(|| compactions_from(&file, from));
    assert_eq!(found.len(), 1);
    assert!(bytes < 32 << 20, "the compaction scan allocated {bytes} bytes");
}

/// ppm/206, the rows of CLI 2.1.354: an image it removed before it answered is not history, one refused for good is.
#[test]
fn the_row_of_an_image_the_cli_removed_is_not_history() {
    let read = |stop: &str| {
        let (tmp, mut t) = transcript();
        t.prompt("look");
        t.rec("assistant", json!({"apiError": "media_removed", "error": "invalid_request", "isApiErrorMessage": true,
            "message": {"id": "m0", "model": "<synthetic>", "role": "assistant", "stop_reason": stop, "content": [{"type": "text", "text": "API Error: an image was removed."}]}}));
        t.reply("m1", json!([{"type": "text", "text": "the answer"}]));
        let size = t.size();
        read_session_messages(&File::open(tmp.path()).unwrap(), size, SESSION).unwrap().0.len()
    };
    assert_eq!((read("tool_use"), read("stop_sequence")), (2, 3));
}
