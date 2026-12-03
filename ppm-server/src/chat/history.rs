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

/// The folder Claude keeps a project's transcripts in under an explicit Claude config directory.
pub(crate) fn project_transcript_dir_in(base: &std::path::Path, path: &str) -> PathBuf {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
    base.join("projects").join(project_slug(&canonical))
}

/// The folder Claude keeps a project's transcripts in: the project's canonical path with everything but ASCII letters and digits as `-`.
pub(crate) fn project_transcript_dir(path:&str)->Result<PathBuf,api::Failure>{
    let base = crate::platform::claude_config_dir()
        .ok_or_else(|| api::bad("Claude config directory unavailable"))?;
    Ok(project_transcript_dir_in(&base, path))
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

fn claude_user_text(content: &Value) -> Option<String> {
    if let Some(s) = content.as_str() {
        return (!s.trim().is_empty()).then(|| s.to_owned());
    }
    let parts: Vec<&str> = content
        .as_array()?
        .iter()
        .filter(|b| b["type"].as_str() == Some("text"))
        .filter_map(|b| b["text"].as_str())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

fn clean_claude_prompt_title(raw: &str) -> Option<String> {
    let stripped = super::rollout::strip_message_blocks(&crate::basic::turns::strip_shared_context(raw));
    let flat = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.is_empty() {
        return None;
    }
    if flat.chars().count() > 200 {
        let mut s: String = flat.chars().take(200).collect();
        s.push('…');
        Some(s)
    } else {
        Some(flat)
    }
}

/// Reads the display title from a Claude Code `.jsonl` transcript (head 64 KiB + tail 64 KiB),
/// matching `@anthropic-ai/claude-agent-sdk` + `claude-agent-sdk.ts:737` precedence:
/// `customTitle` → `aiTitle` → `lastPrompt` → `summary` → `firstPrompt` → `queue-operation`.
pub(crate) fn read_claude_transcript_title(path: &std::path::Path) -> Option<String> {
    use std::io::{Seek, SeekFrom};
    const WINDOW: u64 = 64 * 1024;
    let mut file = crate::platform::open_regular_nofollow(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let file_len = meta.len();
    let head_len = file_len.min(WINDOW) as usize;
    let mut head_buf = vec![0u8; head_len];
    file.read_exact(&mut head_buf).ok()?;
    let head_str = String::from_utf8_lossy(&head_buf);

    let tail_str = if file_len > WINDOW {
        file.seek(SeekFrom::Start(file_len - WINDOW)).ok()?;
        let mut tail_buf = vec![0u8; WINDOW as usize];
        file.read_exact(&mut tail_buf).ok()?;
        Some(String::from_utf8_lossy(&tail_buf).into_owned())
    } else {
        None
    };

    let mut head_custom: Option<String> = None;
    let mut head_ai: Option<String> = None;
    let mut head_summary: Option<String> = None;
    let mut first_prompt: Option<String> = None;
    let mut queue_content: Option<String> = None;

    for line in head_str.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(s) = v["customTitle"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            head_custom = Some(s.to_owned());
        }
        if let Some(s) = v["aiTitle"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            head_ai = Some(s.to_owned());
        }
        if let Some(s) = v["summary"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            head_summary = Some(s.to_owned());
        }
        if first_prompt.is_none()
            && v["type"].as_str() == Some("user")
            && v["isSidechain"] != true
            && v["isMeta"] != true
        {
            if let Some(text) = claude_user_text(&v["message"]["content"]) {
                if let Some(clean) = clean_claude_prompt_title(&text) {
                    first_prompt = Some(clean);
                }
            }
        }
        if queue_content.is_none() && v["type"].as_str() == Some("queue-operation") {
            if let Some(c) = v["content"].as_str() {
                if let Some(clean) = clean_claude_prompt_title(c) {
                    queue_content = Some(clean);
                }
            }
        }
    }

    let mut tail_custom: Option<String> = None;
    let mut tail_ai: Option<String> = None;
    let mut tail_last_prompt: Option<String> = None;
    let mut tail_summary: Option<String> = None;
    let tail_slice = tail_str.as_deref().unwrap_or(head_str.as_ref());
    for line in tail_slice.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(s) = v["customTitle"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            tail_custom = Some(s.to_owned());
        }
        if let Some(s) = v["aiTitle"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            tail_ai = Some(s.to_owned());
        }
        if let Some(s) = v["lastPrompt"].as_str() {
            if let Some(clean) = clean_claude_prompt_title(s) {
                tail_last_prompt = Some(clean);
            }
        }
        if let Some(s) = v["summary"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            tail_summary = Some(s.to_owned());
        }
    }

    tail_custom
        .or(head_custom)
        .or(tail_ai)
        .or(head_ai)
        .or(tail_last_prompt)
        .or(tail_summary)
        .or(head_summary)
        .or(first_prompt)
        .or(queue_content)
}

/// Discovers Claude Code `<uuid>.jsonl` transcripts directly on disk in `dir`, matching TS
/// `claude-agent-sdk.ts:728-763` + `findMissingSessions`. Returns `(id, title, mtime_iso)`.
pub(crate) fn list_disk_claude_sessions(dir: &std::path::Path) -> Vec<(String, String, String)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let fname_os = entry.file_name();
        let Some(fname) = fname_os.to_str() else {
            continue;
        };
        let Some(sid) = fname.strip_suffix(".jsonl") else {
            continue;
        };
        if uuid::Uuid::parse_str(sid).is_err() {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if crate::storage::platform_win::is_symlink_or_reparse(&meta) || !meta.is_file() {
            continue;
        }
        let title = read_claude_transcript_title(&path).unwrap_or_else(|| "Chat".into());
        let created_at = meta
            .modified()
            .ok()
            .map(|mt| {
                let dt: chrono::DateTime<chrono::Utc> = mt.into();
                dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
            })
            .unwrap_or_else(|| {
                chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
            });
        out.push((sid.to_owned(), title, created_at));
    }
    out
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

    #[test]
    fn read_claude_transcript_title_prefers_tail_custom_then_summary_then_first_prompt() {
        let tmp = tempfile::tempdir().unwrap();
        // 1. firstPrompt stripped of shared context & PPM blocks
        let p1 = tmp.path().join("first-prompt.jsonl");
        let prompt = "<ppm-shared-context>\nrules\n</ppm-shared-context>\n\nImplement login\n\n<ppm-from-session-v1>\nFrom chat\n{}\n</ppm-from-session-v1>";
        std::fs::write(
            &p1,
            format!(
                "{}\n{}\n",
                json!({"type":"user","isMeta":true,"message":{"content":"ignored meta"}}),
                json!({"type":"user","message":{"content":prompt}}),
            ),
        )
        .unwrap();
        assert_eq!(
            read_claude_transcript_title(&p1).as_deref(),
            Some("Implement login")
        );

        // 2. customTitle appended past 64 KiB tail overrides firstPrompt & summary
        let p2 = tmp.path().join("tail-custom.jsonl");
        let pad = "x".repeat(70 * 1024);
        std::fs::write(
            &p2,
            format!(
                "{}\n{}\n{}\n",
                json!({"type":"user","message":{"content":"Initial prompt"}}),
                json!({"type":"assistant","message":{"content":pad}}),
                json!({"type":"custom-title","customTitle":"Renamed In Tail"}),
            ),
        )
        .unwrap();
        assert_eq!(
            read_claude_transcript_title(&p2).as_deref(),
            Some("Renamed In Tail")
        );
    }
}
