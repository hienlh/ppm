use crate::{api, Server};
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

pub(crate) fn sessions_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)?;
    let configured = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .filter(|p| !p.components().any(|v| v.as_os_str() == ".ppm"));
    let root = configured
        .unwrap_or_else(|| home.join(".codex"))
        .join("sessions")
        .canonicalize()
        .ok()?;
    (!root.components().any(|v| v.as_os_str() == ".ppm")).then_some(root)
}
/// The rollout file of a Codex thread, or None.
pub(crate) fn find(id: &str) -> Option<PathBuf> {
    locate(&sessions_root()?, id)
}
fn locate(root: &Path, id: &str) -> Option<PathBuf> {
    uuid::Uuid::parse_str(id).ok()?;
    let suffix = format!("-{id}.jsonl");
    ignore::WalkBuilder::new(root)
        .standard_filters(false)
        .follow_links(false)
        .build()
        .flatten()
        .find(|e| {
            e.file_type().is_some_and(|t| t.is_file())
                && e.file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with("rollout-") && n.ends_with(&suffix))
        })
        .map(|e| e.into_path())
}

pub(crate) fn localize(server:&Server, home:&Path, cwd:&Path, id:&str)->std::io::Result<()>{
    use std::io::{self,Seek};
    let pool=server.home.join("codex-accounts").canonicalize()?;
    let target=home.canonicalize()?;
    if target.parent()!=Some(pool.as_path()){return Err(io::Error::other("Invalid Codex account home"))}
    let mut homes=vec![target.clone()];
    for entry in fs::read_dir(&pool)?{
        let entry=entry?;
        if entry.file_type()?.is_dir() && entry.path()!=target{homes.push(entry.path())}
    }
    for source in homes{
        let root=source.join("sessions");
        if root.canonicalize().ok().as_ref()!=Some(&root){continue}
        let Some(path)=locate(&root,id) else{continue};
        let mut file=crate::platform::open_regular_nofollow(&path)?;
        let meta=file.metadata()?;
        if !meta.is_file() || server.protected.refuses(&meta).unwrap_or(true){continue}
        let mut line=String::new();
        BufReader::new((&mut file).take(1024*1024)).read_line(&mut line)?;
        let Ok(first)=serde_json::from_str::<Value>(&line)else{continue};
        if first["type"]!="session_meta" || first["payload"]["id"]!=id || first["payload"]["cwd"].as_str().map(Path::new)!=Some(cwd){continue}
        if source==target{return Ok(())}
        let destination=target.join("sessions").join(path.strip_prefix(&root).map_err(io::Error::other)?);
        let parent=destination.parent().unwrap();
        let mut directory=target.clone();
        for part in parent.strip_prefix(&target).unwrap().components(){
            directory.push(part);
            match fs::create_dir(&directory){Err(e) if e.kind()==io::ErrorKind::AlreadyExists=>{},result=>result?}
            if !fs::symlink_metadata(&directory)?.is_dir(){return Err(io::Error::other("Invalid transcript directory"))}
        }
        file.rewind()?;
        let mut copy=tempfile::NamedTempFile::new_in(parent)?;
        io::copy(&mut file,&mut copy)?;
        copy.persist_noclobber(destination).map_err(|e|e.error)?;
        return Ok(())
    }
    Err(io::Error::other(format!("Cannot resume Codex session {id}: its transcript was not found in the available account homes for this project. Restore the original account/transcript and retry, or explicitly open a new chat.")))
}
fn text(v: &Value) -> String {
    v.as_str().map(str::to_owned).unwrap_or_else(|| {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| p["text"].as_str())
            .collect()
    })
}
pub fn read(server: &Server, project: &str, id: &str) -> Result<Vec<Value>, api::Failure> {
    read_located(server, project, id).map(|(messages, _)| messages)
}

/// The history as the chat tab reads it (`readSessionHistory`): each message given the turn a person
/// sees, by its native turn id in the rollout's turn index (`stampCodexMessages`).
pub(crate) fn read_stamped(server: &Server, project: &str, id: &str) -> Result<Vec<Value>, api::Failure> {
    use crate::tab_tools::codex_turns;
    let (mut messages, path) = read_located(server, project, id)?;
    if path.is_none() {
        return Ok(messages);
    }
    // `loadTurnLookup` → `resolveSessionTranscript`: the index answers only for a rollout this project
    // owns (`assertSessionInProject`), looked up in the accounts' homes and `homedir()/.codex/sessions`
    // (`codexSessionsDirs`, which does not read `CODEX_HOME`); any other history is left as the
    // parser shaped it.
    let home_sessions = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .and_then(|h| PathBuf::from(h).join(".codex").join("sessions").canonicalize().ok());
    let Some(owned) = codex_turns::owned_rollout(&server.home, home_sessions, project, id) else { return Ok(messages) };
    let Ok(stamps) = codex_turns::turn_stamps(&owned) else { return Ok(messages) };
    for m in messages.iter_mut() {
        if m["synthetic"] == true {
            if let Some(o) = m.as_object_mut() {
                o.remove("turnId");
                o.remove("turnN");
            }
            continue;
        }
        if let Some((turn, n)) = m["turnId"].as_str().and_then(|t| stamps.get(t)).cloned() {
            m["turnId"] = json!(turn);
            m["turnN"] = json!(n);
        }
    }
    Ok(messages)
}

/// The messages and the rollout they were read from: the first account home, in order, then the
/// Codex home, whose rollout answers any.
fn read_located(server: &Server, project: &str, id: &str) -> Result<(Vec<Value>, Option<PathBuf>), api::Failure> {
    if let Ok(pool) = server.home.join("codex-accounts").canonicalize() {
        if let Ok(entries) = fs::read_dir(&pool) {
            let mut dirs: Vec<PathBuf> = entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path().join("sessions"))
                .collect();
            dirs.sort();
            for root in dirs {
                if root.canonicalize().ok().as_ref() != Some(&root) {
                    continue;
                }
                let msgs = parse(server, &root, project, id, None, 0)?;
                if !msgs.is_empty() {
                    return Ok((msgs, locate(&root, id)));
                }
            }
        }
    }
    let Some(root) = sessions_root() else {
        return Ok((vec![], None));
    };
    let msgs = parse(server, &root, project, id, None, 0)?;
    let path = (!msgs.is_empty()).then(|| locate(&root, id)).flatten();
    Ok((msgs, path))
}
fn parse(
    server: &Server,
    root: &Path,
    project: &str,
    id: &str,
    parent: Option<&str>,
    depth: usize,
) -> Result<Vec<Value>, api::Failure> {
    if depth > 4 {
        return Ok(vec![]);
    }
    let Some(path) = locate(root, id) else {
        return Ok(vec![]);
    };
    let f = crate::platform::open_regular_nofollow(&path)
        .map_err(|e| api::bad(e.to_string()))?;
    let meta = f.metadata().map_err(|e| api::bad(e.to_string()))?;
    if !meta.is_file() || server.protected.refuses(&meta).unwrap_or(true) {
        return Err(api::Failure(
            axum::http::StatusCode::FORBIDDEN,
            "Protected file".into(),
        ));
    }
    // No bound on the file, as in the reference: it is read a line at a time, and the messages kept
    // restart at every compaction, so memory follows the newest segment rather than the file.
    let mut out = vec![];
    let mut events = vec![];
    let mut checked = false;
    let mut turn = String::new();
    let mut turns = Vec::<String>::new();
    let mut explicit = false;
    let mut ordinal = 0;
    let mut raw = Vec::new();
    let mut lines = BufReader::new(f.take(meta.len()));
    let mut n = 0;
    loop {
        raw.clear();
        // Bytes, decoded with replacement like the reference's `readFile(…, "utf8")`: one bad byte
        // in a long rollout must not fail the whole read.
        if lines
            .read_until(b'\n', &mut raw)
            .map_err(|e| api::bad(e.to_string()))?
            == 0
            || raw.last() != Some(&b'\n')
        {
            break;
        }
        let decoded = String::from_utf8_lossy(&raw);
        // The reference numbers the non-blank lines from 0 (`completeLines`), and an implicit
        // turn is named by its prompt's number (`u:L…`).
        if crate::basic::appearance::js_trim(&decoded).is_empty() {
            continue;
        }
        let line_no = n;
        n += 1;
        let Ok(v) = serde_json::from_str::<Value>(&decoded) else {
            continue;
        };
        let p = &v["payload"];
        if !checked {
            if v["type"] != "session_meta" {
                continue;
            }
            if p["id"] != id
                || p["cwd"].as_str() != Some(project)
                || p["parent_thread_id"].as_str() != parent
            {
                return Ok(vec![]);
            }
            checked = true;
            continue;
        }
        if v["type"] == "compacted" {
            out.clear();
            events.clear();
            continue;
        }
        if v["type"] != "event_msg" {
            continue;
        }
        let (role, mut content) = match p["type"].as_str() {
            Some("task_started") => {
                turn = p["turn_id"].as_str().unwrap_or("").to_owned();
                turns.push(turn.clone());
                explicit = true;
                continue;
            }
            Some("task_complete" | "turn_aborted") => {
                explicit = false;
                continue;
            }
            Some("thread_rolled_back") => {
                let count = p["num_turns"].as_u64().unwrap_or(0) as usize;
                turns.truncate(turns.len().saturating_sub(count));
                out.retain(|m: &Value| {
                    m["turnId"]
                        .as_str()
                        .is_none_or(|id| turns.iter().any(|s| s == id))
                });
                turn = turns.last().cloned().unwrap_or_default();
                events.clear();
                explicit = false;
                continue;
            }
            Some("user_message") => ("user", text(&p["message"])),
            Some("agent_message") => ("assistant", text(&p["message"])),
            Some("item_completed") => {
                let item = &p["item"];
                match item["type"].as_str() {
                    Some("UserMessage") => ("user", text(&item["content"])),
                    Some("AgentMessage") => ("assistant", text(&item["content"])),
                    Some("SubAgentActivity") => {
                        if let Some(child) = item["agent_thread_id"].as_str() {
                            let nested = parse(server, root, project, child, Some(id), depth + 1)?;
                            let label = item["agent_path"].as_str().unwrap_or("subagent");
                            let card = format!("subagent-{child}");
                            if matches!(item["kind"].as_str(), Some("completed" | "failed")) {
                                let report = nested
                                    .iter()
                                    .rev()
                                    .find(|m| m["role"] == "assistant")
                                    .and_then(|m| m["content"].as_str())
                                    .map(str::to_owned)
                                    .unwrap_or_else(|| format!("{label} finished"));
                                events.push(
                                    json!({"type":"tool_result","toolUseId":card,"output":report}),
                                );
                            } else {
                                let mut call = json!({"type":"tool_use","tool":"Agent","input":{"description":label},"toolUseId":card});
                                if !nested.is_empty() {
                                    call["transcriptAvailable"] = json!(true);
                                    call["children"] = json!(nested
                                        .iter()
                                        .flat_map(|m| m["events"]
                                            .as_array()
                                            .cloned()
                                            .unwrap_or_else(|| vec![
                                                json!({"type":"text","content":m["content"]})
                                            ]))
                                        .collect::<Vec<_>>());
                                }
                                events.push(call);
                            }
                        }
                        continue;
                    }
                    _ => continue,
                }
            }
            _ => continue,
        };
        if content.is_empty() {
            continue;
        }
        if role == "user" {
            if let Some(body) = content.strip_prefix("<ppm-shared-context>\n") {
                content = body
                    .split_once("</ppm-shared-context>\n\n")
                    .map(|(_, s)| s.to_owned())
                    .unwrap_or_default();
            }
            if !explicit {
                turn = format!("u:L{line_no:07}");
                turns.push(turn.clone());
            }
        }
        let mut msg = json!({"id":format!("rollout-{ordinal}"),"role":role,"content":content,"timestamp":v["timestamp"]});
        if !turn.is_empty() {
            msg["turnId"] = json!(turn);
        }
        if role == "assistant" && !events.is_empty() {
            events.push(json!({"type":"text","content":content}));
            msg["events"] = json!(std::mem::take(&mut events));
        }
        out.push(msg);
        ordinal += 1;
    }
    Ok(out)
}

fn strip_trailing_tagged_block<'a>(content: &'a str, start: &str, end: &str) -> (&'a str, bool) {
    if !content.ends_with(end) {
        return (content, false);
    }
    let Some(at) = content.rfind(start) else {
        return (content, false);
    };
    if at + start.len() > content.len() - end.len() {
        return (content, false);
    }
    (&content[..at], true)
}

/// Strips structured PPM blocks appended/prepended to a user message in TS `decodeMessageBlocks`
/// order (`reply` → `turnrefs` → `taskref` → `from-session` → `assistant-provenance` →
/// `card-context` → `user-words` → `schedule-run` → `voice-hints`).
pub(crate) fn strip_message_blocks(text: &str) -> String {
    let (after_reply, _) = crate::assistant::provenance::decode_reply(text);
    let (after_refs, _) = crate::tab_tools::decode_turn_refs(after_reply);
    let (after_tasks, _) = strip_trailing_tagged_block(
        &after_refs,
        "\n\n<ppm-taskref-v1>\n",
        "\n</ppm-taskref-v1>",
    );
    let (after_from, had_from) = strip_trailing_tagged_block(
        after_tasks,
        "\n\n<ppm-from-session-v1>\n",
        "\n</ppm-from-session-v1>",
    );
    let after_prov = if had_from {
        strip_trailing_tagged_block(
            after_from,
            "\n\n<ppm-assistant-provenance-v1>\n",
            "\n</ppm-assistant-provenance-v1>",
        )
        .0
    } else {
        after_from
    };
    let (after_words, had_words) = if !had_from {
        let (after_card, _) = strip_trailing_tagged_block(
            after_prov,
            "\n\n<ppm-card-context-v1>\n",
            "\n</ppm-card-context-v1>",
        );
        strip_trailing_tagged_block(
            after_card,
            "\n\n<ppm-user-words-v1>\n",
            "\n</ppm-user-words-v1>",
        )
    } else {
        (after_prov, false)
    };
    let (after_run, had_run) = if !had_from && !had_words {
        if let Some(rest) = after_words.strip_prefix("<ppm-schedule-run-v1>\n") {
            if let Some((_, body)) = rest.split_once("\n</ppm-schedule-run-v1>\n\n") {
                (body, true)
            } else {
                (after_words, false)
            }
        } else {
            strip_trailing_tagged_block(
                after_words,
                "\n\n<ppm-schedule-run-v1>\n",
                "\n</ppm-schedule-run-v1>",
            )
        }
    } else {
        (after_words, false)
    };
    let final_body = if !had_from && !had_words && !had_run {
        crate::speech::voice_hints::decode_voice_hints(after_run).0
    } else {
        after_run
    };
    final_body.to_owned()
}

fn plain_codex_path(raw: &str) -> String {
    let trimmed = raw.trim();
    let decoded = if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("file://") {
        url::Url::parse(trimmed)
            .ok()
            .and_then(|u| u.to_file_path().ok())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| trimmed[7..].to_owned())
    } else {
        trimmed.to_owned()
    };
    crate::platform::strip_windows_verbatim(&decoded)
}

pub(crate) fn normalize_cwd_for_match(raw: &str) -> String {
    let plain = plain_codex_path(raw);
    let resolved = fs::canonicalize(&plain)
        .map(|p| crate::platform::strip_windows_verbatim(&p.to_string_lossy()))
        .unwrap_or(plain);
    let unified = resolved.replace('\\', "/");
    let trimmed = if unified.len() > 1 {
        unified.trim_end_matches('/')
    } else {
        unified.as_str()
    };
    #[cfg(windows)]
    {
        trimmed.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        trimmed.to_owned()
    }
}

/// Returns every Codex sessions directory PPM searches: managed `codex-accounts/*/sessions`,
/// `$CODEX_HOME/sessions`, and the ambient `~/.codex/sessions`.
pub(crate) fn codex_session_roots(ppm_home: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if let Ok(pool) = ppm_home.join("codex-accounts").canonicalize() {
        if let Ok(entries) = fs::read_dir(&pool) {
            let mut dirs: Vec<PathBuf> = entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path().join("sessions"))
                .collect();
            dirs.sort();
            for root in dirs {
                if root.canonicalize().ok().as_ref() == Some(&root) && seen.insert(root.clone()) {
                    roots.push(root);
                }
            }
        }
    }
    if let Some(root) = sessions_root() {
        if seen.insert(root.clone()) {
            roots.push(root);
        }
    }
    // TS `codexSessionsDirs` always includes `~/.codex/sessions` even when `CODEX_HOME` points elsewhere.
    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
    {
        if let Ok(ambient) = home.join(".codex").join("sessions").canonicalize() {
            if !ambient.components().any(|v| v.as_os_str() == ".ppm") && seen.insert(ambient.clone()) {
                roots.push(ambient);
            }
        }
    }
    roots
}

/// Reads only the opening `session_meta` record from a rollout file (bounded to 512 KiB).
/// Returns `(thread_id, cwd, has_parent_thread_id)`.
fn read_rollout_meta(path: &Path) -> Option<(String, String, bool)> {
    const MAX_META_SCAN_BYTES: u64 = 512 * 1024;
    let file = crate::platform::open_regular_nofollow(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut reader = BufReader::new(file.take(MAX_META_SCAN_BYTES));
    let mut line = String::new();
    for _ in 0..32 {
        line.clear();
        let n = reader.read_line(&mut line).ok()?;
        if n == 0 || !line.ends_with('\n') {
            break;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if v["type"] == "session_meta" {
            let p = &v["payload"];
            let id = p["id"].as_str()?.trim();
            if id.is_empty() {
                return None;
            }
            let cwd = p["cwd"].as_str().unwrap_or("").to_owned();
            let has_parent = p["parent_thread_id"]
                .as_str()
                .is_some_and(|s| !s.is_empty());
            return Some((id.to_owned(), cwd, has_parent));
        }
    }
    None
}

/// Indexes all non-subagent Codex rollouts matching any of `cwds` in a single filesystem pass.
/// Returns a map keyed by `(normalized_cwd, thread_id)` -> newest rollout path.
pub(crate) fn index_rollouts_for_cwds(
    ppm_home: &Path,
    cwds: &[&str],
) -> std::collections::HashMap<(String, String), PathBuf> {
    let want: std::collections::HashSet<String> =
        cwds.iter().map(|c| normalize_cwd_for_match(c)).collect();
    let mut out: std::collections::HashMap<(String, String), (std::time::SystemTime, PathBuf)> =
        std::collections::HashMap::new();
    for root in codex_session_roots(ppm_home) {
        for entry in ignore::WalkBuilder::new(&root)
            .standard_filters(false)
            .follow_links(false)
            .build()
            .flatten()
        {
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let Some(fname) = entry.file_name().to_str() else {
                continue;
            };
            if !fname.starts_with("rollout-") || !fname.ends_with(".jsonl") {
                continue;
            }
            let path = entry.into_path();
            let Some((id, cwd, has_parent)) = read_rollout_meta(&path) else {
                continue;
            };
            if has_parent || cwd.is_empty() {
                continue;
            }
            let norm_cwd = normalize_cwd_for_match(&cwd);
            if !want.contains(&norm_cwd) {
                continue;
            }
            let mtime = fs::metadata(&path)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            match out.entry((norm_cwd, id)) {
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert((mtime, path));
                }
                std::collections::hash_map::Entry::Occupied(mut o) => {
                    if mtime >= o.get().0 {
                        o.insert((mtime, path));
                    }
                }
            }
        }
    }
    out.into_iter().map(|(k, (_, p))| (k, p)).collect()
}

/// Indexes all non-subagent Codex rollouts matching `project_cwd` in one pass.
#[cfg(test)]
pub(crate) fn index_project_rollouts(
    ppm_home: &Path,
    project_cwd: &str,
) -> std::collections::HashMap<String, PathBuf> {
    index_rollouts_for_cwds(ppm_home, &[project_cwd])
        .into_iter()
        .map(|((_, id), path)| (id, path))
        .collect()
}

/// Indexes all non-subagent Codex rollouts across all projects in one pass (used by the snapshot importer).
pub(crate) fn index_all_rollouts(ppm_home: &Path) -> std::collections::HashMap<String, PathBuf> {
    let mut out: std::collections::HashMap<String, (std::time::SystemTime, PathBuf)> =
        std::collections::HashMap::new();
    for root in codex_session_roots(ppm_home) {
        for entry in ignore::WalkBuilder::new(&root)
            .standard_filters(false)
            .follow_links(false)
            .build()
            .flatten()
        {
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let Some(fname) = entry.file_name().to_str() else {
                continue;
            };
            if !fname.starts_with("rollout-") || !fname.ends_with(".jsonl") {
                continue;
            }
            let path = entry.into_path();
            let Some((id, _, has_parent)) = read_rollout_meta(&path) else {
                continue;
            };
            if has_parent {
                continue;
            }
            let mtime = fs::metadata(&path)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            match out.entry(id) {
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert((mtime, path));
                }
                std::collections::hash_map::Entry::Occupied(mut o) => {
                    if mtime >= o.get().0 {
                        o.insert((mtime, path));
                    }
                }
            }
        }
    }
    out.into_iter().map(|(k, (_, p))| (k, p)).collect()
}

fn truncate_utf16_ellipsis(s: &str, max_units: usize) -> String {
    if s.encode_utf16().count() <= max_units {
        return s.to_owned();
    }
    let keep = max_units.saturating_sub(1);
    let mut out = String::new();
    let mut units = 0usize;
    for ch in s.chars() {
        let len = ch.len_utf16();
        if units + len > keep {
            break;
        }
        out.push(ch);
        units += len;
    }
    out.push('…');
    out
}

fn format_rollout_title(raw: &str) -> Option<String> {
    let stripped = strip_message_blocks(&crate::basic::turns::strip_shared_context(raw));
    let flat = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.is_empty() {
        return None;
    }
    Some(truncate_utf16_ellipsis(&flat, 80))
}

fn rollout_user_item_text(item: &Value) -> Option<String> {
    if item["type"].as_str() != Some("UserMessage") {
        return None;
    }
    let content = &item["content"];
    let mut body = crate::basic::turns::strip_shared_context(&text(content));
    let mut paths = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for part in content.as_array().into_iter().flatten() {
        if !matches!(part["type"].as_str(), Some("local_image" | "localImage")) {
            continue;
        }
        let Some(raw_p) = part["path"].as_str() else {
            continue;
        };
        let p = plain_codex_path(raw_p);
        if p.is_empty() || !seen.insert(p.clone()) {
            continue;
        }
        if !body.contains(&format!(": {p}]")) && !body.contains(&format!("\n{p}\n")) {
            paths.push(p);
        }
    }
    if !paths.is_empty() {
        let prefix = paths
            .into_iter()
            .map(|p| format!("[Attached image (contents included in this message): {p}]"))
            .collect::<Vec<_>>()
            .join("\n\n");
        body = if body.is_empty() {
            prefix
        } else {
            format!("{prefix}\n\n{body}")
        };
    }
    (!body.is_empty()).then_some(body)
}

/// Extracts the first user prompt title from a Codex rollout file, mirroring TS
/// `codex-rollout-header.ts:readRolloutHeader(..., { withTitle: true })`.
pub(crate) fn read_rollout_title(path: &Path) -> Option<String> {
    const MAX_TITLE_SCAN_BYTES: u64 = 4 * 1024 * 1024;
    const TITLE_SCAN_LINES: usize = 2000;
    let file = crate::platform::open_regular_nofollow(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut reader = BufReader::new(file.take(MAX_TITLE_SCAN_BYTES));
    let mut line = String::new();
    let mut saw_meta = false;
    let mut scanned = 0usize;
    loop {
        line.clear();
        let n = reader.read_line(&mut line).ok()?;
        if n == 0 || !line.ends_with('\n') {
            break;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let p = &v["payload"];
        if v["type"] == "session_meta" && !saw_meta {
            saw_meta = true;
            if p["parent_thread_id"].as_str().is_some_and(|s| !s.is_empty()) {
                return None;
            }
            continue;
        }
        if !saw_meta || v["type"] != "event_msg" {
            continue;
        }
        scanned += 1;
        if scanned > TITLE_SCAN_LINES {
            break;
        }
        match p["type"].as_str() {
            Some("user_message") => {
                if let Some(msg) = p["message"].as_str() {
                    if let Some(title) = format_rollout_title(msg) {
                        return Some(title);
                    }
                }
            }
            Some("item_completed") => {
                if let Some(raw) = rollout_user_item_text(&p["item"]) {
                    if let Some(title) = format_rollout_title(&raw) {
                        return Some(title);
                    }
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_rollout_title_strips_context_and_blocks_and_truncates() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("rollout-test.jsonl");
        let shared = "<ppm-shared-context>\nproject rules\n</ppm-shared-context>\n\nFix   the\nlogin bug\n\n<ppm-from-session-v1>\nFrom chat\n{}\n</ppm-from-session-v1>";
        let lines = format!(
            "{}\n{}\n",
            json!({"type":"session_meta","payload":{"id":"t1","cwd":"/work/demo"}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":shared}}),
        );
        fs::write(&p, lines).unwrap();
        assert_eq!(read_rollout_title(&p).as_deref(), Some("Fix the login bug"));

        let long_msg = "a".repeat(90);
        let p2 = tmp.path().join("rollout-long.jsonl");
        let lines2 = format!(
            "{}\n{}\n",
            json!({"type":"session_meta","payload":{"id":"t2","cwd":"/work/demo"}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"UserMessage","content":[{"type":"text","text":long_msg}]}}}),
        );
        fs::write(&p2, lines2).unwrap();
        assert_eq!(
            read_rollout_title(&p2).as_deref(),
            Some(format!("{}…", "a".repeat(79)).as_str())
        );
    }

    #[test]
    fn index_project_rollouts_filters_cwd_and_subagents() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        let other = tmp.path().join("other");
        fs::create_dir_all(&proj).unwrap();
        fs::create_dir_all(&other).unwrap();
        let ppm_home = tmp.path().join("ppm");
        let sess_dir = ppm_home.join("codex-accounts").join("acct1").join("sessions").join("2026");
        fs::create_dir_all(&sess_dir).unwrap();

        let id_ok = "11111111-1111-4111-8111-111111111111";
        let id_sub = "22222222-2222-4222-8222-222222222222";
        let id_other = "33333333-3333-4333-8333-333333333333";
        fs::write(
            sess_dir.join(format!("rollout-2026-{id_ok}.jsonl")),
            format!("{}\n", json!({"type":"session_meta","payload":{"id":id_ok,"cwd":proj.to_string_lossy()}})),
        ).unwrap();
        fs::write(
            sess_dir.join(format!("rollout-2026-{id_sub}.jsonl")),
            format!("{}\n", json!({"type":"session_meta","payload":{"id":id_sub,"cwd":proj.to_string_lossy(),"parent_thread_id":id_ok}})),
        ).unwrap();
        fs::write(
            sess_dir.join(format!("rollout-2026-{id_other}.jsonl")),
            format!("{}\n", json!({"type":"session_meta","payload":{"id":id_other,"cwd":other.to_string_lossy()}})),
        ).unwrap();

        let indexed = index_project_rollouts(&ppm_home, &proj.to_string_lossy());
        assert!(indexed.contains_key(id_ok));
        assert!(!indexed.contains_key(id_sub));
        assert!(!indexed.contains_key(id_other));
    }
}
