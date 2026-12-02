use super::*;
use axum::extract::Query;
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    time::SystemTime,
};

fn projects(s: &Server) -> Result<Option<Project>, api::Failure> {
    let base = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|s| PathBuf::from(s).join(".claude")))
        .ok_or_else(|| api::bad("Claude config directory unavailable"))?;
    match Project::open(
        base.join("projects"),
        &s.home,
        "projects",
        s.protected.clone(),
    ) {
        Ok(root) => Ok(Some(root.confined())),
        Err(e) if e.0 == StatusCode::NOT_FOUND => Ok(None),
        Err(e) => Err(e),
    }
}

struct Member {
    file: File,
    mtime: SystemTime,
    meta: Value,
}
fn members(
    root: &Project,
    team: &str,
    project: Option<&String>,
) -> Result<HashMap<String, Member>, api::Failure> {
    let preferred = project.map(|p| p.replace(['/', '\\', ':', '.'], "-"));
    let mut slugs: Vec<_> = entries(root, ".")?
        .into_iter()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    slugs.sort();
    if let Some(p) = preferred {
        slugs.retain(|s| s != &p);
        slugs.insert(0, p);
    }
    let mut found = HashMap::<String, Member>::new();
    for slug in slugs {
        match root.file(&format!("{slug}/{team}.jsonl")) {
            Err(e) if e.0 == StatusCode::NOT_FOUND => continue,
            Err(e) => return Err(e),
            Ok(_) => {}
        }
        let dir = format!("{slug}/{team}/subagents");
        for entry in entries(root, &dir)? {
            let leaf = entry.file_name();
            let Some(stem) = leaf.to_str().and_then(|s| s.strip_suffix(".meta.json")) else {
                continue;
            };
            let Some(meta) = json_file(root, &format!("{dir}/{stem}.meta.json"))? else {
                continue;
            };
            let Some(name) = meta["name"].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            let file = match root.file(&format!("{dir}/{stem}.jsonl")) {
                Ok(f) => f,
                Err(e) if e.0 == StatusCode::NOT_FOUND => continue,
                Err(e) => return Err(e),
            };
            let mtime = file
                .metadata()
                .and_then(|m| m.modified())
                .map_err(io_error)?;
            if found.get(name).is_none_or(|entry| entry.mtime < mtime) {
                found.insert(name.into(), Member { file, mtime, meta });
            }
        }
        break;
    }
    Ok(found)
}
fn io_error(e: std::io::Error) -> api::Failure {
    api::Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

const LIMIT: u64 = 50 * 1024 * 1024;
fn range(file: &mut File, offset: u64, size: u64) -> Result<Vec<u8>, api::Failure> {
    if size > LIMIT {
        return Err(api::Failure(
            StatusCode::PAYLOAD_TOO_LARGE,
            "File too large (>50MB)".into(),
        ));
    }
    file.seek(SeekFrom::Start(offset)).map_err(io_error)?;
    let mut bytes = Vec::new();
    file.take(size).read_to_end(&mut bytes).map_err(io_error)?;
    Ok(bytes)
}

fn events(line: &[u8], out: &mut Vec<Value>) {
    let Ok(v) = serde_json::from_slice::<Value>(line) else {
        return;
    };
    let assistant = v["type"] == "assistant";
    if (!assistant && v["type"] != "user")
        || v["isApiErrorMessage"] == true
        || v["error"].is_string()
    {
        return;
    }
    let Some(blocks) = v["message"]["content"].as_array() else {
        return;
    };
    static SYNTHETIC: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new("(?i)Failed to authenticate|API Error: 40[13]|hit your limit|rate.?limit")
            .unwrap()
    });
    if v["message"]["model"] == "<synthetic>"
        && blocks.iter().any(|b| {
            b["type"] == "text" && b["text"].as_str().is_some_and(|s| SYNTHETIC.is_match(s))
        })
    {
        return;
    }
    if assistant
        && blocks.iter().all(|b| {
            b["type"] == "text"
                && b["text"]
                    .as_str()
                    .is_some_and(|s| s.trim() == "No response requested.")
        })
    {
        return;
    }
    for b in blocks {
        if out.len() >= 2000 {
            return;
        }
        let mut event = match b["type"].as_str() {
            Some("text") if assistant && b["text"].as_str().is_some_and(|s| !s.is_empty()) => {
                let text = b["text"].as_str().unwrap();
                let content = if text.contains("<teammate-message") {
                    static TAG: std::sync::LazyLock<regex::Regex> =
                        std::sync::LazyLock::new(|| {
                            regex::Regex::new(r"(?s)<teammate-message[^>]*>.*?</teammate-message>")
                                .unwrap()
                        });
                    static BLANK: std::sync::LazyLock<regex::Regex> =
                        std::sync::LazyLock::new(|| regex::Regex::new(r"\n{3,}").unwrap());
                    BLANK
                        .replace_all(&TAG.replace_all(text, ""), "\n\n")
                        .trim()
                        .to_owned()
                } else {
                    text.to_owned()
                };
                if content.is_empty() {
                    continue;
                }
                json!({"type":"text","content":content})
            }
            Some("thinking") if b["thinking"].is_string() => {
                json!({"type":"thinking","content":b["thinking"]})
            }
            Some("tool_use") => {
                json!({"type":"tool_use","tool":b["name"].as_str().unwrap_or("unknown"),"input":b.get("input").cloned().unwrap_or(json!({}))})
            }
            Some("tool_result") => {
                let raw = b.get("content").or_else(|| b.get("output"));
                let mut text = match raw {
                    None => String::new(),
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Array(blocks)) => {
                        let rendered: Vec<_> = blocks
                            .iter()
                            .map(|block| {
                                if block["type"] != "image" {
                                    return block.to_string();
                                }
                                let placeholder = block["source"]["data"]
                                    .as_str()
                                    .filter(|d| !d.is_empty())
                                    .map(|d| {
                                        let bytes = (d.len() * 3 / 4).saturating_sub(
                                            if d.ends_with("==") {
                                                2
                                            } else if d.ends_with('=') {
                                                1
                                            } else {
                                                0
                                            },
                                        );
                                        let size = if bytes >= 1048576 {
                                            format!("{:.1}MB", bytes as f64 / 1048576.)
                                        } else if bytes >= 1024 {
                                            format!("{}KB", (bytes + 512) / 1024)
                                        } else {
                                            format!("{bytes}B")
                                        };
                                        format!("[image · {size}]")
                                    })
                                    .unwrap_or_else(|| "[image]".into());
                                format!(r#"{{"type":"text","text":{}}}"#, json!(placeholder))
                            })
                            .collect();
                        format!("[{}]", rendered.join(","))
                    }
                    Some(v) => v.to_string(),
                };
                if let Some((n, _)) = text.char_indices().nth(50000) {
                    text.truncate(n);
                    text.push_str("\n… [truncated]");
                }
                json!({"type":"tool_result","output":text,"isError":b["is_error"]==true})
            }
            _ => continue,
        };
        if let Some(id) = match b["type"].as_str() {
            Some("tool_result") => b.get("tool_use_id"),
            Some("tool_use") => b.get("id"),
            _ => None,
        } {
            event["toolUseId"] = id.clone();
        }
        if let Some(id) = v["parent_tool_use_id"].as_str().filter(|s| !s.is_empty()) {
            event["parentToolUseId"] = json!(id);
        }
        out.push(event);
    }
}

pub(super) async fn read(
    State(s): State<Server>,
    Path((team, name)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> api::Reply {
    if !valid(&team) {
        return Err(api::bad("Invalid team name"));
    }
    if !valid(&name) {
        return Err(api::bad("Invalid member name"));
    }
    let state = s.clone();
    api::db(s, move |_| {
        let missing = || api::Failure(StatusCode::NOT_FOUND, "Member transcript not found".into());
        let root = projects(&state)?.ok_or_else(missing)?;
        let mut member = members(&root, &team, q.get("projectPath"))?
            .remove(&name)
            .ok_or_else(missing)?;
        let offset = q
            .get("sinceBytes")
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|n| n.is_finite() && *n > 0.0)
            .unwrap_or(0.0) as u64;
        let size = member.file.metadata().map_err(io_error)?.len();
        let restarted = offset > size;
        let start = if restarted { 0 } else { offset };
        let bytes = range(&mut member.file, start, size - start)?;
        let end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |n| n + 1);
        let mut parsed = Vec::new();
        for line in bytes[..end].split(|b| *b == b'\n') {
            events(line, &mut parsed);
            if parsed.len() >= 2000 {
                break;
            }
        }
        Ok(api::ok(
            json!({"member":name,"events":parsed,"nextBytes":start+end as u64,"restarted":restarted && size>0}),
        ))
    })
    .await
}

#[derive(Default, Clone)]
pub(crate) struct OutboundCache(std::sync::Arc<std::sync::Mutex<HashMap<(String, String), Scan>>>);
#[derive(Default)]
struct Scan {
    identity: (u64, u64),
    offset: u64,
    messages: Vec<Value>,
}
impl OutboundCache {
    fn read(&self, team: &str, name: &str, file: &mut File) -> Result<Vec<Value>, api::Failure> {
        let meta = file.metadata().map_err(io_error)?;
        let (dev, ino, _) =
            crate::storage::platform_win::file_identity_handle(file).map_err(io_error)?;
        let identity = (dev, ino);
        let mut cache = self.0.lock().unwrap();
        let scan = cache.entry((team.into(), name.into())).or_default();
        if scan.identity != identity || scan.offset > meta.len() {
            *scan = Scan {
                identity,
                ..Default::default()
            };
        }
        let bytes = range(file, scan.offset, meta.len() - scan.offset)?;
        let end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |n| n + 1);
        for line in bytes[..end].split(|b| *b == b'\n') {
            let Ok(rec) = serde_json::from_slice::<Value>(line) else {
                continue;
            };
            for block in rec["message"]["content"].as_array().into_iter().flatten() {
                if block["type"] != "tool_use" || block["name"] != "SendMessage" {
                    continue;
                }
                let input = &block["input"];
                let to = input["to"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or(input["recipient"].as_str())
                    .unwrap_or("");
                let text = match input
                    .get("message")
                    .filter(|v| !v.is_null())
                    .or(input.get("content"))
                {
                    None | Some(Value::Null) => String::new(),
                    Some(Value::String(s)) => s.clone(),
                    Some(v) => v.to_string(),
                };
                if to.is_empty() && text.is_empty() {
                    continue;
                }
                let mut msg = json!({"from":name,"to":if to.is_empty(){"main"}else{to},"text":text,"timestamp":rec["timestamp"].as_str().unwrap_or("")});
                if let Some(s) = input["summary"].as_str().filter(|s| !s.is_empty()) {
                    msg["summary"] = json!(s);
                }
                scan.messages.push(msg);
            }
        }
        scan.offset += end as u64;
        Ok(scan.messages.clone())
    }
}
fn records(bytes: &[u8], partial: bool) -> impl Iterator<Item = Value> + '_ {
    bytes
        .split(|b| *b == b'\n')
        .skip(usize::from(partial))
        .filter_map(|line| serde_json::from_slice(line).ok())
}
pub(super) async fn activity(
    State(s): State<Server>,
    Path(team): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> api::Reply {
    if !valid(&team) {
        return Err(api::bad("Invalid team name"));
    }
    let state = s.clone();
    api::db(s, move |_| {
        let mut rows = Vec::new();
        let mut outbound = Vec::new();
        if let Some(root) = projects(&state)? {
            for (name, mut entry) in members(&root, &team, q.get("projectPath"))? {
                let size = entry.file.metadata().map_err(io_error)?.len();
                let elapsed = entry.mtime.elapsed().unwrap_or_default().as_millis();
                let work = if size == 0 {
                    "no-transcript"
                } else if elapsed <= 90000 {
                    "working"
                } else {
                    "paused"
                };
                let mut row = json!({"name":name,"workState":work,"sizeBytes":size});
                for field in ["agentType", "model", "description", "toolUseId"] {
                    if entry.meta[field].is_string() {
                        row[field] = entry.meta[field].clone();
                    }
                }
                let head = range(&mut entry.file, 0, size.min(65536))?;
                if let Some(ts) =
                    records(&head, false).find_map(|r| r["timestamp"].as_str().map(str::to_owned))
                {
                    row["startedAt"] = json!(ts);
                }
                let start = size.saturating_sub(256 * 1024);
                let tail = if size <= 65536 {
                    head
                } else {
                    range(&mut entry.file, start, size - start)?
                };
                for rec in records(&tail, start > 0) {
                    if rec["timestamp"].is_string() {
                        row["lastEventAt"] = rec["timestamp"].clone();
                    }
                    for b in rec["message"]["content"].as_array().into_iter().flatten() {
                        if b["type"] == "tool_use" && b["name"].is_string() {
                            row["lastTool"] = b["name"].clone();
                            row.as_object_mut().unwrap().remove("lastToolArg");
                            if let Some(s) = [
                                "command",
                                "file_path",
                                "path",
                                "pattern",
                                "description",
                                "prompt",
                                "url",
                            ]
                            .iter()
                            .find_map(|k| {
                                b["input"][*k]
                                    .as_str()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                            }) {
                                row["lastToolArg"] = json!(s
                                    .lines()
                                    .next()
                                    .unwrap()
                                    .chars()
                                    .take(160)
                                    .collect::<String>());
                            }
                        } else if b["type"] == "text" {
                            if let Some(s) =
                                b["text"].as_str().map(str::trim).filter(|s| !s.is_empty())
                            {
                                row["lastNarrative"] = json!(s
                                    .lines()
                                    .next()
                                    .unwrap()
                                    .chars()
                                    .take(200)
                                    .collect::<String>());
                            }
                        }
                    }
                }
                outbound.extend(state.team_outbound.read(&team, &name, &mut entry.file)?);
                rows.push(row);
            }
        }
        rows.sort_by(|a, b| {
            (b["workState"] == "working")
                .cmp(&(a["workState"] == "working"))
                .then_with(|| b["lastEventAt"].as_str().cmp(&a["lastEventAt"].as_str()))
        });
        outbound.sort_by_key(|m| {
            m["timestamp"]
                .as_str()
                .and_then(|s| s.parse::<jiff::Timestamp>().ok())
        });
        Ok(api::ok(json!({"members":rows,"outbound":outbound})))
    })
    .await
}
