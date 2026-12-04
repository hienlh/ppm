use super::{group, valid};
use crate::{api, chat::history, Server};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde_json::json;
use std::{collections::HashMap, path::PathBuf};

fn missing() -> api::Failure {
    api::Failure(StatusCode::NOT_FOUND, "Transcript not found".into())
}

/// `parseJsonlTranscript(path)` and `parseTranscriptConfig(path)`: the whole transcript, read as it
/// is parsed, so no size refuses it. None when there is no file.
fn transcript(s: &Server, path: &std::path::Path) -> Result<Option<serde_json::Value>, api::Failure> {
    let file = match crate::platform::open_regular_nofollow(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(api::bad(e.to_string())),
    };
    let meta = file.metadata().map_err(|e| api::bad(e.to_string()))?;
    if !meta.is_file() || s.protected.refuses(&meta).map_err(|e| api::bad(e.to_string()))? {
        return Err(api::Failure(StatusCode::FORBIDDEN, "Protected file".into()));
    }
    // A read that fails part way escapes the reference's route, a 500, never a shorter transcript.
    read_transcript(file, &path.with_extension(""))
        .map(Some)
        .map_err(|e| api::Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

/// The messages and the input settings in one pass over the file that was checked: the pathname is
/// never opened again, so a transcript replaced mid-read cannot lend the answer its settings.
fn read_transcript<R: std::io::Read + std::io::Seek>(file: R, session_dir: &std::path::Path) -> std::io::Result<serde_json::Value> {
    use crate::basic::jsonl_parse::{parse_lines, Msg, Options, WindowLines};
    let mut lines = WindowLines::new(file, 0, None)?;
    let mut config = history::TranscriptConfig::default();
    let parsed = parse_lines((&mut lines).inspect(|line| config.feed(line)), &Options { before_uuid: None, one_segment: false, session_dir: Some(session_dir) });
    lines.finish()?;
    let messages: Vec<serde_json::Value> = parsed.iter().map(Msg::to_value).collect();
    Ok(json!({"messages": messages, "config": config.into_value()}))
}

pub(super) async fn read(
    State(s): State<Server>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> api::Reply {
    let state = s.clone();
    api::db(s,move|db|{
        let g=group(db,&id)?;
        let session=q.get("sessionRef").filter(|v|valid(v)).ok_or_else(||api::bad("Invalid sessionRef"))?;
        let owned=db.prepare("SELECT 1 FROM chat_group_members WHERE group_id=?1 AND session_id=?2 UNION ALL SELECT 1 FROM chat_group_messages WHERE group_id=?1 AND full_session_ref=?2 LIMIT 1")?.exists([&id,session])?;
        if !owned{return Err(missing());}
        let filename=format!("{session}.jsonl");
        let root=std::env::var_os("CLAUDE_PROJECTS_DIR").map(PathBuf::from).or_else(||
            std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from)
                .or_else(||std::env::var_os("HOME").map(|h|PathBuf::from(h).join(".claude")))
                .map(|p|p.join("projects")));
        if let Some(dirs)=root.and_then(|p|std::fs::read_dir(p).ok()){
            for entry in dirs.flatten(){
                if entry.file_type().is_ok_and(|t|t.is_dir()){
                    if let Some(found)=transcript(&state,&entry.path().join(&filename))?{
                        return Ok(api::ok(found));
                    }
                }
            }
        }
        let name=g["name"].as_str().unwrap_or("");
        if name.is_empty() || name=="." || name.contains("..") || name.contains(['/', '\\']){return Err(missing());}
        let archive=state.home.join("teams").join(name).join("transcripts").join(filename);
        Ok(api::ok(transcript(&state,&archive)?.ok_or_else(missing)?))
    }).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(cwd: &str, text: &str) -> String {
        json!({"type":"user","uuid":format!("u-{text}"),"parentUuid":null,"cwd":cwd,"version":"2.1","timestamp":"2026-12-04T00:00:00.000Z","message":{"role":"user","content":text}}).to_string() + "\n"
    }

    fn contents(answer: &serde_json::Value) -> Vec<String> {
        answer["messages"].as_array().unwrap().iter().filter_map(|m| m["content"].as_str().map(str::to_string)).collect()
    }

    #[test]
    fn a_transcript_replaced_after_it_was_opened_answers_wholly_from_the_opened_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        std::fs::write(&path, record("/from-a", "message from A")).unwrap();
        let opened = crate::platform::open_regular_nofollow(&path).unwrap();
        // Another transcript takes the pathname before the read: a second open would see it.
        let other = dir.path().join("other.jsonl");
        std::fs::write(&other, record("/from-b", "message from B")).unwrap();
        std::fs::rename(&other, &path).unwrap();
        let replaced = read_transcript(crate::platform::open_regular_nofollow(&path).unwrap(), &dir.path().join("s")).unwrap();
        assert_eq!((replaced["config"]["cwd"].as_str(), contents(&replaced)), (Some("/from-b"), vec!["message from B".to_string()]));

        let answer = read_transcript(opened, &dir.path().join("s")).unwrap();
        assert_eq!(answer["config"], json!({"cwd": "/from-a", "version": "2.1"}));
        assert_eq!(contents(&answer), ["message from A"]);
    }

    /// Hands out `good` bytes, then fails every read.
    struct FailsAfter {
        data: std::io::Cursor<Vec<u8>>,
        good: u64,
    }

    impl std::io::Read for FailsAfter {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let left = self.good.saturating_sub(self.data.position());
            if left == 0 {
                return Err(std::io::Error::other("disk went away"));
            }
            let n = buf.len().min(left as usize);
            std::io::Read::read(&mut self.data, &mut buf[..n])
        }
    }

    impl std::io::Seek for FailsAfter {
        fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
            std::io::Seek::seek(&mut self.data, to)
        }
    }

    #[test]
    fn a_read_that_fails_after_one_line_is_an_error_not_a_shorter_transcript() {
        let first = record("/p", "first");
        let data = (first.clone() + &record("/p", "second")).into_bytes();
        let reader = FailsAfter { data: std::io::Cursor::new(data), good: first.len() as u64 };
        let err = read_transcript(reader, std::path::Path::new("/nonexistent/s")).unwrap_err();
        assert_eq!(err.to_string(), "disk went away");
    }
}
