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
pub(crate) fn transcript(s: &Server, path: &str, id: &str) -> Result<Vec<Value>, api::Failure> {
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
    let session_dir = path.with_extension("");
    crate::basic::subagent_merge::merge_subagent_children_values(&session_dir, &mut history);
    crate::basic::subagent_merge::apply_background_agent_status(&mut history);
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
        Ok(api::ok(json!({"messages":all[start..end],"start":start,"total":total,"predecessorId":start.checked_sub(1).map(|n|&all[n]["id"]),"userOrdinalOffset":all[..start].iter().filter(|m|m["role"]=="user").count(),"versionMap":super::branches::resolve_version_map(db,&id)?})))
    }).await
}

fn clean_claude_prompt_title(raw: &str) -> Option<String> {
    let stripped =
        super::rollout::strip_message_blocks(&super::sessions::session_title_without_context(raw));
    let flat = stripped
        .replace("\r\n", " ")
        .replace(['\n', '\r'], " ");
    let trimmed = flat.trim_matches(super::sessions::is_ecmascript_whitespace);
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() > 200 {
        let head: String = trimmed.chars().take(200).collect();
        let mut s = head
            .trim_end_matches(super::sessions::is_ecmascript_whitespace)
            .to_owned();
        s.push('…');
        Some(s)
    } else {
        Some(trimmed.to_owned())
    }
}

fn extract_tag_inner<'a>(s: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = s.find(open)? + open.len();
    let end = s[start..].find(close)? + start;
    Some(&s[start..end])
}

/// Mirrors `@anthropic-ai/claude-agent-sdk` `aTe`:
/// `/^(?:\s*<[a-z][\w-]*[\s>]|\[Request interrupted by user[^\]]*\])/`
fn is_claude_skipped_tag_or_interrupt(s: &str) -> bool {
    let trimmed = s.trim_start_matches(super::sessions::is_ecmascript_whitespace);
    if let Some(rest) = trimmed.strip_prefix("[Request interrupted by user") {
        return rest.contains(']');
    }
    let Some(rest) = trimmed.strip_prefix('<') else {
        return false;
    };
    let bytes = rest.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_lowercase() {
        return false;
    }
    let mut i = 1;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
    {
        i += 1;
    }
    if i >= bytes.len() {
        return false;
    }
    let next = rest[i..].chars().next();
    matches!(next, Some('>')) || next.is_some_and(super::sessions::is_ecmascript_whitespace)
}

/// Opens a Claude `.jsonl` transcript safely:
/// - Regular non-symlink files are opened with `O_NOFOLLOW` (`open_regular_nofollow`).
/// - Symlinks (such as chats moved between project folders inside `~/.claude/projects/`) are
///   allowed ONLY when their canonical target stays strictly inside `projects_root` and ends
///   with `.jsonl`, preventing symlink escapes to arbitrary host files.
pub(crate) fn open_claude_transcript_safe(
    path: &std::path::Path,
    projects_root: Option<&std::path::Path>,
) -> Option<(std::fs::File, std::fs::Metadata)> {
    let lmeta = std::fs::symlink_metadata(path).ok()?;
    if !crate::storage::platform_win::is_symlink_or_reparse(&lmeta) {
        if !lmeta.is_file() {
            return None;
        }
        let file = crate::platform::open_regular_nofollow(path).ok()?;
        let meta = file.metadata().ok()?;
        return meta.is_file().then_some((file, meta));
    }
    let root = projects_root?;
    let canon_root = std::fs::canonicalize(root).ok()?;
    let canon_target = std::fs::canonicalize(path).ok()?;
    if !canon_target.starts_with(&canon_root)
        || canon_target.extension().and_then(|e| e.to_str()) != Some("jsonl")
    {
        return None;
    }
    let file = crate::platform::open_regular_nofollow(&canon_target).ok()?;
    let meta = file.metadata().ok()?;
    meta.is_file().then_some((file, meta))
}

/// Reads the display title from a Claude Code `.jsonl` transcript (head 64 KiB + tail 64 KiB),
/// matching `@anthropic-ai/claude-agent-sdk` (`wl`/`Fm`/`Yi`/`PM`) + `claude-agent-sdk.ts:737`
/// precedence: `customTitle` → `aiTitle` → `lastPrompt` → `summary` → `firstPrompt` →
/// `<command-name>` fallback → `Image`/`Document` fallback → `queue-operation`.
pub(crate) fn read_claude_transcript_title(path: &std::path::Path) -> Option<String> {
    let projects_root = path
        .parent()
        .and_then(|p| p.parent())
        .filter(|p| p.file_name().is_some_and(|n| n == "projects"));
    let (mut file, meta) = open_claude_transcript_safe(path, projects_root)?;
    read_claude_transcript_title_from_file(&mut file, meta.len())
}

fn read_claude_transcript_title_from_file(
    file: &mut std::fs::File,
    file_len: u64,
) -> Option<String> {
    use std::io::{Seek, SeekFrom};
    const WINDOW: u64 = 64 * 1024;
    if file_len == 0 {
        return None;
    }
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
    let mut command_fallback: Option<String> = None;
    let mut media_fallback: Option<&'static str> = None;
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
        if v["type"].as_str() == Some("user")
            && v["isSidechain"] != true
            && v["isMeta"] != true
            && v["isCompactSummary"] != true
        {
            let content = &v["message"]["content"];
            let mut has_tool_result = false;
            let mut texts: Vec<&str> = Vec::new();
            let mut record_media: Option<&'static str> = None;
            if let Some(s) = content.as_str() {
                texts.push(s);
            } else if let Some(arr) = content.as_array() {
                for b in arr {
                    match b["type"].as_str() {
                        Some("tool_result") => {
                            has_tool_result = true;
                            break;
                        }
                        Some("text") => {
                            if let Some(t) = b["text"].as_str() {
                                texts.push(t);
                            }
                        }
                        Some("image") if record_media.is_none() => record_media = Some("Image"),
                        Some("document") if record_media.is_none() => record_media = Some("Document"),
                        _ => {}
                    }
                }
            }
            if !has_tool_result {
                if media_fallback.is_none() {
                    media_fallback = record_media;
                }
                if first_prompt.is_none() {
                    for raw in texts {
                        let stripped = super::rollout::strip_message_blocks(
                            &super::sessions::session_title_without_context(raw),
                        );
                        let flat = stripped.replace("\r\n", " ").replace(['\n', '\r'], " ");
                        let c = flat.trim_matches(super::sessions::is_ecmascript_whitespace);
                        if c.is_empty() {
                            continue;
                        }
                        if let Some(cmd) = extract_tag_inner(c, "<command-name>", "</command-name>")
                        {
                            let cmd = cmd.trim_matches(super::sessions::is_ecmascript_whitespace);
                            if command_fallback.is_none() && !cmd.is_empty() {
                                command_fallback = Some(cmd.to_owned());
                            }
                            continue;
                        }
                        if let Some(bash) = extract_tag_inner(c, "<bash-input>", "</bash-input>") {
                            first_prompt = Some(format!(
                                "! {}",
                                bash.trim_matches(super::sessions::is_ecmascript_whitespace)
                            ));
                            break;
                        }
                        if is_claude_skipped_tag_or_interrupt(c) {
                            continue;
                        }
                        if let Some(clean) = clean_claude_prompt_title(c) {
                            first_prompt = Some(clean);
                            break;
                        }
                    }
                }
            }
        }
        if queue_content.is_none() && v["type"].as_str() == Some("queue-operation") {
            if let Some(c) = v["content"].as_str() {
                if let Some(clean) = clean_claude_prompt_title(c) {
                    if let Some(cmd) = extract_tag_inner(&clean, "<command-name>", "</command-name>")
                    {
                        let cmd = cmd.trim_matches(super::sessions::is_ecmascript_whitespace);
                        if command_fallback.is_none() && !cmd.is_empty() {
                            command_fallback = Some(cmd.to_owned());
                        }
                    } else if !is_claude_skipped_tag_or_interrupt(&clean) {
                        queue_content = Some(clean);
                    }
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
        .or(command_fallback)
        .or_else(|| media_fallback.map(str::to_owned))
        .or(queue_content)
}

/// Discovers Claude Code `<uuid>.jsonl` transcripts directly on disk in `dir`, matching TS
/// `claude-agent-sdk.ts:728-763` + `findMissingSessions`. Returns `(id, title, mtime_iso)`.
pub(crate) fn list_disk_claude_sessions(dir: &std::path::Path) -> Vec<(String, String, String)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let projects_root = dir.parent();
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
        let Some((mut file, meta)) = open_claude_transcript_safe(&path, projects_root) else {
            continue;
        };
        let title = read_claude_transcript_title_from_file(&mut file, meta.len())
            .unwrap_or_else(|| "Chat".into());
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

    #[test]
    fn read_claude_transcript_title_matches_sdk_command_bash_caveat_and_media_fallbacks() {
        let tmp = tempfile::tempdir().unwrap();

        // 1. Disk-only Claude CLI `/mcp` command transcript (matches real UnlockEd & thangho98 cases):
        // caveat + <command-name>/mcp</command-name> + stdout -> "/mcp"
        let p_mcp = tmp.path().join("mcp.jsonl");
        std::fs::write(
            &p_mcp,
            format!(
                "{}\n{}\n{}\n",
                json!({"type":"user","message":{"role":"user","content":"<local-command-caveat>Caveat text</local-command-caveat>"}}),
                json!({"type":"user","message":{"role":"user","content":"<command-name>/mcp</command-name>\n            <command-message>mcp</command-message>\n            <command-args></command-args>"}}),
                json!({"type":"user","message":{"role":"user","content":"<local-command-stdout>Signed in.</local-command-stdout>"}}),
            ),
        )
        .unwrap();
        assert_eq!(read_claude_transcript_title(&p_mcp).as_deref(), Some("/mcp"));

        // 2. Leading slash command followed by a real user prompt -> real prompt wins
        let p_recap = tmp.path().join("recap-then-prompt.jsonl");
        std::fs::write(
            &p_recap,
            format!(
                "{}\n{}\n{}\n{}\n",
                json!({"type":"user","isCompactSummary":true,"message":{"role":"user","content":"Compacted summary ignored"}}),
                json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ignored"},{"type":"text","text":"ignored with tool_result"}]}}),
                json!({"type":"user","message":{"role":"user","content":"<command-name>/recap</command-name>"}}),
                json!({"type":"user","message":{"role":"user","content":"[Request interrupted by user for tool use]"}}),
            ),
        )
        .unwrap();
        assert_eq!(read_claude_transcript_title(&p_recap).as_deref(), Some("/recap"));

        let p_recap2 = tmp.path().join("recap-then-real.jsonl");
        std::fs::write(
            &p_recap2,
            format!(
                "{}\n{}\n",
                json!({"type":"user","message":{"role":"user","content":"<command-name>/recap</command-name>"}}),
                json!({"type":"user","message":{"role":"user","content":"Actual user question"}}),
            ),
        )
        .unwrap();
        assert_eq!(
            read_claude_transcript_title(&p_recap2).as_deref(),
            Some("Actual user question")
        );

        // 3. <bash-input> formats as "! <cmd>"
        let p_bash = tmp.path().join("bash.jsonl");
        std::fs::write(
            &p_bash,
            format!(
                "{}\n",
                json!({"type":"user","message":{"role":"user","content":"<bash-input> git status </bash-input>"}}),
            ),
        )
        .unwrap();
        assert_eq!(
            read_claude_transcript_title(&p_bash).as_deref(),
            Some("! git status")
        );

        // 4. Image / Document fallbacks (SDK `PM`)
        let p_img = tmp.path().join("img.jsonl");
        std::fs::write(
            &p_img,
            format!(
                "{}\n",
                json!({"type":"user","message":{"role":"user","content":[{"type":"image","source":{"type":"base64"}}]}}),
            ),
        )
        .unwrap();
        assert_eq!(read_claude_transcript_title(&p_img).as_deref(), Some("Image"));

        let p_doc = tmp.path().join("doc.jsonl");
        std::fs::write(
            &p_doc,
            format!(
                "{}\n",
                json!({"type":"user","message":{"role":"user","content":[{"type":"document","source":{"type":"base64"}}]}}),
            ),
        )
        .unwrap();
        assert_eq!(read_claude_transcript_title(&p_doc).as_deref(), Some("Document"));
    }

    #[cfg(unix)]
    #[test]
    fn list_disk_claude_sessions_allows_intra_projects_symlink_and_rejects_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let projects = tmp.path().join("projects");
        let dir_a = projects.join("-proj-a");
        let dir_b = projects.join("-proj-b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

        let moved_id = "2493eb20-27ae-4198-b7ce-34062d7dd317";
        let escape_id = "99999999-9999-4999-8999-999999999999";

        // Target inside `<claude>/projects/<other-proj>` (moved chat symlink)
        let target_in = dir_a.join(format!("{moved_id}.jsonl"));
        std::fs::write(
            &target_in,
            format!(
                "{}\n",
                json!({"type":"user","message":{"role":"user","content":"Moved Chat Inside Projects"}}),
            ),
        )
        .unwrap();
        std::os::unix::fs::symlink(&target_in, dir_b.join(format!("{moved_id}.jsonl"))).unwrap();

        // Target OUTSIDE `<claude>/projects` -> must be rejected
        let outside = tmp.path().join("outside.jsonl");
        std::fs::write(
            &outside,
            format!(
                "{}\n",
                json!({"type":"user","message":{"role":"user","content":"Escaped Secret"}}),
            ),
        )
        .unwrap();
        std::os::unix::fs::symlink(&outside, dir_b.join(format!("{escape_id}.jsonl"))).unwrap();

        let listed = list_disk_claude_sessions(&dir_b);
        assert_eq!(listed.len(), 1, "expected only intra-projects symlink, got {listed:?}");
        assert_eq!(listed[0].0, moved_id);
        assert_eq!(listed[0].1, "Moved Chat Inside Projects");
    }
}
