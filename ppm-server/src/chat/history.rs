use crate::{api, Server};
use axum::{
    extract::{Path, Query, State},
    routing::get,
    Router,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read},
    path::PathBuf,
};

pub fn routes() -> Router<Server> {
    Router::new().route("/api/project/{name}/chat/sessions/{id}/messages", get(read))
}
/// Encodes a canonical project path the way Claude Code names per-project transcript folders:
/// strips any Windows `\\?\` / `\\?\UNC\` verbatim prefix first, then replaces every non-ASCII
/// alphanumeric character with `-`.
pub(crate) fn project_slug(canonical: &std::path::Path) -> String {
    let clean = crate::platform::strip_windows_verbatim(&canonical.to_string_lossy());
    clean
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// The folder Claude keeps a project's transcripts in: the project's canonical path with everything but ASCII letters and digits as `-`.
pub(crate) fn project_transcript_dir(path:&str)->Result<PathBuf,api::Failure>{
    let base = crate::platform::claude_config_dir()
        .ok_or_else(|| api::bad("Claude config directory unavailable"))?;
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
    Ok(base.join("projects").join(project_slug(&canonical)))
}
pub(crate) fn transcript_path(path:&str,id:&str)->Result<PathBuf,api::Failure>{
    if uuid::Uuid::parse_str(id).is_err(){return Err(api::bad("Invalid session id"))}
    Ok(project_transcript_dir(path)?.join(format!("{id}.jsonl")))
}
fn transcript(s: &Server, path: &str, id: &str) -> Result<Vec<Value>, api::Failure> {
    if uuid::Uuid::parse_str(id).is_err() {
        return Ok(Vec::new());
    }
    let path=transcript_path(path,id)?;
    let Some((history,_)) = parse_transcript(s,&path,id)? else {return Ok(Vec::new())};
    Ok(history)
}

pub(crate) fn parse_transcript(s:&Server,path:&std::path::Path,id:&str)->Result<Option<(Vec<Value>,Value)>,api::Failure>{
    let file = match crate::platform::open_regular_nofollow(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(api::bad(e.to_string())),
    };
    let meta = file.metadata().map_err(|e| api::bad(e.to_string()))?;
    if !meta.is_file()
        || s.protected
            .refuses(&meta)
            .map_err(|e| api::bad(e.to_string()))?
    {
        return Err(api::Failure(
            axum::http::StatusCode::FORBIDDEN,
            "Protected file".into(),
        ));
    }
    let limit = 50 * 1024 * 1024;
    if meta.len() > limit {
        return Err(api::Failure(
            axum::http::StatusCode::PAYLOAD_TOO_LARGE,
            "Transcript exceeds 50 MiB".into(),
        ));
    }
    let mut history = Vec::<Value>::new();
    let mut turn = Value::Null;
    let mut ordinal = 0;
    let mut config=json!({});
    for line in BufReader::new(file.take(meta.len())).lines() {
        let line = line.map_err(|e| api::bad(e.to_string()))?;
        let Ok(record) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        for key in ["cwd","gitBranch","version","permissionMode"] {
            if config[key].is_null() && record[key].is_string() {config[key]=record[key].clone();}
        }
        if config["model"].is_null(){
            if let Some(model)=record["message"]["model"].as_str().or(record["model"].as_str()).filter(|s|*s!="<synthetic>"){
                config["model"]=json!(model);
            }
        }
        if record["sessionId"] != id || record["isSidechain"] == true || record["isMeta"] == true {
            continue;
        }
        let role = record["type"].as_str().unwrap_or("");
        if !matches!(role, "user" | "assistant") {
            continue;
        }
        let Some(uuid) = record["uuid"].as_str() else {
            continue;
        };
        let blocks = &record["message"]["content"];
        let mut content = String::new();
        let mut events = vec![];
        if let Some(text) = blocks.as_str() {
            content.push_str(text);
        }
        for block in blocks.as_array().into_iter().flatten() {
            match block["type"].as_str(){
                Some("text")=>{if let Some(t)=block["text"].as_str(){content.push_str(t);events.push(json!({"type":"text","content":t}));}},
                Some("tool_use")=>events.push(json!({"type":"tool_use","tool":block["name"],"toolUseId":block["id"],"input":block["input"]})),
                Some("tool_result")=>if let Some(last)=history.last_mut().filter(|v|v["role"]=="assistant"){
                    if let Some(list)=last["events"].as_array_mut(){list.push(json!({"type":"tool_result","toolUseId":block["tool_use_id"],"output":block["content"]}))}
                },
                _=>{}
            }
        }
        if content.trim().is_empty() && events.is_empty() {
            continue;
        }
        if role == "user" {
            ordinal += 1;
            turn = record
                .get("promptId")
                .filter(|v| v.is_string())
                .cloned()
                .unwrap_or_else(|| json!(format!("u:{uuid}")));
        }
        // The shared-context block (a wake turn's news, the Assistant's card notes) is transport, not the user's words:
        // the reference takes it off every user message it reads back (`parseSessionMessage`, `chatService.getMessages`).
        let content = if role == "user" { crate::basic::turns::strip_shared_context(&content) } else { content };
        let mut m = json!({"id":uuid,"sdkUuid":uuid,"role":role,"content":content,"timestamp":record["timestamp"]});
        if ordinal > 0 {
            m["turnN"] = json!(ordinal);
            m["turnId"] = turn.clone();
        }
        if role == "assistant" {
            m["events"] = json!(events);
        }
        history.push(m)
    }
    if config==json!({}) {config=Value::Null;}
    Ok(Some((history, config)))
}
pub(crate) fn load_project_messages(s: &Server, path: &str, id: &str, provider_id: &str) -> Result<Vec<Value>, api::Failure> {
    if provider_id == "codex" {
        super::rollout::read(s, path, id)
    } else {
        transcript(s, path, id)
    }
}

pub(crate) fn page_messages(all: &[Value], limit: usize, before: Option<usize>) -> (usize, usize, &[Value]) {
    let total = all.len();
    let end = before.unwrap_or(total).min(total);
    let mut start = end.saturating_sub(limit);
    if start > 0 && start < total {
        start = (start.saturating_sub(limit)..=start)
            .rev()
            .find(|&n| all[n]["role"] == "user")
            .unwrap_or(start);
    }
    (start, total, &all[start..end])
}

pub(crate) fn last_assistant(s:&Server,path:&str,id:&str,codex:bool)->Result<Value,api::Failure>{
    let messages=if codex { super::rollout::read(s,path,id)? } else { transcript(s,path,id)? };
    Ok(messages.into_iter().rev().find(|m|m["role"]=="assistant" && m["content"].as_str().is_some_and(|text|!text.is_empty())).map(|m|m["content"].clone()).unwrap_or(Value::Null))
}
async fn read(
    State(s): State<Server>,
    Path((project, id)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> api::Reply {
    api::db(s.clone(),move|db|{
        let path=api::chat_project_path(db,&s.home,&project)?;
        use rusqlite::OptionalExtension;
        let thread:Option<String>=db.query_row("SELECT c.thread_id FROM codex_sessions c JOIN chat_sessions s ON s.id=c.id WHERE coalesce(s.project,'__assistant__')=?1 AND (c.id=?2 OR c.thread_id=?2)",rusqlite::params![project,id],|r|r.get(0)).optional()?.flatten();
        let ag_acp:Option<Option<String>>=db.query_row("SELECT a.acp_id FROM antigravity_sessions a JOIN chat_sessions s ON s.id=a.id WHERE coalesce(s.project,'__assistant__')=?1 AND (a.id=?2 OR a.acp_id=?2)",rusqlite::params![project,id],|r|r.get(0)).optional()?;
        let cur_cli:Option<Option<String>>=db.query_row("SELECT c.cli_id FROM cursor_sessions c JOIN chat_sessions s ON s.id=c.id WHERE coalesce(s.project,'__assistant__')=?1 AND (c.id=?2 OR c.cli_id=?2)",rusqlite::params![project,id],|r|r.get(0)).optional()?;
        let assistant_codex = project == crate::assistant::sessions::PROJECT
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM assistant_sessions WHERE id=?1 AND provider='codex')",
                [&id],
                |r| r.get::<_, bool>(0),
            )?;
        let is_ag=ag_acp.is_some() || q.get("providerId").is_some_and(|v|v=="antigravity");
        let is_cur=cur_cli.is_some() || q.get("providerId").is_some_and(|v|v=="cursor");
        let all=if is_ag {
            let target = ag_acp.flatten().unwrap_or_else(|| id.clone());
            crate::antigravity::history::load_history(db, &s.home, &target)?
        } else if is_cur {
            let target = cur_cli.flatten().unwrap_or_else(|| id.clone());
            crate::cursor::load_history(&target, Some(&path))?
        } else if thread.is_some() || assistant_codex || q.get("providerId").is_some_and(|v|v=="codex"){super::rollout::read(&s,&path,thread.as_deref().unwrap_or(&id))?}else{transcript(&s,&path,&id)?};let total=all.len();
        let index=|name:&str|q.get(name)?.parse::<f64>().ok().filter(|n|n.is_finite()).map(|n|n.max(0.0) as usize);
        let (mut start,mut end)=(0,total);
        if let Some(from)=index("from").filter(|n|*n<total||total==0){start=from.min(total);}
        else if let Some(limit)=index("limit").filter(|n|*n>0){
            end=index("before").unwrap_or(total).min(total);start=end.saturating_sub(limit);
            if start>0{start=(start.saturating_sub(limit)..=start).rev().find(|n|all[*n]["role"]=="user").unwrap_or(start);}
        }
        Ok(api::ok(json!({"messages":all[start..end],"start":start,"total":total,"predecessorId":start.checked_sub(1).map(|n|&all[n]["id"]),"userOrdinalOffset":all[..start].iter().filter(|m|m["role"]=="user").count(),"versionMap":{}})))
    }).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::path::Path;

    #[test]
    fn project_slug_strips_windows_verbatim_and_unc_prefixes() {
        assert_eq!(
            project_slug(Path::new(r"\\?\C:\Users\ppm\work\proj")),
            "C--Users-ppm-work-proj"
        );
        assert_eq!(
            project_slug(Path::new(r"\\?\C:\Đồ án\proj")),
            "C------n-proj"
        );
        assert_eq!(
            project_slug(Path::new(r"\\?\UNC\filesrv\share\proj")),
            "--filesrv-share-proj"
        );
        assert_eq!(
            project_slug(Path::new(r"\\?\unc\filesrv\share\proj")),
            "--filesrv-share-proj"
        );
        assert_eq!(project_slug(Path::new("/home/alice/proj")), "-home-alice-proj");
    }

    #[test]
    fn claude_config_dir_falls_back_to_userprofile_when_home_unset() {
        assert_eq!(
            crate::platform::resolve_claude_config_dir(
                Some(OsStr::new(r"C:\custom\claude")),
                Some(OsStr::new(r"C:\Users\home")),
                Some(OsStr::new(r"C:\Users\profile")),
            ),
            Some(PathBuf::from(r"C:\custom\claude"))
        );
        assert_eq!(
            crate::platform::resolve_claude_config_dir(
                None,
                None,
                Some(OsStr::new(r"C:\Users\ppm")),
            ),
            Some(PathBuf::from(r"C:\Users\ppm").join(".claude"))
        );
        assert_eq!(
            crate::platform::resolve_claude_config_dir(
                Some(OsStr::new("")),
                Some(OsStr::new("")),
                Some(OsStr::new(r"C:\Users\ppm")),
            ),
            Some(PathBuf::from(r"C:\Users\ppm").join(".claude"))
        );
        assert_eq!(crate::platform::resolve_claude_config_dir(None, None, None), None);
    }
}
