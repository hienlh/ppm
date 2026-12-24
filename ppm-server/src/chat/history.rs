use crate::{api, Server};
use axum::{
    extract::{Path, Query, State},
    routing::get,
    Router,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::Read,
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

/// A test's Claude config directory for chats in `folder`, as a fake CLI started there writes it (`set_test_cli`).
#[cfg(test)]
static TEST_CLAUDE_BASES: std::sync::Mutex<Vec<(PathBuf, PathBuf)>> = std::sync::Mutex::new(Vec::new());
#[cfg(test)]
pub(crate) fn set_test_claude_base(folder: &std::path::Path, base: &std::path::Path) {
    TEST_CLAUDE_BASES.lock().unwrap().push((folder.to_path_buf(), base.to_path_buf()));
}

/// The folder Claude keeps a project's transcripts in: the project's canonical path with everything but ASCII letters and digits as `-`.
pub(crate) fn project_transcript_dir(path:&str)->Result<PathBuf,api::Failure>{
    #[cfg(test)]
    if let Some(base) = TEST_CLAUDE_BASES.lock().unwrap().iter().rev().find(|(f, _)| f.as_os_str() == path).map(|(_, b)| b.clone()) {
        return Ok(project_transcript_dir_in(&base, path));
    }
    let base = crate::platform::claude_config_dir()
        .ok_or_else(|| api::bad("Claude config directory unavailable"))?;
    Ok(project_transcript_dir_in(&base, path))
}
pub(crate) fn transcript_path(path:&str,id:&str)->Result<PathBuf,api::Failure>{
    if uuid::Uuid::parse_str(id).is_err(){return Err(api::bad("Invalid session id"))}
    let dir=project_transcript_dir(path)?;
    let file=dir.join(format!("{id}.jsonl"));
    // A chat that runs in one of the project's worktrees keeps its transcript under the worktree's folder (the reference
    // reads it through the SDK, which looks there too).
    if file.symlink_metadata().is_err(){
        if let Some(found)=super::session_worktree::transcript_in_worktrees(&dir,id){return Ok(found)}
    }
    Ok(file)
}
pub(crate) fn transcript(s: &Server, path: &str, id: &str) -> Result<Vec<Value>, api::Failure> {
    if uuid::Uuid::parse_str(id).is_err() {
        return Ok(Vec::new());
    }
    let path=transcript_path(path,id)?;
    claude_history(s, &path, id)
}

/// A Claude chat's history as the reference's `getMessages` answers it: the SDK's
/// `getSessionMessages` over the end of the transcript it needs (`claude_messages`), each message
/// parsed, tool results folded into their calls, subagent events into their cards, compaction
/// figures from the same range, background agents' outcomes, and empty messages dropped. A
/// transcript of any size: the read stops at the newest compaction it needs.
pub(crate) fn claude_history(s: &Server, path: &std::path::Path, id: &str) -> Result<Vec<Value>, api::Failure> {
    if super::sdk_host::enabled() {
        return Ok(claude_history_from_host(path, id));
    }
    let file = match crate::platform::open_regular_nofollow(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(api::bad(e.to_string())),
    };
    let meta = file.metadata().map_err(|e| api::bad(e.to_string()))?;
    if !meta.is_file() || s.protected.refuses(&meta).map_err(|e| api::bad(e.to_string()))? {
        return Err(api::Failure(axum::http::StatusCode::FORBIDDEN, "Protected file".into()));
    }
    // The reference logs a failed read and answers an empty chat.
    let Ok((messages, from_byte)) = super::claude_messages::read_session_messages(&file, meta.len(), id) else { return Ok(Vec::new()) };
    Ok(finish_claude_history(path, &messages, Some(&file), from_byte))
}

/// `getMessages` with the switch on: the SDK's own `getSessionMessages`, through the host's port of
/// `readSessionMessages`, then the same PPM-side pass. As TS: the transcript is read by path, and a failed read
/// is logged and answered as an empty chat.
fn claude_history_from_host(path: &std::path::Path, id: &str) -> Vec<Value> {
    match super::sdk_host::session_messages(id, Some(path)) {
        Ok((messages, from_byte)) => {
            // `readCompactions(path, { fromByte })` opens the file again; a transcript replaced by rename since the
            // host's read can put `from_byte` mid-line, which is skipped: at worst a compaction figure is missing.
            let file = std::fs::File::open(path).ok();
            finish_claude_history(path, &messages, file.as_ref(), from_byte)
        }
        Err(e) => {
            plog!(Error, "sdk", "[ERROR] ", "session={id} getMessages failed: {e}");
            Vec::new()
        }
    }
}

/// What `getMessages` does with the SDK's messages: each parsed, tool results folded into their calls, subagent
/// events into their cards, compaction figures from the range the SDK read, background agents' outcomes, empty
/// messages dropped.
fn finish_claude_history(path: &std::path::Path, messages: &[Value], file: Option<&std::fs::File>, from_byte: u64) -> Vec<Value> {
    use crate::basic::jsonl_parse::{merge_tool_results, nest_across_messages, parse_sdk_message, Msg};
    let facts = file.map(|f| super::claude_messages::tail_facts(f, from_byte)).unwrap_or_default();
    let parsed: Vec<Msg> = messages
        .iter()
        .map(|m| match m["uuid"].as_str().and_then(|uuid| facts.thinking_ms.get(uuid)) {
            Some(ms) => {
                let mut timed = m.clone();
                timed["thinkingDurationMs"] = ms.clone();
                parse_sdk_message(&timed)
            }
            None => parse_sdk_message(m),
        })
        .collect();
    let mut merged = merge_tool_results(parsed);
    nest_across_messages(&mut merged);
    crate::basic::subagent_merge::merge_subagent_children_msgs(&path.with_extension(""), &mut merged);
    for msg in merged.iter_mut() {
        if let Some(info) = facts.compactions.get(&msg.id) {
            msg.compaction = Some(info.clone());
        }
    }
    let mut history: Vec<Value> = merged.iter().map(Msg::to_value).collect();
    crate::basic::subagent_merge::apply_background_agent_status(&mut history);
    history.retain(|m| !crate::basic::appearance::js_trim(m["content"].as_str().unwrap_or("")).is_empty() || m["events"].as_array().is_some_and(|e| !e.is_empty()));
    history
}

/// `stampClaudeMessages`: each message takes the turn of its record in the session's turn index,
/// and a message with no record there the turn before it, unless it is a prompt of its own.
pub(crate) fn stamp_claude_turns(transcript: &std::path::Path, messages: &mut [Value]) {
    let _ = crate::basic::turns::with_cached_scan(transcript, |scan| {
        let mut last: Option<(String, usize)> = None;
        for m in messages.iter_mut() {
            let own = m["sdkUuid"].as_str().filter(|u| !u.is_empty()).and_then(|u| scan.of_uuid.get(u)).map(|&i| (scan.turns[i].id.clone(), i + 1));
            if own.is_some() {
                last = own;
            } else if crate::basic::chat_reads::is_real_prompt_message(m) {
                last = None;
            }
            if let Some((turn, n)) = &last {
                m["turnId"] = json!(turn);
                m["turnN"] = json!(n);
            }
        }
    });
}

/// How many bytes a whole-history parse reads (`FULL_PARSE_MAX_BYTES`): past it, the newest this
/// many, and the older segments stay out of what it answers.
pub(crate) const FULL_PARSE_MAX_BYTES: u64 = 128 * 1024 * 1024;

/// `getFullMessages`: every segment of a Claude chat, read linearly from the file (the search index
/// asks for this, not the conversation the chat view shows), from `FULL_PARSE_MAX_BYTES` before the
/// end of a bigger transcript. The conversation when that parse finds nothing.
pub(crate) fn claude_full_messages(s: &Server, path: &std::path::Path, id: &str) -> Result<Vec<Value>, api::Failure> {
    let file = match crate::platform::open_regular_nofollow(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(api::bad(e.to_string())),
    };
    let meta = file.metadata().map_err(|e| api::bad(e.to_string()))?;
    if !meta.is_file() || s.protected.refuses(&meta).map_err(|e| api::bad(e.to_string()))? {
        return Err(api::Failure(axum::http::StatusCode::FORBIDDEN, "Protected file".into()));
    }
    let from = meta.len().saturating_sub(FULL_PARSE_MAX_BYTES);
    if from > 0 {
        plog!(Warn, "sdk", "[WARN] ", "getFullMessages: {id} transcript is over the full-parse bound — indexing from byte {from} on, older segments stay out of the index");
    }
    let session_dir = path.with_extension("");
    let options = crate::basic::jsonl_parse::Options { before_uuid: None, one_segment: false, session_dir: Some(&session_dir) };
    // A read that fails part way falls back to the conversation, as the reference's `catch` does: a
    // cut-short parse is never answered as the whole history.
    let parsed = crate::basic::jsonl_parse::window_lines(file, from, None).ok().and_then(|mut lines| {
        let parsed = crate::basic::jsonl_parse::parse_lines(&mut lines, &options);
        lines.finish().ok().map(|()| parsed)
    });
    if let Some(parsed) = parsed.filter(|p| !p.is_empty()) {
        return Ok(parsed.iter().map(crate::basic::jsonl_parse::Msg::to_value).collect());
    }
    claude_history(s, path, id)
}

/// `parseTranscriptConfig`: the first value of each input setting the transcript's records carry,
/// read until all five are found; null when none is.
/// Fed the lines of the same pass that parses the messages, so the settings and the messages come
/// from one opened file.
#[derive(Default)]
pub(crate) struct TranscriptConfig {
    config: serde_json::Map<String, Value>,
    done: bool,
}

impl TranscriptConfig {
    pub(crate) fn feed(&mut self, line: &str) {
        if self.done {
            return;
        }
        let config = &mut self.config;
        let trimmed = crate::basic::appearance::js_trim(line);
        if trimmed.is_empty() {
            return;
        }
        let Ok(record) = serde_json::from_str::<Value>(trimmed) else { return };
        for key in ["cwd", "gitBranch", "version", "permissionMode"] {
            if !config.contains_key(key) && record[key].is_string() {
                config.insert(key.into(), record[key].clone());
            }
        }
        if !config.contains_key("model") {
            // `e.message?.model ?? e.model`
            let model = if record["message"]["model"].is_null() { &record["model"] } else { &record["message"]["model"] };
            if model.as_str().is_some_and(|m| m != "<synthetic>") {
                config.insert("model".into(), model.clone());
            }
        }
        self.done = ["model", "cwd", "gitBranch", "version", "permissionMode"].iter().all(|k| config.get(*k).and_then(Value::as_str).is_some_and(|v| !v.is_empty()));
    }

    pub(crate) fn into_value(self) -> Value {
        if self.config.is_empty() { Value::Null } else { Value::Object(self.config) }
    }
}
/// A chat's messages as its own provider reads them (TS `getMessages`): Codex's rollout, Antigravity's and Cursor's stores, else Claude's transcript.
pub(crate) fn load_project_messages(s: &Server, path: &str, id: &str, provider_id: &str) -> Result<Vec<Value>, api::Failure> {
    match provider_id {
        "codex" => super::rollout::read(s, path, id),
        "antigravity" => {
            let db = crate::storage::open_known(&s.home, Some(s.db_id)).map_err(|e| api::Failure(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            crate::antigravity::history::load_history(&db, &s.home, id)
        }
        "cursor" => crate::cursor::load_history(id, Some(path)),
        _ => transcript(s, path, id),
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

pub(crate) fn last_assistant(s:&Server,path:&str,id:&str,provider:&str)->Result<Value,api::Failure>{
    let messages=load_project_messages(s,path,id,provider)?;
    Ok(messages.into_iter().rev().find(|m|m["role"]=="assistant" && m["content"].as_str().is_some_and(|text|!text.is_empty())).map(|m|m["content"].clone()).unwrap_or(Value::Null))
}
async fn read(
    State(s): State<Server>,
    Path((project, id)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> api::Reply {
    api::db(s.clone(),move|db|{
        let path=api::chat_project_path(db,&s.home,&project)?;
        // `readSessionHistory` resolves the id once (`resolveMigratedSession`, every rename followed) and reads, stamps and
        // versions the chat by what it resolved to; the provider rows below only say which provider reads it, by whether any
        // row of this project names it (a renamed chat has two: the one renamed to it and its own).
        let live=crate::basic::sessions::resolve_live_id(db,&id)?;
        // The provider of every row of this project that names the chat, by its own id or by its provider's id.
        let kinds:Vec<&str>={
            let mut st=db.prepare("SELECT s.id FROM chat_sessions s LEFT JOIN codex_sessions c ON c.id=s.id LEFT JOIN antigravity_sessions a ON a.id=s.id LEFT JOIN cursor_sessions u ON u.id=s.id WHERE coalesce(s.project,CASE WHEN s.id IN (SELECT id FROM internal_chats) THEN '__internal__' ELSE '__assistant__' END)=?1 AND (s.id=?2 OR c.thread_id=?2 OR a.acp_id=?2 OR u.cli_id=?2)")?;
            let rows=st.query_map(rusqlite::params![project,live],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            rows.iter().map(|row|crate::basic::sessions::row_provider(db,row)).collect()
        };
        let (codex_row,ag_row,cur_row)=(kinds.contains(&"codex"),kinds.contains(&"antigravity"),kinds.contains(&"cursor"));
        let assistant_codex = project == crate::assistant::sessions::PROJECT
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM assistant_sessions WHERE id IN (?1,?2) AND provider='codex')",
                [&id, &live],
                |r| r.get::<_, bool>(0),
            )?;
        let is_ag=ag_row || q.get("providerId").is_some_and(|v|v=="antigravity");
        let is_cur=cur_row || q.get("providerId").is_some_and(|v|v=="cursor");
        let is_codex=!is_ag && !is_cur && (codex_row || assistant_codex || q.get("providerId").is_some_and(|v|v=="codex"));
        // The id the provider knows the session by, which is also the one its fork tree is keyed by: the resolved id, never a
        // row's empty provider id, where the reference stops.
        let key=live.clone();
        let load=|db:&rusqlite::Connection,target:&str|->Result<Vec<Value>,api::Failure>{
            if is_ag {crate::antigravity::history::load_history(db, &s.home, target)}
            else if is_cur {crate::cursor::load_history(target, Some(&path))}
            else if is_codex {super::rollout::read(&s,&path,target)}
            else {transcript(&s,&path,target)}
        };
        let mut all=if is_codex {
            // `loadTurnLookup` → `resolveSessionTranscript` resolves the id once more: the same id, unless the first pass
            // stopped at its eighth rename or before a loop, when the turns are looked up under the id that follows.
            let turns=crate::basic::sessions::resolve_live_id(db,&key)?;
            if turns==key {super::rollout::read_stamped(&s,&path,&key)?} else {
                let mut all=super::rollout::read(&s,&path,&key)?;
                super::rollout::stamp_codex(&s,&path,&turns,&mut all);
                all
            }
        } else if is_ag || is_cur {load(db,&key)?} else {
            let mut all=transcript(&s,&path,&live)?;
            if let Ok(file)=transcript_path(&path,&live){stamp_claude_turns(&file,&mut all);}
            all
        };
        // `parseFullHistory`: forking re-timestamps the copied prefix, so the branch root's own times are laid over the
        // messages the two still share, up to the first that differs.
        if let Some(root)=super::branches::root_id(db,&key)?.filter(|r|*r!=key){
            let root_messages=load(db,&root).unwrap_or_default();
            for (m,r) in all.iter_mut().zip(root_messages.iter()){
                if r["role"]!=m["role"] || r["content"]!=m["content"] {break}
                match (m.as_object_mut(),r.get("timestamp")) {
                    (Some(o),Some(t))=>{o.insert("timestamp".into(),t.clone());}
                    (Some(o),None)=>{o.shift_remove("timestamp");}
                    _=>{}
                }
            }
        }
        let total=all.len();
        let index=|name:&str|q.get(name)?.parse::<f64>().ok().filter(|n|n.is_finite()).map(|n|n.max(0.0) as usize);
        let (mut start,mut end)=(0,total);
        if let Some(from)=index("from").filter(|n|*n<total||total==0){start=from.min(total);}
        else if let Some(limit)=index("limit").filter(|n|*n>0){
            end=index("before").unwrap_or(total).min(total);start=end.saturating_sub(limit);
            if start>0{start=(start.saturating_sub(limit)..=start).rev().find(|n|all[*n]["role"]=="user").unwrap_or(start);}
        }
        let text=|m:&Value|!crate::basic::appearance::js_trim(m["content"].as_str().unwrap_or("")).is_empty();
        // `isVisibleUser` / `isRendered`: what the client draws, which the ordinal and the fork anchor count.
        let visible_user=|m:&Value|m["role"]=="user"&&text(m);
        let rendered=|m:&Value|if m["role"]=="user"{visible_user(m)}else{text(m)||m["events"].as_array().is_some_and(|e|!e.is_empty())};
        let predecessor=all[..start].iter().rev().find(|m|rendered(m)).map(|m|if m["sdkUuid"].is_null(){m["id"].clone()}else{m["sdkUuid"].clone()});
        // The version map of the id the chat goes by now, and that id named when it was asked for by an older one, in the
        // reference's key order.
        let mut out=json!({"messages":all[start..end],"start":start,"total":total,"userOrdinalOffset":all[..start].iter().filter(|m|visible_user(m)).count(),"predecessorId":predecessor,"versionMap":super::branches::resolve_version_map(db,&live)?});
        if live!=id{out["canonicalSessionId"]=json!(live);}
        Ok(api::ok(out))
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

/// A Claude chat's title from its transcript, `dir` being the project folder it belongs to. With the SDK host on,
/// TS `getSessionInfoById(sessionId, dir)` without its DB overlay: the SDK's `getSessionInfo`, and for a session the
/// SDK does not find, `findMissingSessions`' title when the transcript is there. Off, the Rust port below.
pub(crate) fn claude_transcript_title(dir: Option<&str>, path: &std::path::Path) -> Option<String> {
    if !super::sdk_host::enabled() {
        return read_claude_transcript_title(path);
    }
    let id = path.file_stem()?.to_str()?;
    match super::sdk_host::session_info(id, dir) {
        Ok(Some(info)) => Some(super::sdk_host::info_title(&info).unwrap_or_else(|| "Chat".into())),
        Ok(None) => (dir.is_some() && path.is_file()).then(|| super::sdk_host::missing_session_title(path)),
        Err(e) => {
            plog!(Warn, "sdk", "[WARN] ", "session={id} getSessionInfo failed: {e}");
            None
        }
    }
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

/// The Claude part of a project's listing with the SDK host on: TS `listSessionsByDir(dir)` with no limit, i.e. every
/// session the SDK lists (`listAllSdkSessions`), then `findMissingSessions` for the transcripts in `transcripts` it
/// left out. Titles without the DB overlay (the caller lays `session_titles` over them, as TS does). A failed listing
/// is logged and lists nothing from disk, as TS falls back to its live sessions.
pub(crate) fn list_project_claude_sessions(project: &str, transcripts: &std::path::Path) -> Vec<(String, String, String)> {
    let listed = match super::sdk_host::list_all_sessions(project) {
        Ok(listed) => listed,
        Err(e) => {
            plog!(Warn, "sdk", "[WARN] ", "listSessions failed dir={project}: {e}");
            return Vec::new();
        }
    };
    let mut out: Vec<(String, String, String)> = listed
        .iter()
        .filter_map(|info| {
            let id = info["sessionId"].as_str()?.to_owned();
            let title = super::sdk_host::info_title(info).filter(|t| !t.is_empty()).unwrap_or_else(|| "Chat".into());
            Some((id, title, super::sdk_host::info_time(info)))
        })
        .collect();
    let known: std::collections::HashSet<String> = out.iter().map(|(id, _, _)| id.clone()).collect();
    let Ok(entries) = std::fs::read_dir(transcripts) else { return out };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|n| n.strip_suffix(".jsonl")) else { continue };
        if !crate::chat::sdk_host::is_lower_uuid(id) || known.contains(id) {
            continue;
        }
        let path = entry.path();
        if std::fs::metadata(&path).is_err() {
            continue;
        }
        out.push((id.to_owned(), super::sdk_host::missing_session_title(&path), super::sdk_host::file_time(&path)));
    }
    out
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
    fn transcript_config_keeps_what_some_records_name_and_null_for_none() {
        // `parseTranscriptConfig`: each field from the first record naming it, the model from
        // `message.model ?? model` but never `<synthetic>`, null when no record names any.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        std::fs::write(
            &path,
            concat!(
                "{\"type\":\"user\",\"cwd\":\"/p\"}\n",
                "\n",
                "not json\n",
                "{\"type\":\"assistant\",\"message\":{\"model\":\"<synthetic>\"},\"version\":\"2.1\"}\n",
                "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\"},\"model\":\"m1\",\"cwd\":\"/q\"}\n",
            ),
        )
        .unwrap();
        let config_of = |path: &Path| {
            let mut config = TranscriptConfig::default();
            std::fs::read_to_string(path).unwrap().split('\n').for_each(|l| config.feed(l));
            config.into_value()
        };
        assert_eq!(config_of(&path), json!({"cwd": "/p", "version": "2.1", "model": "m1"}));
        std::fs::write(&path, "{\"type\":\"user\"}\n").unwrap();
        assert_eq!(config_of(&path), Value::Null);
    }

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

    #[test]
    fn compactions_read_after_a_rename_skip_a_line_cut_by_the_old_offset() {
        // The host answered `from_byte` for the old file; the redactor renamed a new one in before `readCompactions`.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let boundary = r#"{"type":"system","subtype":"compact_boundary","uuid":"b0000000-0000-4000-8000-000000000001","parentUuid":null,"compactMetadata":{"trigger":"auto","preTokens":5000}}"#;
        let summary = r#"{"type":"user","uuid":"s0000000-0000-4000-8000-000000000002","parentUuid":"b0000000-0000-4000-8000-000000000001","isCompactSummary":true,"message":{"role":"user","content":"x"}}"#;
        let head = r#"{"type":"user","uuid":"u0000000-0000-4000-8000-000000000000","parentUuid":null,"message":{"role":"user","content":"hello"}}"#;
        let old = format!("{head}\n{boundary}\n{summary}\n");
        let from_byte = (head.len() + 1) as u64;
        std::fs::write(&path, &old).unwrap();
        // The new file has a longer first line, so the old offset falls inside it.
        let aside = dir.path().join("t.jsonl.new");
        std::fs::write(&aside, format!("{}\n{boundary}\n{summary}\n", head.replace("hello", "hello, redacted ******"))).unwrap();
        std::fs::rename(&aside, &path).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let found = super::super::claude_messages::compactions_from(&file, from_byte);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found.contains_key("s0000000-0000-4000-8000-000000000002"));
        // And an offset past the end (a shorter file renamed in) reads nothing, without an error.
        assert!(super::super::claude_messages::compactions_from(&file, 1 << 20).is_empty());
    }

    /// ppm/319: the SDK's messages carry no `thinkingDurationMs`, whether PPM's own reader answers them or the SDK
    /// host does, so a reload takes each block's seconds from the transcript by record uuid.
    #[test]
    fn a_reloaded_chat_says_how_long_each_thinking_block_took() {
        let dir = tempfile::tempdir().unwrap();
        let id = "5e550000-0000-4000-8000-000000000319";
        let path = dir.path().join(format!("{id}.jsonl"));
        let at = "2026-12-24T00:00:00.000Z";
        let record = |uuid: &str, parent: Option<&str>, kind: &str, message: Value| {
            json!({"type": kind, "uuid": uuid, "parentUuid": parent, "sessionId": id, "isSidechain": false, "timestamp": at, "message": message})
        };
        let user = record("u0000000-0000-4000-8000-000000000001", None, "user", json!({"role": "user", "content": "go"}));
        let block = |text: &str| json!({"id": "msg_1", "role": "assistant", "content": [{"type": "thinking", "thinking": text, "signature": "c2ln"}]});
        let mut first = record("a0000000-0000-4000-8000-000000000001", user["uuid"].as_str(), "assistant", block("weighing it"));
        first["thinkingDurationMs"] = json!(2400);
        let second = record("a0000000-0000-4000-8000-000000000002", first["uuid"].as_str(), "assistant", block("and again"));
        std::fs::write(&path, format!("{user}\n{first}\n{second}\n")).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let seconds = |history: Vec<Value>| -> Vec<(Value, Value)> {
            history
                .iter()
                .flat_map(|m| m["events"].as_array().cloned().unwrap_or_default())
                .filter(|e| e["type"] == "thinking")
                .map(|e| (e["content"].clone(), e["ms"].clone()))
                .collect()
        };
        let expected = vec![(json!("weighing it"), json!(2400)), (json!("and again"), Value::Null)];
        // PPM's own reader.
        let size = std::fs::metadata(&path).unwrap().len();
        let (own, from) = super::super::claude_messages::read_session_messages(&file, size, id).unwrap();
        assert_eq!(seconds(finish_claude_history(&path, &own, Some(&file), from)), expected);
        // The SDK host answers only these keys of a record.
        let host: Vec<Value> = [&user, &first, &second]
            .iter()
            .map(|r| json!({"type": r["type"], "uuid": r["uuid"], "session_id": id, "message": r["message"], "parent_tool_use_id": null, "timestamp": at}))
            .collect();
        assert_eq!(seconds(finish_claude_history(&path, &host, Some(&file), 0)), expected);
    }

    /// Corpus diff for step 2 (docs/design/sdk-host.md §6): every transcript under `PPM_RS_SDK_CORPUS` (a Claude
    /// config directory, read-only copies) read by the old Rust port and by the SDK host, messages and titles.
    /// `PPM_RS_SDK_CORPUS=<dir> cargo test -p ppm-server corpus_old_rust_vs_sdk_host -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn corpus_old_rust_vs_sdk_host() {
        let corpus = PathBuf::from(std::env::var("PPM_RS_SDK_CORPUS").expect("PPM_RS_SDK_CORPUS"));
        let report = std::env::var("PPM_RS_SDK_CORPUS_REPORT").map(PathBuf::from).unwrap_or_else(|_| std::env::temp_dir().join("sdk-host-corpus.txt"));
        // SAFETY: run alone (ignored, filtered); the host reads the corpus through this variable.
        unsafe { std::env::set_var("CLAUDE_CONFIG_DIR", &corpus) };
        std::env::set_current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("..")).unwrap();
        let home = tempfile::tempdir().unwrap();
        crate::chat::sdk_host::init(true, home.path().to_path_buf());
        let mut files: Vec<(PathBuf, String)> = Vec::new();
        for project in std::fs::read_dir(corpus.join("projects")).unwrap().flatten() {
            let Ok(entries) = std::fs::read_dir(project.path()) else { continue };
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if let Some(id) = name.strip_suffix(".jsonl").filter(|id| uuid::Uuid::parse_str(id).is_ok()) {
                    files.push((e.path(), id.to_owned()));
                }
            }
        }
        files.sort();
        let mut out = String::new();
        let (mut same, mut differ, mut old_total, mut new_total) = (0, 0, 0usize, 0usize);
        let started = std::time::Instant::now();
        for (path, id) in &files {
            let old = std::fs::File::open(path)
                .ok()
                .and_then(|f| {
                    let len = f.metadata().ok()?.len();
                    let (m, from) = super::super::claude_messages::read_session_messages(&f, len, id).ok()?;
                    Some(finish_claude_history(path, &m, Some(&f), from))
                })
                .unwrap_or_default();
            let new = claude_history_from_host(path, id);
            old_total += old.len();
            new_total += new.len();
            if old == new {
                same += 1;
            } else {
                differ += 1;
                let at = old.iter().zip(new.iter()).position(|(a, b)| a != b).unwrap_or(old.len().min(new.len()));
                out.push_str(&format!("MESSAGES {} old={} new={} first_diff_at={at}\n", path.display(), old.len(), new.len()));
                if let (Some(a), Some(b)) = (old.get(at), new.get(at)) {
                    let keys: Vec<&String> = a.as_object().unwrap().keys().filter(|k| a[k.as_str()] != b[k.as_str()]).collect();
                    out.push_str(&format!("    differing keys: {keys:?}\n"));
                }
            }
        }
        let messages_secs = started.elapsed().as_secs();
        // Titles: the SDK's listing of every project (TS `listSessions()` pages), and its fallback for the rest.
        let mut listed = std::collections::HashMap::new();
        let mut offset = 0;
        loop {
            let page = crate::chat::sdk_host::list_sessions(None, 200, offset).unwrap();
            let short = page.len() < 200;
            for info in page {
                listed.insert(info["sessionId"].as_str().unwrap().to_owned(), info);
            }
            offset += 200;
            if short {
                break;
            }
        }
        let (mut t_same, mut t_differ, mut t_missing, mut t_missing_differ) = (0, 0, 0, 0);
        for (path, id) in &files {
            let old = read_claude_transcript_title(path).unwrap_or_else(|| "Chat".into());
            let (new, missing) = match listed.get(id) {
                Some(info) => (crate::chat::sdk_host::info_title(info).filter(|t| !t.is_empty()).unwrap_or_else(|| "Chat".into()), false),
                None => (crate::chat::sdk_host::missing_session_title(path), true),
            };
            let old = crate::chat::sessions::session_title_without_context(&old);
            let new = crate::chat::sessions::session_title_without_context(&new);
            match (old == new, missing) {
                (true, false) => t_same += 1,
                (false, false) => {
                    t_differ += 1;
                    out.push_str(&format!("TITLE {} old={old:?} new={new:?}\n", path.display()));
                }
                (eq, true) => {
                    t_missing += 1;
                    if !eq {
                        t_missing_differ += 1;
                        out.push_str(&format!("TITLE-NOT-LISTED {} old={old:?} new={new:?}\n", path.display()));
                    }
                }
            }
        }
        let summary = format!(
            "{} transcripts; messages: {same} same, {differ} differ (old {old_total} vs host {new_total} messages, {messages_secs}s); \
             titles listed by the SDK: {t_same} same, {t_differ} differ; not listed by the SDK: {t_missing} ({t_missing_differ} differ)\n",
            files.len()
        );
        out.insert_str(0, &summary);
        std::fs::write(&report, &out).unwrap();
        println!("{summary}report: {}", report.display());
    }
}
