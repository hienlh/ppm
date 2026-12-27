mod headless;
mod report;
pub(crate) use report::{format_preview, neutralize as neutralize_fences};
use crate::{
    api::{self, bad, Failure, Reply},
    design_preview::slug_ok,
    mcp_http::{bearer, err, message, text_result},
    Server,
};
use axum::{
    extract::{Path, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::oneshot;

#[derive(Clone)]
struct Binding {
    project: String,
    session: String,
    slug: String,
}
struct Check {
    binding: Binding,
    reply: oneshot::Sender<Value>,
}
#[derive(Clone, Default)]
pub(crate) struct Checks {
    turn_snapshots: Arc<Mutex<HashMap<(String,String),uuid::Uuid>>>,
    tokens: Arc<Mutex<HashMap<String, Binding>>>,
    pending: Arc<Mutex<HashMap<String, Check>>>,
}
/// Claude's per-call timeout for `ppm-design` (`DESIGN_CHECK_TOOL_TIMEOUT_MS` in the TS PPM); matches
/// `tool_timeout_sec: 45` for Codex. A check waits up to `CANVAS_WAIT` for an open canvas, then
/// `headless::OVERALL` for PPM's own render: the two must stay under it.
const DESIGN_CHECK_TOOL_TIMEOUT_MS: u64 = 45_000;
pub(crate) struct Access {
    checks: Checks,
    token: String,
    file: crate::mcp_handoff::McpConfigFile,
    url: String,
    pub(crate) instructions: String,
}
impl Access {
    pub(crate) async fn new(s: &Server, project: &str, session: &str) -> io::Result<Self> {
        let sid = session.to_owned();
        let slug = api::db(s.clone(), move |db| {
            db.query_row(
                "SELECT design_slug FROM session_designs WHERE session_id=?",
                [sid],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .filter(|v| slug_ok(v))
            .ok_or_else(|| bad("Invalid designSlug"))
        })
        .await
        .map_err(|e| io::Error::other(e.1))?;
        let instructions=format!("Work on designs/{slug}/. Read its design.json and the associated design system before editing. After changing the design, call design_check to inspect the rendered page and address its findings. design_check works without an open canvas, and `file` names another variant to check and see; never start a web server or a browser of your own to look at the design.");
        let token = uuid::Uuid::new_v4().simple().to_string();
        let port = s.loopback_port();
        let url = format!("http://127.0.0.1:{port}/api/design-mcp");
        let file = crate::mcp_handoff::McpConfigFile::new(
            &s.home,
            json!({"mcpServers":{"ppm-design":{"type":"http","url":url,"headers":{"Authorization":format!("Bearer {token}")},"timeout":DESIGN_CHECK_TOOL_TIMEOUT_MS}}}),
        )?;
        let checks = s.design_checks.clone();
        {
            let mut tokens = checks.tokens.lock().unwrap();
            if tokens.len() >= 256 {
                return Err(io::Error::other("Too many active design MCP sessions"));
            }
            tokens.insert(
                token.clone(),
                Binding {
                    project: project.into(),
                    session: session.into(),
                    slug,
                },
            );
        }
        Ok(Self {
            token,
            checks,
            file,
            instructions,
            url,
        })
    }
    pub(crate) fn schedule_snapshot(&self,s:&Server,path:&std::path::Path){
        let Some(binding)=self.checks.tokens.lock().unwrap().get(&self.token).cloned() else{return;};
        let key=(path.to_string_lossy().into_owned(),binding.slug);
        let timers=self.checks.turn_snapshots.clone();
        let generation=uuid::Uuid::new_v4();
        timers.lock().unwrap().insert(key.clone(),generation);
        let server=s.clone();
        tokio::spawn(async move{
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            {
                let mut pending=timers.lock().unwrap();
                if pending.get(&key)!=Some(&generation){return;}
                pending.remove(&key);
            }
            crate::design_share::snapshots::after_turn(server,key.0,key.1,binding.session).await;
        });
    }
    pub(crate) fn path(&self) -> &str {
        self.file.path()
    }
    pub(crate) fn config_file(&self) -> &crate::mcp_handoff::McpConfigFile {
        &self.file
    }
    /// The token travels as a header over the app-server's pipe (`mcp_handoff::codex_http_headers`).
    pub(crate) fn thread_config(&self) -> Value {
        json!({"url":self.url,"http_headers":crate::mcp_handoff::codex_http_headers(&self.token),"enabled_tools":["design_check"],"default_tools_approval_mode":"approve","startup_timeout_sec":10,"tool_timeout_sec":45})
    }
}
impl Drop for Access {
    fn drop(&mut self) {
        self.checks.tokens.lock().unwrap().remove(&self.token);
    }
}
struct Waiting {
    checks: Checks,
    id: String,
}
impl Drop for Waiting {
    fn drop(&mut self) {
        self.checks.pending.lock().unwrap().remove(&self.id);
    }
}
/// How long an open canvas gets to answer before PPM renders the page itself.
const CANVAS_WAIT: Duration = Duration::from_secs(6);

/// The check of the design's page: the open canvas answers when there is one, and a named
/// variant (which the canvas cannot switch to) or a closed canvas is rendered by PPM headlessly.
async fn check(s: &Server, b: Binding, shot: bool, file: Option<String>) -> Value {
    if file.is_none() {
        if let Some(answer) = canvas_check(s, b.clone(), shot).await {
            return answer;
        }
    }
    headless::run(s, &b, shot, file.as_deref()).await
}
/// `None` when no canvas answered in time.
async fn canvas_check(s: &Server, b: Binding, shot: bool) -> Option<Value> {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let (send, recv) = oneshot::channel();
    let event = json!({"type":"design:check_request","projectName":b.project,"slug":b.slug,"requestId":id,"screenshot":shot});
    {
        let mut pending = s.design_checks.pending.lock().unwrap();
        if pending
            .values()
            .filter(|v| v.binding.session == b.session)
            .count()
            >= 2
        {
            return Some(text_result(
                "A canvas check is already running for this design; wait for it.",
                true,
            ));
        }
        if pending.len() >= 32 {
            return Some(text_result(
                "Too many canvas checks are waiting; try again in a few seconds.",
                true,
            ));
        }

        pending.insert(
            id.clone(),
            Check {
                binding: b,
                reply: send,
            },
        );
    }
    let _wait = Waiting {
        checks: s.design_checks.clone(),
        id,
    };
    let _ = s.events.send(event.to_string());
    tokio::time::timeout(CANVAS_WAIT,recv).await.ok().and_then(Result::ok)
}
pub(crate) async fn handle(State(s): State<Server>, req: Request) -> Response {
    let token = match bearer(&req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let binding = token.and_then(|t| s.design_checks.tokens.lock().unwrap().get(t).cloned());
    let Some(b) = binding else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error":"A design session token is required"})),
        )
            .into_response();
    };
    let msg = match message(req).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let id = &msg["id"];
    let p = &msg["params"];
    let result = match msg["method"].as_str() {
        Some("initialize") => {
            json!({"protocolVersion":match p["protocolVersion"].as_str(){Some(v@("2025-03-26"|"2024-11-05"))=>v,_=>"2025-06-18"},"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"ppm-design","version":"1.0.0"}})
        }
        Some("ping") => json!({}),
        Some("tools/list") => {
            json!({"tools":serde_json::from_str::<Value>(include_str!("tools.json")).unwrap()})
        }
        Some("tools/call") if p["name"] == "design_check" => {
            let file = match &p["arguments"]["file"] {
                Value::Null => None,
                Value::String(f) if !f.is_empty() && f.encode_utf16().count() <= 200 => Some(f.clone()),
                _ => return Json(err(id, -32602, "`file` is a variant file name of this design, e.g. \"variant-2.html\"")).into_response(),
            };
            check(&s, b, p["arguments"]["screenshot"] != false, file).await
        }
        Some("tools/call") => {
            return Json(err(
                id,
                -32602,
                &format!(
                    "Unknown tool: {}",
                    p["name"]
                        .as_str()
                        .unwrap_or("undefined")
                        .chars()
                        .take(60)
                        .collect::<String>()
                ),
            ))
            .into_response()
        }
        _ => return Json(err(id, -32601, "Method not found")).into_response(),
    };
    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
}
pub(crate) async fn answer(
    State(s): State<Server>,
    Path((project, slug, id)): Path<(String, String, String)>,
    req: Request,
) -> Reply {
    if !slug_ok(&slug)
        || !(8..=64).contains(&id.len())
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(bad("Invalid design or request"));
    }
    let bytes = axum::body::to_bytes(req.into_body(), 768 * 1024)
        .await
        .map_err(|_| {
            Failure(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Check report too large".into(),
            )
        })?;
    let body = serde_json::from_slice(&bytes).map_err(|_| bad("Expected a JSON report"))?;
    let result = report::format(&body, &slug).ok_or_else(|| bad("Malformed check report"))?;
    let mut pending = s.design_checks.pending.lock().unwrap();
    let gone = || {
        Failure(
            StatusCode::NOT_FOUND,
            "No pending check with that id".into(),
        )
    };
    if !pending
        .get(&id)
        .is_some_and(|c| c.binding.project == project && c.binding.slug == slug)
    {
        return Err(gone());
    }
    pending
        .remove(&id)
        .unwrap()
        .reply
        .send(result)
        .map_err(|_| gone())?;
    Ok(api::ok(json!({"accepted":true})))
}

pub(crate) fn allow_file_tool(root: &std::path::Path, tool: &str, args: &Value) -> bool {
    use std::path::{Component, PathBuf};
    if !args.is_object() {
        return false;
    }
    if tool == "Glob" {
        let Some(pattern) = args["pattern"].as_str().filter(|s| !s.is_empty()) else {
            return false;
        };
        if pattern.starts_with(['~', '/', '\\'])
            || pattern.as_bytes().get(1) == Some(&b':')
            || pattern.split(['/', '\\']).any(|p| p == "..")
        {
            return false;
        }
        let mut depth = 0u32;
        for c in pattern.chars() {
            match c {
                '{' => depth += 1,
                '}' => depth = depth.saturating_sub(1),
                '.' | '/' | '\\' | '~' | ':' if depth > 0 => return false,
                _ => {}
            }
        }
        if depth > 0 {
            return false;
        }
    }
    let optional = matches!(tool, "Glob" | "Grep");
    let field = match tool {
        "Read" | "Write" | "Edit" => "file_path",
        "Glob" | "Grep" => "path",
        _ => return false,
    };
    if args[field].is_null() || args[field] == "" {
        return optional;
    }
    let Some(raw) = args[field].as_str() else {
        return false;
    };
    let Some(root) = root.canonicalize().ok() else {
        return false;
    };
    let path = if raw == "~" || raw.starts_with("~/") {
        let Some(home) = std::env::var_os("HOME") else {
            return false;
        };
        PathBuf::from(home).join(raw.trim_start_matches('~').trim_start_matches('/'))
    } else {
        root.join(raw)
    };
    let mut resolved = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                resolved.pop();
            }
            other => {
                resolved.push(other.as_os_str());
                match std::fs::symlink_metadata(&resolved) {
                    Ok(_) => match resolved.canonicalize() {
                        Ok(path) => resolved = path,
                        Err(_) => return false,
                    },
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(_) => return false,
                }
            }
        }
    }
    resolved.starts_with(root)
}
