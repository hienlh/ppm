//! Shared helpers for `ppm` CLI Slice (c) project/workflow command groups
//! (`git`, `chat`, `tags`, `manager`, `db`, `schedule`, `spec`, `design`).
//!
//! Mirrors `b22b8718:src/cli/utils/project-resolver.ts`, `project-route.ts`,
//! `chat-cmd-request.ts`, and `cli-table.ts`.

use super::super::{
    client::{in_ai_chat, CliClient, CliContext, ClientError},
    direct,
    discovery::{discover_server, Discovery, DiscoveryInput},
    http_loopback::{self, parse_loopback_url, LoopbackError},
    profile_argv::INSTANCE_ENV,
};
use crate::{
    assistant::private_paths::resolve as lexical_resolve,
    ops::upgrade::VERSION,
    storage,
};
use axum::{
    body::{to_bytes, Body},
    http::{Method, Request},
};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tower::ServiceExt;

pub(crate) const C_RESET: &str = "\x1b[0m";
pub(crate) const C_GREEN: &str = "\x1b[32m";
pub(crate) const C_RED: &str = "\x1b[31m";
pub(crate) const C_YELLOW: &str = "\x1b[33m";
#[allow(dead_code)]
pub(crate) const C_CYAN: &str = "\x1b[36m";
pub(crate) const C_DIM: &str = "\x1b[2m";

/// `serverRequest`'s default `timeoutMs` is 30 s.
pub(crate) const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
#[allow(dead_code)]
const MAX_DOWNLOAD_BYTES: usize = 64 * 1024 * 1024;

/// Exact JS `encodeURIComponent` unescaped set: `A-Z a-z 0-9 - _ . ! ~ * ' ( )`.
const ENCODE_URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

pub(crate) fn encode_uri_component(s: &str) -> String {
    utf8_percent_encode(s, ENCODE_URI_COMPONENT).to_string()
}

pub(crate) fn fail(msg: &str) -> ! {
    eprintln!("{C_RED}Error:{C_RESET} {msg}");
    std::process::exit(1);
}

pub(crate) fn is_assistant_project(name: &str) -> bool {
    name == crate::assistant::sessions::PROJECT
}

/// `/project/<enc(project)>/<sub_without_leading_slash>[?query]` (under `/api`).
#[allow(dead_code)]
pub(crate) fn project_api_path(project: &str, sub: &str, query: &[(&str, String)]) -> String {
    let trimmed = sub.trim_start_matches('/');
    let mut path = if trimmed.is_empty() {
        format!("/project/{}", encode_uri_component(project))
    } else {
        format!("/project/{}/{}", encode_uri_component(project), trimmed)
    };
    if !query.is_empty() {
        let mut ser = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in query {
            ser.append_pair(k, v);
        }
        let qs = ser.finish();
        if !qs.is_empty() {
            path.push('?');
            path.push_str(&qs);
        }
    }
    path
}

/// Plain boxed table matching `b22b8718:src/cli/commands/cli-table.ts`.
#[allow(dead_code)]
pub(crate) fn format_table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let widths: Vec<usize> = headers
        .iter()
        .enumerate()
        .map(|(i, h)| {
            rows.iter()
                .map(|r| r.get(i).map(|s| s.chars().count()).unwrap_or(0))
                .fold(h.chars().count(), usize::max)
        })
        .collect();
    let sep = format!(
        "+{}+",
        widths
            .iter()
            .map(|w| "-".repeat(w + 2))
            .collect::<Vec<_>>()
            .join("+")
    );
    let fmt_line = |cells: &[String]| -> String {
        let mut out = String::from("|");
        for (i, w) in widths.iter().enumerate() {
            let cell = cells.get(i).map(String::as_str).unwrap_or("");
            let len = cell.chars().count();
            out.push(' ');
            out.push_str(cell);
            for _ in 0..w.saturating_sub(len) {
                out.push(' ');
            }
            out.push_str(" |");
        }
        out
    };
    let hdr_strings: Vec<String> = headers.iter().map(|s| (*s).to_owned()).collect();
    let mut lines = Vec::with_capacity(rows.len() + 4);
    lines.push(sep.clone());
    lines.push(fmt_line(&hdr_strings));
    lines.push(sep.clone());
    for row in rows {
        lines.push(fmt_line(row));
    }
    lines.push(sep);
    lines.join("\n")
}

#[allow(dead_code)]
pub(crate) fn print_table(headers: &[&str], rows: &[Vec<String>]) {
    println!("{}", format_table(headers, rows));
}

/// Opens the profile SQLite DB strictly read-only, returning `Ok(None)` when the DB file does not exist.
pub(crate) fn open_db_readonly_if_present(ctx: &CliContext) -> Result<Option<Connection>, String> {
    match fs::symlink_metadata(&ctx.db_path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Failed to inspect {}: {e}", ctx.db_path.display())),
        Ok(_) => {}
    }
    let db = storage::open_db_file_readonly(&ctx.home, &ctx.db_file)
        .map_err(|e| format!("Failed to read {}: {e}", ctx.db_path.display()))?;
    Ok(Some(db))
}

pub(crate) fn table_exists(db: &Connection, name: &str) -> Result<bool, String> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name],
        |r| r.get(0),
    )
    .map_err(|e| format!("Failed to inspect SQLite schema: {e}"))
}

/// Strictly read-only registered project list (`name`, `path`), never creating or migrating the DB.
pub(crate) fn read_projects_readonly(ctx: &CliContext) -> Result<Vec<(String, String)>, String> {
    let Some(db) = open_db_readonly_if_present(ctx)? else {
        return Ok(Vec::new());
    };
    if !table_exists(&db, "projects")? {
        return Ok(Vec::new());
    }
    let mut stmt = db
        .prepare("SELECT name, path FROM projects ORDER BY sort_order, rowid")
        .map_err(|e| format!("Failed to read {}: {e}", ctx.db_path.display()))?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| format!("Failed to read {}: {e}", ctx.db_path.display()))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| format!("Failed to read {}: {e}", ctx.db_path.display()))?;
    Ok(rows)
}

fn norm_path(p: &str, windows: bool) -> String {
    let abs = lexical_resolve(Path::new(p)).to_string_lossy().into_owned();
    if windows {
        abs.to_ascii_lowercase()
    } else {
        abs
    }
}

/// Deepest registered project whose root is `dir` or contains it (`projectForDir`).
pub(crate) fn project_for_dir(
    dir: &str,
    projects: &[(String, String)],
    windows: bool,
    sep: char,
) -> Option<(String, String)> {
    let here = norm_path(dir, windows);
    projects
        .iter()
        .filter(|(_, path)| {
            let root = norm_path(path, windows);
            if here == root {
                return true;
            }
            if root.ends_with(sep) {
                here.starts_with(&root)
            } else {
                here.starts_with(&format!("{root}{sep}"))
            }
        })
        .max_by_key(|(_, path)| lexical_resolve(Path::new(path)).to_string_lossy().len())
        .cloned()
}

/// Resolves a project by explicit `-p <name|path>` flag or CWD auto-detection (`resolveProject`).
pub(crate) fn resolve_project(
    ctx: &CliContext,
    project_flag: Option<&str>,
) -> Result<(String, String), String> {
    let projects = read_projects_readonly(ctx)?;
    if let Some(name_or_path) = project_flag {
        if let Some(found) = projects.iter().find(|(n, _)| n == name_or_path) {
            return Ok(found.clone());
        }
        let abs = norm_path(name_or_path, cfg!(windows));
        if let Some(found) = projects
            .iter()
            .find(|(_, p)| norm_path(p, cfg!(windows)) == abs)
        {
            return Ok(found.clone());
        }
        return Err(format!("Project not found: {name_or_path}"));
    }
    let cwd = env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| ".".into());
    if let Some(found) = project_for_dir(&cwd, &projects, cfg!(windows), std::path::MAIN_SEPARATOR) {
        return Ok(found);
    }
    Err("Not in a registered project directory. Use -p <name> or register with: ppm init".into())
}

/// Registered project name (including `"__assistant__"` when passed explicitly) (`projectNameOf`).
pub(crate) fn project_name_of(ctx: &CliContext, name_or_path: &str) -> Result<String, String> {
    if is_assistant_project(name_or_path) {
        return Ok(name_or_path.to_owned());
    }
    Ok(resolve_project(ctx, Some(name_or_path))?.0)
}

/// Current project name from `-p` flag or CWD (`currentProjectName`).
pub(crate) fn current_project_name(
    ctx: &CliContext,
    project_flag: Option<&str>,
) -> Result<String, String> {
    match project_flag {
        Some(p) => project_name_of(ctx, p),
        None => Ok(resolve_project(ctx, None)?.0),
    }
}

/// Resolved chat target (`ChatTarget` in `chat-cmd-request.ts`).
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) struct ChatTarget {
    pub id: String,
    pub project: String,
    pub provider_id: Option<String>,
}

#[allow(dead_code)]
fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Resolves a chat id or >=4-char prefix to `(id, project, provider_id)` strictly read-only.
#[allow(dead_code)]
pub(crate) fn resolve_chat_target(
    ctx: &CliContext,
    id_or_prefix: &str,
    project_flag: Option<&str>,
) -> Result<ChatTarget, String> {
    let raw = id_or_prefix.trim_end_matches('.');
    let mut id = raw.to_owned();
    let mut recorded_project: Option<String> = None;
    let mut provider_id: Option<String> = None;

    if let Some(db) = open_db_readonly_if_present(ctx)? {
        let has_chat = table_exists(&db, "chat_sessions")?;
        let has_codex = table_exists(&db, "codex_sessions")?;
        let has_ag = table_exists(&db, "antigravity_sessions")?;
        let has_cursor = table_exists(&db, "cursor_sessions")?;
        let has_other = table_exists(&db, "other_chat_providers")?;
        let has_meta = table_exists(&db, "session_metadata")?;

        // 1. Exact lookup first (canonical id or provider alias).
        let exact_in_chat = if has_chat {
            db.query_row(
                "SELECT id, project FROM chat_sessions WHERE id=?1 AND id NOT IN (SELECT id FROM internal_chats)",
                [raw],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?
        } else {
            None
        };

        let exact_via_codex = if exact_in_chat.is_none() && has_chat && has_codex {
            db.query_row(
                "SELECT s.id, s.project FROM codex_sessions c JOIN chat_sessions s ON s.id=c.id WHERE c.thread_id=?1 AND s.id NOT IN (SELECT id FROM internal_chats)",
                [raw],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?
        } else {
            None
        };

        let exact_via_meta = if exact_in_chat.is_none() && exact_via_codex.is_none() && has_meta {
            db.query_row(
                "SELECT session_id, project_name, project_path, provider_id FROM session_metadata WHERE session_id=?1",
                [raw],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| e.to_string())?
        } else {
            None
        };

        if let Some((sid, proj)) = exact_in_chat.or(exact_via_codex) {
            id = sid;
            recorded_project = Some(proj.unwrap_or_else(|| crate::assistant::sessions::PROJECT.to_owned()));
        } else if let Some((sid, pname, ppath, prov)) = exact_via_meta {
            id = sid;
            provider_id = prov;
            recorded_project = resolve_meta_project(ctx, pname.as_deref(), ppath.as_deref())?;
        } else if raw.len() >= 4 {
            // 2. Prefix search across known session IDs.
            let pattern = format!("{}%", escape_like(raw));
            let mut matches: Vec<String> = Vec::new();
            let mut seen: HashSet<String> = HashSet::new();
            if has_chat {
                let mut stmt = db
                    .prepare("SELECT id FROM chat_sessions WHERE id LIKE ?1 ESCAPE '\\' LIMIT 3")
                    .map_err(|e| e.to_string())?;
                for sid in stmt
                    .query_map([&pattern], |r| r.get::<_, String>(0))
                    .map_err(|e| e.to_string())?
                    .flatten()
                {
                    if seen.insert(sid.clone()) {
                        matches.push(sid);
                    }
                }
            }
            if has_codex && matches.len() < 2 {
                let mut stmt = db
                    .prepare("SELECT id FROM codex_sessions WHERE thread_id LIKE ?1 ESCAPE '\\' LIMIT 3")
                    .map_err(|e| e.to_string())?;
                for sid in stmt
                    .query_map([&pattern], |r| r.get::<_, String>(0))
                    .map_err(|e| e.to_string())?
                    .flatten()
                {
                    if seen.insert(sid.clone()) {
                        matches.push(sid);
                    }
                }
            }
            if has_meta && matches.len() < 2 {
                let mut stmt = db
                    .prepare("SELECT session_id FROM session_metadata WHERE session_id LIKE ?1 ESCAPE '\\' LIMIT 3")
                    .map_err(|e| e.to_string())?;
                for sid in stmt
                    .query_map([&pattern], |r| r.get::<_, String>(0))
                    .map_err(|e| e.to_string())?
                    .flatten()
                {
                    if seen.insert(sid.clone()) {
                        matches.push(sid);
                    }
                }
            }
            if matches.len() > 1 {
                return Err(format!(
                    "\"{raw}\" is the start of more than one chat; give more of its id"
                ));
            }
            if let Some(only) = matches.into_iter().next() {
                id = only;
                if has_chat {
                    if let Some(proj) = db
                        .query_row("SELECT project FROM chat_sessions WHERE id=?1 AND id NOT IN (SELECT id FROM internal_chats)", [&id], |r| {
                            r.get::<_, Option<String>>(0)
                        })
                        .optional()
                        .map_err(|e| e.to_string())?
                    {
                        recorded_project = Some(
                            proj.unwrap_or_else(|| crate::assistant::sessions::PROJECT.to_owned()),
                        );
                    }
                }
                if recorded_project.is_none() && has_meta {
                    if let Some((pname, ppath, prov)) = db
                        .query_row(
                            "SELECT project_name, project_path, provider_id FROM session_metadata WHERE session_id=?1",
                            [&id],
                            |r| {
                                Ok((
                                    r.get::<_, Option<String>>(0)?,
                                    r.get::<_, Option<String>>(1)?,
                                    r.get::<_, Option<String>>(2)?,
                                ))
                            },
                        )
                        .optional()
                        .map_err(|e| e.to_string())?
                    {
                        if provider_id.is_none() {
                            provider_id = prov;
                        }
                        recorded_project = resolve_meta_project(ctx, pname.as_deref(), ppath.as_deref())?;
                    }
                }
            }
        }

        // Determine provider_id if not yet populated.
        if provider_id.is_none() {
            if has_codex
                && db
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM codex_sessions WHERE id=?1 OR thread_id=?1)",
                        [&id],
                        |r| r.get::<_, bool>(0),
                    )
                    .unwrap_or(false)
            {
                provider_id = Some("codex".into());
            } else if has_ag
                && db
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM antigravity_sessions WHERE id=?1 OR acp_id=?1)",
                        [&id],
                        |r| r.get::<_, bool>(0),
                    )
                    .unwrap_or(false)
            {
                provider_id = Some("antigravity".into());
            } else if has_cursor
                && db
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM cursor_sessions WHERE id=?1 OR cli_id=?1)",
                        [&id],
                        |r| r.get::<_, bool>(0),
                    )
                    .unwrap_or(false)
            {
                provider_id = Some("cursor".into());
            } else if has_other {
                provider_id = db
                    .query_row(
                        "SELECT provider FROM other_chat_providers WHERE id=?1",
                        [&id],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
                    .unwrap_or(None);
            }
        }
    }

    if let Some(flag) = project_flag {
        return Ok(ChatTarget {
            id,
            project: project_name_of(ctx, flag)?,
            provider_id,
        });
    }
    if let Some(proj) = recorded_project {
        return Ok(ChatTarget {
            id,
            project: proj,
            provider_id,
        });
    }
    Err(format!(
        "Cannot tell which project chat {id} belongs to; pass -p <project>"
    ))
}

#[allow(dead_code)]
fn resolve_meta_project(
    ctx: &CliContext,
    project_name: Option<&str>,
    project_path: Option<&str>,
) -> Result<Option<String>, String> {
    if let Some(path) = project_path {
        let projects = read_projects_readonly(ctx)?;
        let wanted = norm_path(path, cfg!(windows));
        if let Some((name, _)) = projects
            .iter()
            .find(|(_, p)| norm_path(p, cfg!(windows)) == wanted)
        {
            return Ok(Some(name.clone()));
        }
        let asst_dir = crate::api::assistant_work_dir(&ctx.home)
            .to_string_lossy()
            .into_owned();
        if norm_path(&asst_dir, cfg!(windows)) == wanted {
            return Ok(Some(crate::assistant::sessions::PROJECT.to_owned()));
        }
    }
    Ok(project_name.map(str::to_owned))
}

/// Calls `/api<path>` on the running server or falls back to in-process Axum router on `ServerDown`.
pub(crate) async fn api_request(
    client: &mut CliClient,
    method: &str,
    path: &str,
    body: Option<Value>,
    timeout: Duration,
) -> Result<Value, ClientError> {
    direct::request_with_fallback(client, method, path, body, timeout).await
}

/// Calls `/api/project/<enc(project)><sub>`, falling back offline on `ServerDown`.
pub(crate) async fn project_request(
    client: &mut CliClient,
    method: &str,
    project: &str,
    sub: &str,
    body: Option<Value>,
    timeout: Duration,
) -> Result<Value, ClientError> {
    let path = format!("/project/{}{}", encode_uri_component(project), sub);
    api_request(client, method, &path, body, timeout).await
}

/// Server-only API call (`ppmApiRequest(..., { serverOnly })`): fails with TS exact hint when no
/// PPM server is running instead of falling back offline.
#[allow(dead_code)]
pub(crate) async fn server_only_request(
    client: &mut CliClient,
    method: &str,
    path: &str,
    body: Option<Value>,
    timeout: Duration,
    server_only_reason: &str,
) -> Result<Value, ClientError> {
    match client.request(method, path, body, timeout).await {
        Ok(v) => Ok(v),
        Err(ClientError::ServerDown(_)) => Err(ClientError::ServerDown(format!(
            "{server_only_reason} Start PPM (`ppm start`) and run this again."
        ))),
        Err(other) => Err(other),
    }
}

/// Downloaded raw response payload + lowercased headers (`apiDownload`).
#[allow(dead_code)]
pub(crate) struct RawDownload {
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

/// `GET /api<path>` returning raw bytes & headers (e.g. `design export --zip|--html`), falling
/// back to in-process Axum `oneshot` ONLY on `Discovery::None`.
#[allow(dead_code)]
pub(crate) async fn api_download(
    ctx: &CliContext,
    path: &str,
    timeout: Duration,
) -> Result<RawDownload, ClientError> {
    let (token, auth_enabled, config_port) = ctx
        .read_db_auth_and_port()
        .map_err(ClientError::ServerRefused)?;
    let preferred = env::var(INSTANCE_ENV).ok().filter(|s| !s.is_empty());
    let supervisor_status = ctx.read_supervisor_status();
    let discovery = discover_server(&DiscoveryInput {
        db_file: &ctx.db_file,
        profile: ctx.profile.as_deref(),
        token: &token,
        config_port,
        strict_instance: ctx.strict_instance.as_deref(),
        preferred_instance: preferred.as_deref(),
        dir: &ctx.home,
        supervisor_status,
    })
    .await;

    match discovery {
        Discovery::Refused(reason) => return Err(ClientError::ServerRefused(reason)),
        Discovery::Server(ep) => {
            let prof = ctx.profile.as_deref().unwrap_or("default");
            let addr = ep.base_url.strip_prefix("http://").unwrap_or(&ep.base_url);
            eprintln!("→ PPM {prof} ({}) at {addr}", ctx.db_file);
            let Some(lb) = parse_loopback_url(&ep.base_url) else {
                return Err(ClientError::ServerRefused(format!(
                    "The PPM on {} (pid {}) is not on a loopback address ({})",
                    ctx.db_file, ep.pid, ep.base_url
                )));
            };
            let ua = format!("ppm-cli/{VERSION}");
            let auth_hdr = format!("Bearer {token}");
            let mut headers: Vec<(&str, &str)> = vec![("X-PPM-Request", "1"), ("User-Agent", &ua)];
            if auth_enabled {
                headers.push(("Authorization", &auth_hdr));
            }
            if in_ai_chat() {
                headers.push(("X-PPM-AI-Chat", "1"));
            }
            let full_path = format!("/api{path}");
            let reply = http_loopback::request(&lb, "GET", &full_path, &headers, None, timeout)
                .await
                .map_err(|e| match e {
                    LoopbackError::Timeout(_) => ClientError::ServerTimeout(format!(
                        "The PPM at {} did not answer within {}s",
                        ep.base_url,
                        timeout.as_secs().max(1)
                    )),
                    other => ClientError::ServerRefused(format!(
                        "The PPM at {} did not answer ({other})",
                        ep.base_url
                    )),
                })?;
            if (200..300).contains(&reply.status) {
                return Ok(RawDownload {
                    headers: reply.headers,
                    body: reply.body,
                });
            }
            let msg = serde_json::from_slice::<Value>(&reply.body)
                .ok()
                .and_then(|v| v["error"].as_str().map(str::to_owned))
                .unwrap_or_else(|| format!("HTTP {}", reply.status));
            return Err(ClientError::ServerHttp(msg));
        }
        Discovery::None => {}
    }

    // Offline in-process Axum fallback (GET only, no direct-write notice).
    let (server, direct_token) = crate::open_offline_server(&ctx.home, &ctx.db_file)
        .map_err(ClientError::ServerRefused)?;
    let app = crate::build_app(server, "cli-direct".into(), false);
    let uri = format!("/api{path}");
    let mut builder = Request::builder()
        .method(Method::GET)
        .uri(&uri)
        .header("X-PPM-Request", "1")
        .header("Authorization", format!("Bearer {direct_token}"));
    if in_ai_chat() {
        builder = builder.header("X-PPM-AI-Chat", "1");
    }
    let req = builder
        .body(Body::empty())
        .map_err(|e| ClientError::ServerRefused(format!("failed to build offline request: {e}")))?;
    let resp = app
        .oneshot(req)
        .await
        .map_err(|e| ClientError::ServerRefused(format!("offline route failed: {e}")))?;
    let status = resp.status();
    let mut headers = HashMap::new();
    for (k, v) in resp.headers() {
        if let Ok(val) = v.to_str() {
            headers.insert(k.as_str().to_ascii_lowercase(), val.to_owned());
        }
    }
    let bytes = to_bytes(resp.into_body(), MAX_DOWNLOAD_BYTES)
        .await
        .map_err(|e| ClientError::ServerRefused(format!("failed to read offline response: {e}")))?
        .to_vec();
    if status.is_success() {
        return Ok(RawDownload {
            headers,
            body: bytes,
        });
    }
    let msg = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|v| v["error"].as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
    Err(ClientError::ServerHttp(msg))
}

#[allow(dead_code)]
pub(crate) fn path_resolve(raw: &str) -> PathBuf {
    lexical_resolve(Path::new(raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_for_dir_picks_deepest_nested_root_and_avoids_prefix_collision() {
        let projects = vec![
            ("root".into(), "/work/app".into()),
            ("sub".into(), "/work/app/web".into()),
            ("other".into(), "/work/app2".into()),
        ];
        assert_eq!(
            project_for_dir("/work/app/src", &projects, false, '/').map(|p| p.0),
            Some("root".into())
        );
        assert_eq!(
            project_for_dir("/work/app/web/components", &projects, false, '/').map(|p| p.0),
            Some("sub".into())
        );
        assert_eq!(
            project_for_dir("/work/app2", &projects, false, '/').map(|p| p.0),
            Some("other".into())
        );
        assert_eq!(
            project_for_dir("/work/app-extra", &projects, false, '/'),
            None
        );
    }

    #[test]
    fn format_table_matches_ts_cli_table() {
        let out = format_table(
            &["Project", "Chat"],
            &[vec!["ppm".into(), "Main".into()], vec!["a".into(), "Long Title".into()]],
        );
        let expected = [
            "+---------+------------+",
            "| Project | Chat       |",
            "+---------+------------+",
            "| ppm     | Main       |",
            "| a       | Long Title |",
            "+---------+------------+",
        ]
        .join("\n");
        assert_eq!(out, expected);
    }

    #[test]
    fn project_api_path_encodes_project_and_query() {
        assert_eq!(
            project_api_path("my proj", "/tags", &[]),
            "/project/my%20proj/tags"
        );
        assert_eq!(
            project_api_path("app", "git/diff", &[("ref1", "HEAD~1".into()), ("repo", "sub/a".into())]),
            // URLSearchParams (and form_urlencoded) write `~` as %7E.
            "/project/app/git/diff?ref1=HEAD%7E1&repo=sub%2Fa"
        );
    }
}

#[cfg(test)]
mod internal_door_tests {
    /// `ppm chat … <id>` never names an internal chat (`chat::internal`).
    #[test]
    fn ppm_chat_refuses_an_internal_chat() {
        let f = crate::chat::internal::fixture::new();
        let ctx = crate::cli::client::CliContext {
            home: (*f.server.home).clone(),
            profile: None,
            db_file: "ppm-rs.db".into(),
            db_path: f.server.home.join("ppm-rs.db"),
            strict_instance: None,
        };
        for id in f.internal() {
            // With no project named, the id resolves to no chat at all.
            let found = super::resolve_chat_target(&ctx, id, None);
            assert!(found.is_err(), "{:?}", found.ok().map(|t| t.project));
            // A named project is taken as named (as in the reference): the chat is never placed in a project of its own.
            for project in ["demo", crate::assistant::sessions::PROJECT] {
                if let Ok(t) = super::resolve_chat_target(&ctx, id, Some(project)) {
                    assert_eq!(t.project, project);
                }
            }
        }
    }
}
