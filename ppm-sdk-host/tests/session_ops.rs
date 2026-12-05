//! Step 2 (docs/design/sdk-host.md §6): `session.messages`, `session.list`, `session.info` through the real host and
//! the pinned SDK, over transcripts written here.
#![cfg(unix)]

mod common;

use common::{config, ready};
use ppm_sdk_host::SdkHost;
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const CWD: &str = "/tmp/sdk-host-step2-project";

struct Transcript {
    sid: String,
    lines: Vec<Value>,
    last: Option<String>,
    n: usize,
}

impl Transcript {
    fn new(sid: &str) -> Self {
        Self { sid: sid.into(), lines: Vec::new(), last: None, n: 0 }
    }

    fn uuid(&mut self) -> String {
        self.n += 1;
        format!("00000000-0000-4000-8000-{:012x}", self.n)
    }

    fn base(&self, kind: &str, uuid: &str) -> Value {
        json!({"parentUuid": self.last, "isSidechain": false, "userType": "external", "cwd": CWD, "sessionId": self.sid,
               "version": "2.1.300", "gitBranch": "main", "type": kind, "uuid": uuid, "timestamp": "2026-12-05T00:00:00.000Z"})
    }

    /// One user prompt and its answer; `pad` bytes of text in the answer.
    fn turn(&mut self, text: &str, pad: usize) -> &mut Self {
        let u = self.uuid();
        let mut user = self.base("user", &u);
        user["message"] = json!({"role": "user", "content": text});
        self.lines.push(user);
        self.last = Some(u);
        let a = self.uuid();
        let mut asst = self.base("assistant", &a);
        asst["message"] = json!({"id": format!("msg_{a}"), "type": "message", "role": "assistant", "model": "claude-x",
            "content": [{"type": "text", "text": format!("answer to {text} {}", "x".repeat(pad))}],
            "stop_reason": "end_turn", "stop_sequence": null, "usage": {"input_tokens": 1, "output_tokens": 1}});
        self.lines.push(asst);
        self.last = Some(a);
        self
    }

    /// A compaction that preserves nothing, followed by its summary prompt.
    fn compact(&mut self) -> &mut Self {
        let b = self.uuid();
        // As Claude Code writes it: the marker near the line's start (the SDK only looks within its first 256 bytes).
        let mut boundary = json!({"parentUuid": null, "logicalParentUuid": self.last, "isSidechain": false,
            "type": "system", "subtype": "compact_boundary", "content": "Conversation compacted", "level": "info",
            "compactMetadata": {"trigger": "auto", "preTokens": 1000, "postTokens": 10}});
        for (k, v) in self.base("system", &b).as_object().unwrap() {
            if boundary.get(k).is_none() {
                boundary[k] = v.clone();
            }
        }
        self.lines.push(boundary);
        self.last = Some(b);
        let s = self.uuid();
        let mut summary = self.base("user", &s);
        summary["isCompactSummary"] = json!(true);
        summary["message"] = json!({"role": "user", "content": "This session is being continued from a previous conversation."});
        self.lines.push(summary);
        self.last = Some(s);
        self
    }

    fn record(&mut self, v: Value) -> &mut Self {
        self.lines.push(v);
        self
    }

    fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for line in &self.lines {
            serde_json::to_writer(&mut out, line).unwrap();
            out.push(b'\n');
        }
        out
    }
}

/// `<claude>/projects/<encoded project>/` as the SDK looks for it.
fn project_dir(claude: &Path) -> PathBuf {
    let encoded: String = CWD.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    claude.join("projects").join(encoded)
}

async fn host_with_claude(home: &Path, claude: &Path) -> SdkHost {
    let (mut config, _logs) = config(home);
    config.extra_env.push(("CLAUDE_CONFIG_DIR".into(), claude.into()));
    let host = SdkHost::start(config);
    ready(&host, 1).await;
    host
}

fn sid(n: u32) -> String {
    format!("5d1d0000-0000-4000-8000-{n:012x}")
}

async fn messages(host: &SdkHost, sid: &str, path: &Path) -> Value {
    host.request("session.messages", json!({"sessionId": sid, "path": path})).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn messages_small_bounded_and_never_compacted_over_64_mib() {
    std::fs::create_dir_all(CWD).unwrap();
    let home = tempfile::tempdir().unwrap();
    let claude = tempfile::tempdir().unwrap();
    let dir = project_dir(claude.path());
    std::fs::create_dir_all(&dir).unwrap();

    // Small: the SDK reads the file itself; the whole chain comes back.
    let mut small = Transcript::new(&sid(1));
    for i in 0..10 {
        small.turn(&format!("q{i}"), 10);
    }
    let small_path = dir.join(format!("{}.jsonl", sid(1)));
    std::fs::write(&small_path, small.bytes()).unwrap();

    // Over 5 MB with a compaction: only the range from the boundary is read.
    let mut bounded = Transcript::new(&sid(2));
    for i in 0..60 {
        bounded.turn(&format!("old{i}"), 100_000);
    }
    bounded.compact();
    for i in 0..5 {
        bounded.turn(&format!("new{i}"), 10);
    }
    let bounded_path = dir.join(format!("{}.jsonl", sid(2)));
    let bounded_bytes = bounded.bytes();
    assert!(bounded_bytes.len() > 5 * 1024 * 1024);
    std::fs::write(&bounded_path, &bounded_bytes).unwrap();

    // Over 64 MiB and never compacted: read whole.
    let mut whole = Transcript::new(&sid(3));
    for i in 0..1100 {
        whole.turn(&format!("w{i}"), 64 * 1024);
    }
    let whole_path = dir.join(format!("{}.jsonl", sid(3)));
    let whole_bytes = whole.bytes();
    assert!(whole_bytes.len() > 64 * 1024 * 1024, "{}", whole_bytes.len());
    std::fs::write(&whole_path, &whole_bytes).unwrap();
    drop(whole_bytes);

    let host = host_with_claude(home.path(), claude.path()).await;

    let got = messages(&host, &sid(1), &small_path).await;
    assert_eq!(got["tailStart"], 0);
    assert_eq!(got["messages"].as_array().unwrap().len(), 20);
    assert_eq!(got["messages"][0]["message"]["content"], "q0");

    let got = messages(&host, &sid(2), &bounded_path).await;
    let start = got["tailStart"].as_u64().unwrap() as usize;
    assert!(start > 0, "{}", got["tailStart"]);
    assert!(bounded_bytes[start..].starts_with(br#"{"parentUuid":null"#), "the range starts at the boundary line");
    let texts: Vec<String> = got["messages"].as_array().unwrap().iter().map(|m| m["message"]["content"].to_string()).collect();
    assert!(texts.iter().all(|t| !t.contains("old")), "{texts:?}");
    assert!(texts.iter().any(|t| t.contains("new4")), "{texts:?}");

    let got = messages(&host, &sid(3), &whole_path).await;
    assert_eq!(got["tailStart"], 0);
    let all = got["messages"].as_array().unwrap();
    assert_eq!(all.len(), 2200);
    assert_eq!(all[0]["message"]["content"], "w0");
    assert_eq!(all[2198]["message"]["content"], "w1099");

    // A missing transcript is an empty chat, never an error (TS: size 0, the SDK finds nothing).
    let got = messages(&host, &sid(9), &dir.join(format!("{}.jsonl", sid(9)))).await;
    assert_eq!(got["messages"], json!([]));
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_transcript_replaced_by_rename_during_reads_never_gives_an_error_or_less_history() {
    std::fs::create_dir_all(CWD).unwrap();
    let home = tempfile::tempdir().unwrap();
    let claude = tempfile::tempdir().unwrap();
    let dir = project_dir(claude.path());
    std::fs::create_dir_all(&dir).unwrap();
    let id = sid(4);
    // Big enough for the one-descriptor tail read (over 5 MB, with a boundary), so a rename can land between its
    // size check, its backward scan and its record read.
    let mut t = Transcript::new(&id);
    for i in 0..60 {
        t.turn(&format!("old{i}"), 100_000);
    }
    t.compact();
    for i in 0..30 {
        t.turn(&format!("secret-{i:04}"), 2_000);
    }
    let path = dir.join(format!("{id}.jsonl"));
    let original = t.bytes();
    std::fs::write(&path, &original).unwrap();
    // The redactor's rewrite: the same records with a value masked (same length here), written aside and renamed in.
    let redacted = String::from_utf8(original.clone()).unwrap().replace("secret-", "******-").into_bytes();

    let host = host_with_claude(home.path(), claude.path()).await;
    let expected = messages(&host, &id, &path).await["messages"].as_array().unwrap().len();
    assert!(expected > 30);

    let stop = Arc::new(AtomicBool::new(false));
    let swapper = {
        let (stop, path) = (stop.clone(), path.clone());
        std::thread::spawn(move || {
            let mut swaps = 0u32;
            while !stop.load(Ordering::Relaxed) {
                let body = if swaps % 2 == 0 { &redacted } else { &original };
                let aside = path.with_extension(format!("jsonl.tmp{swaps}"));
                let mut f = std::fs::File::create(&aside).unwrap();
                f.write_all(body).unwrap();
                f.sync_data().ok();
                std::fs::rename(&aside, &path).unwrap();
                swaps += 1;
                std::thread::sleep(Duration::from_millis(2));
            }
            swaps
        })
    };
    for round in 0..60 {
        let got = host.request("session.messages", json!({"sessionId": id, "path": path})).await;
        let got = got.unwrap_or_else(|e| panic!("round {round}: {e}"));
        assert_eq!(got["messages"].as_array().unwrap().len(), expected, "round {round}");
        assert!(got["tailStart"].as_u64().unwrap() > 0);
    }
    stop.store(true, Ordering::Relaxed);
    let swaps = swapper.join().unwrap();
    assert!(swaps > 20, "only {swaps} renames happened during the reads");
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_and_info_are_the_sdk_s_with_ts_arguments() {
    std::fs::create_dir_all(CWD).unwrap();
    let home = tempfile::tempdir().unwrap();
    let claude = tempfile::tempdir().unwrap();
    let dir = project_dir(claude.path());
    std::fs::create_dir_all(&dir).unwrap();
    let mut plain = Transcript::new(&sid(5));
    plain.turn("first prompt here", 1).turn("second", 1);
    let mut named = Transcript::new(&sid(6));
    named.turn("unnamed prompt", 1).record(json!({"type": "custom-title", "customTitle": "My name", "sessionId": sid(6)}));
    let mut titled = Transcript::new(&sid(7));
    titled.turn("prompt", 1).record(json!({"type": "ai-title", "aiTitle": "AI title", "sessionId": sid(7)}));
    for t in [&plain, &named, &titled] {
        std::fs::write(dir.join(format!("{}.jsonl", t.sid)), t.bytes()).unwrap();
    }
    let host = host_with_claude(home.path(), claude.path()).await;

    let listed = host.request("session.list", json!({"dir": CWD, "limit": 200, "offset": 0})).await.unwrap();
    let mut by_id: Vec<(String, Value)> = listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (s["sessionId"].as_str().unwrap().to_owned(), s.clone()))
        .collect();
    by_id.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(by_id.len(), 3, "{listed}");
    assert_eq!(by_id[0].1["summary"], "first prompt here");
    assert_eq!(by_id[1].1["customTitle"], "My name");
    assert_eq!(by_id[2].1["summary"], "AI title");
    assert!(by_id[0].1["lastModified"].as_f64().unwrap() > 0.0);

    let page = host.request("session.list", json!({"dir": CWD, "limit": 2, "offset": 2})).await.unwrap();
    assert_eq!(page["sessions"].as_array().unwrap().len(), 1);

    let info = host.request("session.info", json!({"sessionId": sid(6), "dir": CWD})).await.unwrap();
    assert_eq!(info["info"]["customTitle"], "My name");
    let none = host.request("session.info", json!({"sessionId": sid(8), "dir": CWD})).await.unwrap();
    assert_eq!(none["info"], Value::Null);
    // No `dir`: the SDK searches every project folder, as TS's calls without one do.
    let anywhere = host.request("session.info", json!({"sessionId": sid(7)})).await.unwrap();
    assert_eq!(anywhere["info"]["summary"], "AI title");
    host.shutdown().await;
}

fn texts(answer: &Value) -> Vec<String> {
    answer["messages"].as_array().unwrap().iter().map(|m| m["message"]["content"].to_string()).collect()
}

/// The uuid of the first record whose content mentions `needle`.
fn uuid_of(t: &Transcript, needle: &str) -> String {
    t.lines.iter().find(|l| l["message"]["content"].to_string().contains(needle)).unwrap()["uuid"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fork_is_the_sdk_s_across_a_compaction_and_refuses_an_unknown_message() {
    std::fs::create_dir_all(CWD).unwrap();
    let home = tempfile::tempdir().unwrap();
    let claude = tempfile::tempdir().unwrap();
    let dir = project_dir(claude.path());
    std::fs::create_dir_all(&dir).unwrap();
    let id = sid(10);
    let mut t = Transcript::new(&id);
    for i in 0..4 {
        t.turn(&format!("old{i}"), 10);
    }
    t.compact();
    for i in 0..4 {
        t.turn(&format!("new{i}"), 10);
    }
    let source = dir.join(format!("{id}.jsonl"));
    std::fs::write(&source, t.bytes()).unwrap();
    let host = host_with_claude(home.path(), claude.path()).await;

    // Up to the answer to `new1`, named as TS names it (the inherited title), in the project's folder (`dir`).
    let at = uuid_of(&t, "answer to new1");
    let forked = host
        .request("session.fork", json!({"sessionId": id, "upToMessageId": at, "title": "Kept title", "dir": CWD}))
        .await
        .unwrap();
    let fork_id = forked["sessionId"].as_str().unwrap().to_owned();
    assert_ne!(fork_id, id);
    let fork_path = dir.join(format!("{fork_id}.jsonl"));
    assert!(fork_path.is_file(), "the SDK writes the fork beside its source");
    // The fork reads as the source does up to the cut: from the compaction on, nothing after `new1`.
    let source_texts = texts(&messages(&host, &id, &source).await);
    let fork_texts = texts(&messages(&host, &fork_id, &fork_path).await);
    let cut = source_texts.iter().position(|t| t.contains("answer to new1")).unwrap();
    assert_eq!(fork_texts, source_texts[..=cut].to_vec());
    assert!(fork_texts.iter().all(|t| !t.contains("old")), "{fork_texts:?}");
    let info = host.request("session.info", json!({"sessionId": fork_id, "dir": CWD})).await.unwrap();
    assert_eq!(info["info"]["customTitle"], "Kept title");

    // A message the source does not hold: the SDK's own refusal, no file written.
    let before = std::fs::read_dir(&dir).unwrap().count();
    match host.request("session.fork", json!({"sessionId": id, "upToMessageId": sid(99), "dir": CWD})).await {
        Err(ppm_sdk_host::HostError::Op { code, message }) => {
            assert_eq!(code, "error");
            assert!(!message.is_empty());
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), before);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rename_writes_the_title_and_a_chat_with_no_transcript_is_the_sdk_s_error() {
    std::fs::create_dir_all(CWD).unwrap();
    let home = tempfile::tempdir().unwrap();
    let claude = tempfile::tempdir().unwrap();
    let dir = project_dir(claude.path());
    std::fs::create_dir_all(&dir).unwrap();
    let mut t = Transcript::new(&sid(11));
    t.turn("first prompt", 1);
    std::fs::write(dir.join(format!("{}.jsonl", sid(11))), t.bytes()).unwrap();
    let host = host_with_claude(home.path(), claude.path()).await;

    host.request("session.rename", json!({"sessionId": sid(11), "title": "Renamed", "dir": CWD})).await.unwrap();
    let info = host.request("session.info", json!({"sessionId": sid(11), "dir": CWD})).await.unwrap();
    assert_eq!(info["info"]["customTitle"], "Renamed");

    // No transcript yet (TS: `ppm chat rename` of such a chat fails): the SDK's message, nothing created.
    match host.request("session.rename", json!({"sessionId": sid(12), "title": "X", "dir": CWD})).await {
        Err(ppm_sdk_host::HostError::Op { code, message }) => {
            assert_eq!(code, "error");
            assert!(message.contains(&sid(12)), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert!(!dir.join(format!("{}.jsonl", sid(12))).exists());
    host.shutdown().await;
}
