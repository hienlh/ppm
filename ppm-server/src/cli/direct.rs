//! Reusable offline in-process route executor for CLI commands that fall back to direct DB
//! access **only** when [`ClientError::ServerDown`] (`Discovery::None`) proves no PPM instance
//! holds the database (`b22b8718:src/cli/commands/projects-cmd-request.ts`, `settings-request.ts`,
//! etc.).
//!
//! Runs the exact production Axum router via [`tower::ServiceExt::oneshot`] so validation,
//! transactions, and error payloads are never duplicated.

use super::client::{in_ai_chat, note_direct_write, CliClient, CliContext, ClientError};
use axum::{
    body::{to_bytes, Body},
    http::{Method, Request},
};
use serde_json::{json, Value};
use std::time::Duration;
use tower::ServiceExt;

const MAX_DIRECT_BODY_BYTES: usize = 32 * 1024 * 1024;

/// Executes `/api<path>` against an offline in-process Axum router backed by `ctx.home`/`ctx.db_file`.
pub(crate) async fn oneshot_api(
    ctx: &CliContext,
    method: &str,
    path: &str,
    content_type: Option<&str>,
    body: Option<Vec<u8>>,
) -> Result<Value, ClientError> {
    let (server, direct_token) = crate::open_offline_server(&ctx.home, &ctx.db_file)
        .map_err(ClientError::ServerRefused)?;
    // The routes read Claude chats through the SDK host when `ai.claude_sdk_host` is on, here as in the server.
    let switch_db = crate::storage::open_db_file_readonly(&ctx.home, &ctx.db_file).ok();
    crate::chat::sdk_host::init_cli(switch_db.as_ref(), &ctx.home);
    let app = crate::build_app(server, "cli-direct".into(), false);

    let http_method: Method = method
        .parse()
        .map_err(|e| ClientError::ServerRefused(format!("invalid HTTP method {method}: {e}")))?;
    let uri = format!("/api{path}");
    let mut builder = Request::builder()
        .method(http_method)
        .uri(&uri)
        .header("X-PPM-Request", "1")
        .header("Authorization", format!("Bearer {direct_token}"));
    if in_ai_chat() {
        builder = builder.header("X-PPM-AI-Chat", "1");
    }
    if let Some(ct) = content_type {
        builder = builder.header("Content-Type", ct);
    }
    let req = builder
        .body(match body {
            Some(b) => Body::from(b),
            None => Body::empty(),
        })
        .map_err(|e| ClientError::ServerRefused(format!("failed to build offline request: {e}")))?;

    let resp = app
        .oneshot(req)
        .await
        .map_err(|e| ClientError::ServerRefused(format!("offline route failed: {e}")))?;
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), MAX_DIRECT_BODY_BYTES)
        .await
        .map_err(|e| ClientError::ServerRefused(format!("failed to read offline response: {e}")))?;
    let parsed: Option<Value> = serde_json::from_slice(&bytes).ok();
    let ok_flag = parsed.as_ref().is_some_and(|v| v["ok"] == true);
    if !ok_flag {
        let msg = parsed
            .as_ref()
            .and_then(|v| v["error"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
        return Err(ClientError::ServerHttp(msg));
    }
    Ok(parsed
        .and_then(|mut v| v.get_mut("data").map(Value::take))
        .unwrap_or(Value::Null))
}

/// Calls `/api<path>` on the running PPM server, falling back to [`oneshot_api`] ONLY when
/// [`ClientError::ServerDown`] (`Discovery::None`) occurs. Prints [`note_direct_write`] before
/// any non-GET offline execution.
pub(crate) async fn request_with_fallback(
    client: &mut CliClient,
    method: &str,
    path: &str,
    body: Option<Value>,
    timeout: Duration,
) -> Result<Value, ClientError> {
    let payload_bytes = if method == "GET" {
        None
    } else {
        let val = body.unwrap_or_else(|| json!({}));
        Some(serde_json::to_vec(&val).unwrap_or_else(|_| b"{}".to_vec()))
    };
    let ct = if method == "GET" {
        None
    } else {
        Some("application/json")
    };
    request_raw_with_fallback(client, method, path, ct, payload_bytes.as_deref(), timeout).await
}

/// Raw-body counterpart of [`request_with_fallback`] (for `multipart/form-data`, etc.).
pub(crate) async fn request_raw_with_fallback(
    client: &mut CliClient,
    method: &str,
    path: &str,
    content_type: Option<&str>,
    body: Option<&[u8]>,
    timeout: Duration,
) -> Result<Value, ClientError> {
    match client
        .request_raw(method, path, content_type, body, timeout)
        .await
    {
        Ok(data) => Ok(data),
        Err(ClientError::ServerDown(_)) => {
            if method != "GET" {
                note_direct_write(&client.context().db_path)?;
            }
            oneshot_api(
                client.context(),
                method,
                path,
                content_type,
                body.map(|b| b.to_vec()),
            )
            .await
        }
        Err(other) => Err(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[tokio::test]
    async fn direct_fallback_executes_project_routes_offline_and_refuses_strict_instance() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("ppm-home");
        let repo = dir.path().join("demo-proj");
        fs::create_dir_all(&repo).unwrap();
        // The database's own port, free: the default 8080 may hold a real PPM (the Mac this suite runs on has one),
        // and the client refuses to write while anything answers on the configured port.
        fs::create_dir_all(&home).unwrap();
        let free = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
        crate::storage::open(&home)
            .unwrap()
            .execute("INSERT INTO settings(key,value) VALUES('port',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [free.to_string()])
            .unwrap();

        // 1. Offline add via fallback when no server runs.
        let ctx = CliContext {
            home: home.clone(),
            profile: None,
            db_file: "ppm-rs.db".into(),
            db_path: home.join("ppm-rs.db"),
            strict_instance: None,
        };
        let mut client = CliClient::new(ctx);
        let added = request_with_fallback(
            &mut client,
            "POST",
            "/projects",
            Some(json!({ "path": repo.to_string_lossy() })),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(added["name"], "demo-proj");

        // 2. Strict --instance mismatch returns ServerRefused and MUST NOT fall back to direct DB.
        let bad_ctx = CliContext {
            home: home.clone(),
            profile: None,
            db_file: "ppm-rs.db".into(),
            db_path: home.join("ppm-rs.db"),
            strict_instance: Some("999999".into()),
        };
        let mut bad_client = CliClient::new(bad_ctx);
        let err = request_with_fallback(
            &mut bad_client,
            "PATCH",
            "/projects/demo-proj",
            Some(json!({ "name": "should-not-rename" })),
            Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ClientError::ServerRefused(_)), "got: {err}");

        let list = oneshot_api(client.context(), "GET", "/projects", None, None)
            .await
            .unwrap();
        assert_eq!(list.as_array().unwrap().len(), 1);
        assert_eq!(list[0]["name"], "demo-proj");
    }
}
