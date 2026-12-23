//! Direct HTTP forwarding to Anthropic upstream (streaming-safe via `curl --no-buffer`)
//! and Claude account selection + feedback callbacks (`onSuccess`, `onRateLimit`, `onAuthError`).
use super::agent::TurnSlot;
use super::format::anthropic_error;
use super::oauth_passthrough::{api_base, error_body_with_note, is_returned_header, upstream_headers, MAX_ERROR_BODY_BYTES};
use super::{insert_proxy_request, CallerMeta};
use crate::{api, basic::settings_store, Server};
use axum::{
    body::Body,
    http::{header, HeaderName, HeaderValue, StatusCode},
    response::Response,
};
use bytes::Bytes;
use futures_util::stream;
use serde_json::{json, Value};
use std::process::Stdio;
use std::time::Instant;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

const BACKOFF_BASE_SECS: i64 = 60;
const AUTH_BACKOFF_BASE_SECS: i64 = 300;
const BACKOFF_MAX_SECS: i64 = 3600;

#[derive(Clone, Debug)]
pub struct ProxyAccount {
    pub id: String,
    pub email: Option<String>,
    pub access_token: String,
}

impl ProxyAccount {
    pub fn label(&self) -> &str {
        self.email.as_deref().unwrap_or(&self.id)
    }
}

/// `model`: the request's, so a Fable request honours each account's Fable cap.
pub async fn pick_claude_account(s: &Server, model: Option<&str>) -> Option<ProxyAccount> {
    let picked = crate::accounts::pick_account_for(s.clone(), "claude", model)
        .await
        .ok()?;
    let id = picked["id"].as_str()?.to_string();
    let home = s.home.clone();
    let id_lookup = id.clone();
    let (email, mut access_token, expires_at) = api::db(s.clone(), move |db| {
        let acct = crate::accounts::store::account(db, "claude", &id_lookup)?
            .unwrap_or_default();
        let toks = crate::accounts::store::tokens(db, &home, "claude", &id_lookup)?
            .unwrap_or_default();
        Ok((
            acct["email"].as_str().map(str::to_string),
            toks["accessToken"].as_str().unwrap_or("").to_string(),
            acct["expiresAt"].as_i64(),
        ))
    })
    .await
    .ok()?;
    if access_token.is_empty() {
        return None;
    }
    if access_token.starts_with("sk-ant-oat")
        && expires_at.is_some_and(|t| t <= chrono::Utc::now().timestamp() + 60)
    {
        if crate::accounts::oauth::refresh(s.clone(), id.clone(), false)
            .await
            .is_ok()
        {
            let home2 = s.home.clone();
            let id2 = id.clone();
            if let Ok(Some(fresh)) = api::db(s.clone(), move |db| {
                let toks = crate::accounts::store::tokens(db, &home2, "claude", &id2)?
                    .unwrap_or_default();
                Ok(toks["accessToken"].as_str().map(str::to_string))
            })
            .await
            {
                if !fresh.is_empty() {
                    access_token = fresh;
                }
            }
        }
    }
    Some(ProxyAccount {
        id,
        email,
        access_token,
    })
}

pub async fn on_success(s: &Server, account_id: &str) {
    s.proxy.retry_counts.lock().unwrap().remove(account_id);
    let id = account_id.to_string();
    let _ = api::db(s.clone(), move |db| {
        if let Some(mut acct) = crate::accounts::store::account(db, "claude", &id)? {
            let count = acct["totalRequests"].as_i64().unwrap_or(0) + 1;
            acct["totalRequests"] = json!(count);
            acct["lastUsedAt"] = json!(chrono::Utc::now().timestamp());
            if acct["status"] == "cooldown" {
                acct["status"] = json!("active");
                acct["cooldownUntil"] = Value::Null;
            }
            crate::accounts::store::update(db, "claude", &acct)?;
        }
        Ok(())
    })
    .await;
}

pub async fn on_rate_limit(s: &Server, account_id: &str) {
    apply_backoff(s, account_id, BACKOFF_BASE_SECS).await;
}

pub async fn on_auth_error(s: &Server, account_id: &str) {
    apply_backoff(s, account_id, AUTH_BACKOFF_BASE_SECS).await;
}

async fn apply_backoff(s: &Server, account_id: &str, base_secs: i64) {
    let retries = {
        let mut map = s.proxy.retry_counts.lock().unwrap();
        let entry = map.entry(account_id.to_string()).or_insert(0);
        *entry += 1;
        *entry
    };
    let id = account_id.to_string();
    let _ = api::db(s.clone(), move |db| {
        let cooldown_on = settings_store::get(db, "account_cooldown_enabled")? == Some(json!(true));
        if !cooldown_on {
            return Ok(());
        }
        let mult = 1i64.checked_shl((retries - 1).min(20)).unwrap_or(i64::MAX);
        let backoff = base_secs.saturating_mul(mult).min(BACKOFF_MAX_SECS);
        let until = chrono::Utc::now().timestamp() + backoff;
        if let Some(mut acct) = crate::accounts::store::account(db, "claude", &id)? {
            acct["status"] = json!("cooldown");
            acct["cooldownUntil"] = json!(until);
            crate::accounts::store::update(db, "claude", &acct)?;
        }
        Ok(())
    })
    .await;
}

fn curl_quote(text: &str) -> Result<String, String> {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{0b}' => out.push_str("\\v"),
            '\0' => return Err("Request text contains a NUL byte".into()),
            c => out.push(c),
        }
    }
    out.push('"');
    Ok(out)
}

pub fn parse_model(body: &str) -> Option<String> {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("model")?.as_str().map(str::to_string))
}

/// How one direct forward differs from a plain one.
#[derive(Default)]
pub(super) struct DirectOpts {
    /// Added to the message of an upstream JSON error, so the caller learns how PPM routed the request.
    pub(super) error_note: Option<&'static str>,
    /// A concurrency place held until the response stream ends.
    pub(super) slot: Option<TurnSlot>,
}

/// Forward directly to `https://api.anthropic.com{path}` (respects `HTTPS_PROXY` and
/// `CURL_CA_BUNDLE`, passes headers & body via stdin/temp file so the credential never appears in
/// argv, and streams the upstream response body without buffering to EOF). The body goes as sent, byte for byte.
#[allow(clippy::too_many_arguments)]
pub(super) async fn forward_direct(
    s: &Server,
    path: &str,
    method: &str,
    req_headers: &[(String, String)],
    body: &str,
    account: &ProxyAccount,
    caller: &CallerMeta,
    opts: DirectOpts,
) -> Response {
    let start = Instant::now();
    let url = format!("{}{path}", api_base());
    let DirectOpts { error_note, slot } = opts;

    let upstream_headers = upstream_headers(req_headers, &account.access_token);

    let mut cfg = match (curl_quote(method), curl_quote(&url)) {
        (Ok(m), Ok(u)) => format!("request = {m}\nurl = {u}\n"),
        _ => return anthropic_error(StatusCode::BAD_GATEWAY, "Invalid upstream request"),
    };
    for (k, v) in &upstream_headers {
        if v.contains(['\r', '\n', '\0']) || k.contains(['\r', '\n', '\0', ':']) {
            continue;
        }
        if let Ok(q) = curl_quote(&format!("{k}: {v}")) {
            cfg.push_str(&format!("header = {q}\n"));
        }
    }

    let mut body_file = None;
    if !body.is_empty() {
        use std::io::Write;
        let Ok(mut f) = tempfile::NamedTempFile::new() else {
            return anthropic_error(StatusCode::BAD_GATEWAY, "Could not stage request body");
        };
        if f.write_all(body.as_bytes()).is_err() {
            return anthropic_error(StatusCode::BAD_GATEWAY, "Could not write request body");
        }
        if let Ok(q) = curl_quote(&format!("@{}", f.path().display())) {
            cfg.push_str(&format!("data-binary = {q}\n"));
        }
        body_file = Some(f);
    }

    let mut child = match Command::new("curl")
        .args([
            "-q",
            "--silent",
            "--show-error",
            "--no-buffer",
            "--globoff",
            "--proto",
            "=http,https",
            "--max-time",
            "300",
            "--include",
            "--config",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            let duration_ms = start.elapsed().as_millis() as i64;
            insert_proxy_request(
                s,
                path,
                parse_model(body),
                Some(account.id.clone()),
                Some(account.label().to_string()),
                caller,
                "error",
                Some(duration_ms),
            )
            .await;
            return anthropic_error(StatusCode::BAD_GATEWAY, format!("curl failed: {e}"));
        }
    };

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(cfg.as_bytes()).await;
    }

    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let mut reader = BufReader::new(stdout);

    // Parse HTTP response status & headers (skipping 1xx interim responses and proxy 200 CONNECT blocks).
    let (status_code, resp_headers) = match read_http_head(&mut reader).await {
        Ok(v) => v,
        Err(msg) => {
            let mut err_buf = String::new();
            let mut er = BufReader::new(stderr);
            let _ = er.read_to_string(&mut err_buf).await;
            let _ = child.wait().await;
            drop(body_file);
            let duration_ms = start.elapsed().as_millis() as i64;
            insert_proxy_request(
                s,
                path,
                parse_model(body),
                Some(account.id.clone()),
                Some(account.label().to_string()),
                caller,
                "error",
                Some(duration_ms),
            )
            .await;
            let detail = err_buf.trim();
            return anthropic_error(
                StatusCode::BAD_GATEWAY,
                if detail.is_empty() { msg } else { detail.to_string() },
            );
        }
    };

    s.proxy.inc_request_count();
    let duration_ms = start.elapsed().as_millis() as i64;
    let req_status = if status_code == 429 {
        on_rate_limit(s, &account.id).await;
        "rate_limited"
    } else if status_code == 401 {
        on_auth_error(s, &account.id).await;
        "error"
    } else if (200..300).contains(&status_code) {
        on_success(s, &account.id).await;
        "success"
    } else {
        "error"
    };
    insert_proxy_request(
        s,
        path,
        parse_model(body),
        Some(account.id.clone()),
        Some(account.label().to_string()),
        caller,
        req_status,
        Some(duration_ms),
    )
    .await;

    // An upstream error on a routed request: read it whole (it is small), add the note to its message, keep its
    // status, type and request id. Anything that is not Anthropic's JSON error shape goes back as it came.
    if let (Some(note), false) = (error_note, (200..300).contains(&status_code)) {
        let mut raw = Vec::new();
        let read = (&mut reader)
            .take(MAX_ERROR_BODY_BYTES as u64 + 1)
            .read_to_end(&mut raw)
            .await;
        if let Err(e) = read {
            // A cut-off error body is not passed on as if whole; curl is stopped and the place given back now.
            let _ = child.kill().await;
            drop(body_file);
            drop(slot);
            return anthropic_error(StatusCode::BAD_GATEWAY, format!("upstream error body could not be read: {e}"));
        }
        if raw.len() <= MAX_ERROR_BODY_BYTES {
            let _ = child.wait().await;
            drop(body_file);
            drop(slot);
            let out = error_body_with_note(&raw, note).unwrap_or(raw);
            let mut resp = Response::new(Body::from(out));
            *resp.status_mut() = StatusCode::from_u16(status_code).unwrap_or(StatusCode::BAD_GATEWAY);
            copy_returned_headers(&mut resp, resp_headers);
            return resp;
        }
        // Too large to be an error JSON: send what was read, then the rest as a stream.
        let head = stream::once(async move { Ok::<Bytes, std::io::Error>(Bytes::from(raw)) });
        let rest = upstream_stream(reader, child, body_file, slot);
        let mut resp = Response::new(Body::from_stream(futures_util::StreamExt::chain(head, rest)));
        *resp.status_mut() = StatusCode::from_u16(status_code).unwrap_or(StatusCode::BAD_GATEWAY);
        copy_returned_headers(&mut resp, resp_headers);
        return resp;
    }

    let body_stream = upstream_stream(reader, child, body_file, slot);
    let mut resp = Response::new(Body::from_stream(body_stream));
    *resp.status_mut() = StatusCode::from_u16(status_code).unwrap_or(StatusCode::BAD_GATEWAY);
    copy_returned_headers(&mut resp, resp_headers);
    resp
}

/// The upstream headers a caller gets back, and CORS.
fn copy_returned_headers(resp: &mut Response, resp_headers: Vec<(String, String)>) {
    let h = resp.headers_mut();
    for (k, v) in resp_headers {
        if is_returned_header(&k) {
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(&v),
            ) {
                h.insert(hn, hv);
            }
        }
    }
    h.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
}

/// Streams the rest of curl's stdout without buffering to EOF. On EOF, curl's exit status is checked so a
/// mid-stream upstream reset reaches the caller as a stream error instead of a clean end. `slot` is held until then.
fn upstream_stream(
    reader: BufReader<tokio::process::ChildStdout>,
    child: tokio::process::Child,
    body_file: Option<tempfile::NamedTempFile>,
    slot: Option<TurnSlot>,
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> {
    stream::unfold(
        Some((reader, child, body_file, slot)),
        |state| async move {
            let (mut reader, mut child, body_file, slot) = state?;
            let mut buf = vec![0u8; 8192];
            match reader.read(&mut buf).await {
                Ok(0) => {
                    let status = child.wait().await;
                    drop(body_file);
                    drop(slot);
                    match status {
                        Ok(s) if s.success() => None,
                        Ok(s) => Some((
                            Err(std::io::Error::new(
                                std::io::ErrorKind::UnexpectedEof,
                                format!("upstream stream ended abnormally ({s})"),
                            )),
                            None,
                        )),
                        Err(e) => Some((Err(e), None)),
                    }
                }
                Ok(n) => {
                    buf.truncate(n);
                    Some((
                        Ok::<Bytes, std::io::Error>(Bytes::from(buf)),
                        Some((reader, child, body_file, slot)),
                    ))
                }
                Err(e) => {
                    let _ = child.kill().await;
                    drop(body_file);
                    drop(slot);
                    Some((Err(e), None))
                }
            }
        },
    )
}

async fn read_http_head(
    reader: &mut BufReader<tokio::process::ChildStdout>,
) -> Result<(u16, Vec<(String, String)>), String> {
    loop {
        let mut status_line = String::new();
        let n = reader
            .read_line(&mut status_line)
            .await
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("Empty response from upstream".into());
        }
        let parts: Vec<&str> = status_line.split_whitespace().collect();
        let status: u16 = parts
            .get(1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| "Malformed HTTP status line".to_string())?;
        let is_connect_established =
            status == 200 && status_line.to_ascii_lowercase().contains("connection established");
        let mut headers = Vec::new();
        loop {
            let mut line = String::new();
            let m = reader
                .read_line(&mut line)
                .await
                .map_err(|e| e.to_string())?;
            if m == 0 {
                return Err("Incomplete HTTP headers".into());
            }
            if line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
            }
        }
        if (100..200).contains(&status) || is_connect_established {
            continue;
        }
        return Ok((status, headers));
    }
}
