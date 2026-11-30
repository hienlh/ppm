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
                    if let Some((messages,config))=history::parse_transcript(&state,&entry.path().join(&filename),session)?{
                        return Ok(api::ok(json!({"messages":messages,"config":config})));
                    }
                }
            }
        }
        let name=g["name"].as_str().unwrap_or("");
        if name.is_empty() || name=="." || name.contains("..") || name.contains(['/', '\\']){return Err(missing());}
        let archive=state.home.join("teams").join(name).join("transcripts").join(filename);
        let (messages,config)=history::parse_transcript(&state,&archive,session)?.ok_or_else(missing)?;
        Ok(api::ok(json!({"messages":messages,"config":config})))
    }).await
}
