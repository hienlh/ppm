use crate::{api, Server};
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

pub(crate) fn sessions_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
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

pub(super) fn localize(server:&Server, home:&Path, cwd:&Path, id:&str)->std::io::Result<()>{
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
        let mut file=fs::File::options().read(true).custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32).open(&path)?;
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
                    return Ok(msgs);
                }
            }
        }
    }
    let Some(root) = sessions_root() else {
        return Ok(vec![]);
    };
    parse(server, &root, project, id, None, 0)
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
    let f = fs::File::options()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(&path)
        .map_err(|e| api::bad(e.to_string()))?;
    let meta = f.metadata().map_err(|e| api::bad(e.to_string()))?;
    if !meta.is_file() || server.protected.refuses(&meta).unwrap_or(true) {
        return Err(api::Failure(
            axum::http::StatusCode::FORBIDDEN,
            "Protected file".into(),
        ));
    }
    if meta.len() > 50 * 1024 * 1024 {
        return Err(api::Failure(
            axum::http::StatusCode::PAYLOAD_TOO_LARGE,
            "Transcript exceeds 50 MiB".into(),
        ));
    }
    let mut out = vec![];
    let mut events = vec![];
    let mut checked = false;
    let mut turn = String::new();
    let mut turns = Vec::<String>::new();
    let mut explicit = false;
    let mut ordinal = 0;
    let mut buf = String::new();
    let mut lines = BufReader::new(f.take(meta.len()));
    let mut n = 0;
    loop {
        buf.clear();
        if lines
            .read_line(&mut buf)
            .map_err(|e| api::bad(e.to_string()))?
            == 0
            || !buf.ends_with('\n')
        {
            break;
        }
        n += 1;
        let Ok(v) = serde_json::from_str::<Value>(&buf) else {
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
                turn = format!("u:L{n:07}");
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
