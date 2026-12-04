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
    use crate::basic::jsonl_parse::{parse_lines, window_lines, Msg, Options};
    let file = match crate::platform::open_regular_nofollow(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(api::bad(e.to_string())),
    };
    let meta = file.metadata().map_err(|e| api::bad(e.to_string()))?;
    if !meta.is_file() || s.protected.refuses(&meta).map_err(|e| api::bad(e.to_string()))? {
        return Err(api::Failure(StatusCode::FORBIDDEN, "Protected file".into()));
    }
    let session_dir = path.with_extension("");
    let lines = window_lines(file, 0, None).map_err(|e| api::bad(e.to_string()))?;
    let messages: Vec<serde_json::Value> = parse_lines(lines, &Options { before_uuid: None, one_segment: false, session_dir: Some(&session_dir) }).iter().map(Msg::to_value).collect();
    Ok(Some(json!({"messages": messages, "config": history::transcript_config(path)})))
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
