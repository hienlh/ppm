//! An image the API refuses stays in the transcript, and the CLI replays the whole transcript every turn, so the chat
//! can never answer again (G20). TS recognises the refusal (`isImageLimitRejection`), closes the CLI, takes images out
//! of the transcript pass by pass and runs the turn again (`stripSessionImages` and `STRIP_PASSES` in
//! `claude-agent-sdk.ts`). This is the Rust side of that: the passes, and the rewrite of one session's transcript.

use serde_json::json;
use std::path::PathBuf;

/// One strip pass, each lossier than the last: `all` takes in-range images too, `attachments` the user's own.
pub(crate) struct Pass {
    pub all: bool,
    pub attachments: bool,
    pub label: &'static str,
}

/// TS `STRIP_PASSES`. An attachment is downscaled below the cap before it is sent, so the two "oversized" passes may
/// never match one; the last takes everything. Removing an image is recoverable: a tool result can be produced again, and
/// a composer attachment keeps an uploaded copy with its path in the message.
pub(crate) static PASSES: [Pass; 3] = [
    Pass { all: false, attachments: false, label: "Removing oversized images..." },
    Pass { all: false, attachments: true, label: "Removing attached images..." },
    Pass { all: true, attachments: true, label: "Removing all images..." },
];

/// What one pass did (TS `stripSessionImages`'s answer). `failed` is a rewrite that was refused: it says nothing about
/// what the file holds, so the caller must not escalate to a lossier pass on it.
pub(crate) struct Stripped {
    pub removed: u64,
    pub bytes_freed: u64,
    pub reason: String,
    pub failed: bool,
}

impl Stripped {
    fn none(reason: impl Into<String>, failed: bool) -> Self {
        Self { removed: 0, bytes_freed: 0, reason: reason.into(), failed }
    }
}

/// The session's transcript: where its project's folder keeps it, else any project folder under Claude's config
/// directory (TS looks in each, for a chat whose folder moved).
fn transcript(cwd: &str, id: &str) -> Option<PathBuf> {
    if let Ok(path) = super::history::transcript_path(cwd, id) {
        if path.is_file() {
            return Some(path);
        }
    }
    let projects = crate::platform::claude_config_dir()?.join("projects");
    std::fs::read_dir(projects).ok()?.flatten().map(|e| e.path().join(format!("{id}.jsonl"))).find(|p| p.is_file())
}

/// Removes image payloads from the session's transcript. Called with the CLI already closed, so nothing appends while the
/// file is rewritten (`strip_file` refuses a file that changed under it). Blocking: run it on a blocking thread.
pub(crate) fn strip_session_images(cwd: &str, id: &str, pass: &Pass) -> Stripped {
    let Some(path) = transcript(cwd, id) else {
        let root_exists = crate::platform::claude_config_dir().is_some_and(|d| d.join("projects").is_dir());
        return Stripped::none(if root_exists { "transcript not found" } else { "no transcript directory" }, true);
    };
    match crate::basic::chat_misc::strip_file(&path, pass.all, pass.attachments) {
        Ok((removed, bytes_freed, _)) if removed > 0 => Stripped { removed, bytes_freed, reason: String::new(), failed: false },
        Ok(_) => Stripped::none(
            if pass.all {
                "no images left in the transcript"
            } else if pass.attachments {
                "no image measures over the dimension cap"
            } else {
                "no oversized images found"
            },
            false,
        ),
        Err(e) => Stripped::none(e.to_string(), true),
    }
}

/// What the chat says when no pass could take an image out (TS's `The API refused an image in this conversation…`).
pub(crate) fn nothing_removed_message(reason: &str) -> String {
    format!("The API refused an image in this conversation, but nothing could be removed automatically ({reason}). Open Session debug to remove images yourself, start a new session, or use /compact to summarise the history away.")
}

/// The `status_update` the chat shows while a pass runs.
pub(crate) fn status_event(pass: &Pass) -> serde_json::Value {
    json!({"type":"status_update","phase":"retrying","message":pass.label})
}

/// The same line when the CLI took the image out itself (`retry::image_removed_and_resumed`).
pub(crate) fn removed_by_cli_event() -> serde_json::Value {
    json!({"type":"status_update","phase":"retrying","message":"An image could not be processed and was removed. Answering without it..."})
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    /// A PNG header the way `dimensions` reads it: signature, IHDR length and tag, then width and height.
    fn png(w: u32, h: u32) -> String {
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R'];
        bytes.extend(w.to_be_bytes());
        bytes.extend(h.to_be_bytes());
        bytes.extend([0u8; 12]);
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    fn image(w: u32, h: u32) -> serde_json::Value {
        json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":png(w, h)}})
    }

    struct Session {
        _tmp: tempfile::TempDir,
        cwd: String,
        id: String,
        file: PathBuf,
    }

    /// A session whose transcript holds, in order: a tool result with an oversized image, a user attachment over the cap, a
    /// user attachment within it, a line that is not JSON, and the "top-level `toolUseResult`" echo that holds no payload.
    fn session(lines: Vec<String>) -> Session {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("proj");
        let base = tmp.path().join("claude");
        std::fs::create_dir_all(&folder).unwrap();
        super::super::history::set_test_claude_base(&folder, &base);
        let cwd = folder.to_string_lossy().into_owned();
        let id = uuid::Uuid::new_v4().to_string();
        let file = super::super::history::transcript_path(&cwd, &id).unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, lines.join("\n")).unwrap();
        Session { _tmp: tmp, cwd, id, file }
    }

    fn records() -> Vec<String> {
        let tool = json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[image(2500, 100)]}]},
            "toolUseResult":{"type":"image","file":{"type":"image/png"}}});
        let big_attachment = json!({"type":"user","message":{"role":"user","content":[{"type":"text","text":"look"}, image(3000, 40)]}});
        let small_attachment = json!({"type":"user","message":{"role":"user","content":[image(40, 30)]}});
        vec![tool.to_string(), big_attachment.to_string(), "not json {".into(), small_attachment.to_string(), String::new()]
    }

    #[test]
    fn the_passes_take_oversized_tool_results_first_then_attachments_then_everything() {
        let s = session(records());
        let text = std::fs::read_to_string(&s.file).unwrap();
        assert_eq!(text.matches("\"type\":\"image\"").count(), 4, "three payloads and the payload-less toolUseResult echo");
        // Pass 1: only the tool result's image over the cap. Attachments stay, and so does the echo field.
        let one = strip_session_images(&s.cwd, &s.id, &PASSES[0]);
        assert_eq!((one.removed, one.failed), (1, false));
        assert!(one.bytes_freed > 0 && one.reason.is_empty());
        let text = std::fs::read_to_string(&s.file).unwrap();
        assert!(text.contains("[image \u{b7} "), "the placeholder stands where the image was: {text}");
        assert_eq!(text.matches("\"media_type\"").count(), 2, "both attachments are still there");
        assert!(text.contains("\"toolUseResult\":{\"type\":\"image\""), "the payload-less echo is left as the CLI wrote it");
        assert!(text.contains("not json {"), "a line that does not parse is kept byte for byte");
        assert!(text.ends_with('\n'), "the final newline is reproduced");
        // The same pass again finds nothing, and says why.
        let again = strip_session_images(&s.cwd, &s.id, &PASSES[0]);
        assert_eq!((again.removed, again.failed, again.reason.as_str()), (0, false, "no oversized images found"));
        // Pass 2: the attachment over the cap goes; the small one is within it and stays.
        let two = strip_session_images(&s.cwd, &s.id, &PASSES[1]);
        assert_eq!((two.removed, two.failed), (1, false));
        assert_eq!(std::fs::read_to_string(&s.file).unwrap().matches("\"media_type\"").count(), 1);
        let none = strip_session_images(&s.cwd, &s.id, &PASSES[1]);
        assert_eq!((none.removed, none.reason.as_str()), (0, "no image measures over the dimension cap"));
        // Pass 3: everything.
        let three = strip_session_images(&s.cwd, &s.id, &PASSES[2]);
        assert_eq!((three.removed, three.failed), (1, false));
        assert_eq!(std::fs::read_to_string(&s.file).unwrap().matches("\"media_type\"").count(), 0);
        let empty = strip_session_images(&s.cwd, &s.id, &PASSES[2]);
        assert_eq!((empty.removed, empty.failed, empty.reason.as_str()), (0, false, "no images left in the transcript"));
    }

    #[test]
    fn a_transcript_with_no_payload_is_never_rewritten() {
        let s = session(vec![json!({"type":"assistant","message":{"content":[{"type":"text","text":"hi"}]}}).to_string()]);
        let before = std::fs::metadata(&s.file).unwrap().modified().unwrap();
        for pass in PASSES.iter() {
            assert_eq!(strip_session_images(&s.cwd, &s.id, pass).removed, 0);
        }
        assert_eq!(std::fs::metadata(&s.file).unwrap().modified().unwrap(), before);
    }

    #[test]
    fn a_missing_transcript_is_a_failure_not_an_empty_result() {
        let s = session(records());
        std::fs::remove_file(&s.file).unwrap();
        let out = strip_session_images(&s.cwd, &s.id, &PASSES[0]);
        assert!(out.failed && out.removed == 0 && !out.reason.is_empty(), "{}", out.reason);
    }

    #[test]
    fn the_give_up_message_names_the_reason_and_the_ways_out() {
        let m = nothing_removed_message("transcript not found");
        assert!(m.starts_with("The API refused an image in this conversation, but nothing could be removed automatically (transcript not found)."), "{m}");
        assert!(m.contains("Open Session debug") && m.contains("/compact"), "{m}");
        assert_eq!(PASSES.iter().map(|p| p.label).collect::<Vec<_>>(), ["Removing oversized images...", "Removing attached images...", "Removing all images..."]);
    }
}
