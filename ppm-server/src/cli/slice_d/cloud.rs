//! Slice (d) — `ppm cloud` (`cloud.ts` + `cloud-cmd-link.ts`, `76b70b9d1`): PPM Cloud sign-in, the
//! machine's link and its alias.
//!
//! `login`, `logout`, `status`, `devices` and `alias get` work on the cloud files in the PPM folder
//! and talk to PPM Cloud from this process, as the reference does. `link`, `unlink` and
//! `alias set|remove` go through `/api/cloud` on the running PPM (so a link made here starts that
//! server's heartbeat at once) and, with no PPM running, run here after the direct-write notice.
//! `link` and `alias set` are refused from an AI chat (advisory): both make a public address for
//! this machine that lasts until someone removes it.

use super::{
    cmdr::{Cmd, Matches},
    ext::js_stringify,
    fail, js_field, js_to_number, js_truthy, js_value_string, refuse_in_ai_chat, C_GREEN, C_RESET,
};
use crate::{
    basic::settings_store,
    cli::{
        client::{note_direct_write, CliClient, CliContext, ClientError},
        slice_c::project_ctx::open_db_readonly_if_present,
    },
    network::cloud::{self as svc, CloudAuth, DEFAULT_CLOUD_URL},
    notifications::http,
};
use serde_json::{json, Map, Value};
use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

const CLOUD_PANE: &str = "the Share button → PPM Cloud";
/// `serverRequest`'s own bound.
const SERVER_TIMEOUT: Duration = Duration::from_secs(30);
/// What the reference's `fetch` would wait on PPM Cloud (no bound of its own; this is generous).
const CLOUD_TIMEOUT: u64 = 30;
const LOGIN_TIMEOUT: Duration = Duration::from_secs(120);

pub(super) fn family() -> Cmd {
    Cmd::new("cloud", "PPM Cloud — device registry + tunnel URL sync")
        .sub(
            Cmd::new("login", "Sign in with Google")
                .opt("--url <url>", "Cloud URL override")
                .opt("--device-code", "Force device code flow (for remote terminals)"),
        )
        .sub(Cmd::new("logout", "Sign out from PPM Cloud"))
        .sub(Cmd::new("status", "Show PPM Cloud connection status").opt("--json", "Output as JSON"))
        .sub(Cmd::new("devices", "List all registered devices from cloud").opt("--json", "Output as JSON"))
        .sub(
            Cmd::new("link", "Register this machine in PPM Cloud (needs `ppm cloud login`). Refused from an AI chat")
                .opt("--name <name>", "The name PPM Cloud shows (default: this machine's device name)"),
        )
        .sub(Cmd::new("unlink", "Remove this machine from PPM Cloud (its permanent link stops working)"))
        .sub(
            Cmd::new("alias", "Manage machine alias (vanity URL slug)")
                .sub(Cmd::new(
                    "set <slug>",
                    "Set alias for this machine (e.g. ppm cloud alias set macbook), through the running PPM. Refused from an AI chat",
                ))
                .sub(Cmd::new("get", "Show current alias for this machine"))
                .sub(Cmd::new("remove", "Remove alias for this machine, through the running PPM")),
        )
}

pub(super) async fn run(ctx: CliContext, m: Matches) {
    match (m.path.get(1).map(String::as_str), m.path.get(2).map(String::as_str)) {
        (Some("login"), _) => login(&ctx, &m).await,
        (Some("logout"), _) => logout(&ctx.home).await,
        (Some("status"), _) => status(&ctx.home, m.flag("--json")),
        (Some("devices"), _) => devices(&ctx.home, m.flag("--json")).await,
        (Some("link"), _) => link(ctx, m.value("--name").filter(|n| !n.is_empty()).map(str::to_owned)).await,
        (Some("unlink"), _) => unlink(ctx).await,
        (Some("alias"), Some("set")) => alias_set(ctx, m.arg(0).unwrap_or_default()).await,
        (Some("alias"), Some("get")) => alias_get(&ctx.home).await,
        (Some("alias"), Some("remove")) => alias_remove(ctx).await,
        other => unreachable!("not a cloud command: {other:?}"),
    }
}

/// A setting as `configService.get` gives it, read from the database if there is one.
fn config_value(ctx: &CliContext, key: &str) -> Option<Value> {
    let db = open_db_readonly_if_present(ctx).ok().flatten()?;
    settings_store::get(&db, key).ok().flatten()
}

/// `configService.get("device_name") as string`, for `linkDevice`.
fn configured_device_name(ctx: &CliContext) -> Option<String> {
    config_value(ctx, "device_name").and_then(|v| v.as_str().map(str::to_owned))
}

// =========================================================================
// link / unlink / alias set|remove, through the running PPM
// =========================================================================

/// `cloudRequest`: the running PPM's `/api/cloud<sub>`, or — only when no PPM holds the database —
/// `here` in this process after the direct-write notice.
async fn cloud_request<F, Fut>(ctx: CliContext, method: &str, sub: &str, body: Value, here: F) -> Value
where
    F: FnOnce(PathBuf) -> Fut,
    Fut: std::future::Future<Output = Result<Value, String>>,
{
    let home = ctx.home.clone();
    let mut client = CliClient::new(ctx);
    match client.request(method, &format!("/cloud{sub}"), Some(body), SERVER_TIMEOUT).await {
        Ok(v) => return v,
        Err(ClientError::ServerDown(_)) => {}
        Err(other) => fail(&other.to_string()),
    }
    if let Err(e) = note_direct_write(&client.context().db_path) {
        fail(&e.to_string());
    }
    here(home).await.unwrap_or_else(|e| fail(&e))
}

async fn link(ctx: CliContext, name: Option<String>) {
    refuse_in_ai_chat("This machine's PPM Cloud link", CLOUD_PANE);
    let body = name.as_ref().map_or_else(|| json!({}), |n| json!({ "name": n }));
    // The configured name, should the link run here (a read of the database, nothing more).
    let configured = configured_device_name(&ctx);
    let linked = cloud_request(ctx, "POST", "/link", body, |home| async move {
        let device = svc::link_device(&home, name, configured).await?;
        Ok(json!({ "name": device.name }))
    })
    .await;
    println!("{C_GREEN}✓{C_RESET} Machine linked: {}", js_field(&linked, "name"));
}

async fn unlink(ctx: CliContext) {
    cloud_request(ctx, "POST", "/unlink", json!({}), |home| async move {
        svc::unlink_device(&home).await;
        Ok(Value::Null)
    })
    .await;
    println!("{C_GREEN}✓{C_RESET} Machine unlinked");
}

async fn alias_set(ctx: CliContext, slug: &str) {
    refuse_in_ai_chat("This machine's PPM Cloud alias", CLOUD_PANE);
    let home = ctx.home.clone();
    let owned = slug.to_owned();
    let result = cloud_request(ctx, "PATCH", "/alias", json!({ "slug": slug }), |home| async move {
        let mut out = Map::new();
        if let Some(slug) = svc::set_alias(&home, &owned).await? {
            out.insert("slug".into(), slug);
        }
        Ok(Value::Object(out))
    })
    .await;
    // `aliasUrl`: the address the slug makes, from this machine's link (the folder the server reads).
    let slug = js_field(&result, "slug");
    match svc::get_cloud_device(&home) {
        Some(device) => println!("Alias set: {}/{slug}", device.cloud_url),
        None => println!("Alias set: {slug}"),
    }
}

async fn alias_remove(ctx: CliContext) {
    cloud_request(ctx, "PATCH", "/alias", json!({ "slug": null }), |home| async move {
        svc::remove_alias(&home).await?;
        Ok(Value::Null)
    })
    .await;
    println!("Alias removed.");
}

// =========================================================================
// alias get / status / devices / logout: this process
// =========================================================================

async fn alias_get(home: &Path) {
    let Some(device) = svc::get_cloud_device(home) else {
        eprintln!("Not linked. Run: ppm cloud link");
        std::process::exit(1);
    };
    match svc::get_alias_slug(home).await {
        Ok(slug) if js_truthy(&slug) => println!("Current alias: {}/{}", device.cloud_url, js_value_string(&slug)),
        Ok(_) => println!("No alias set. Run: ppm cloud alias set <slug>"),
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    }
}

fn status(home: &Path, json_out: bool) {
    let auth = svc::get_cloud_auth(home);
    let device = svc::get_cloud_device(home);
    if json_out {
        let v = json!({
            "logged_in": auth.is_some(),
            "email": auth.as_ref().map(|a| a.email.as_str()),
            "cloud_url": auth.as_ref().map(|a| a.cloud_url.as_str()),
            "linked": device.is_some(),
            "device_name": device.as_ref().map(|d| d.name.as_str()),
            "device_id": device.as_ref().map(|d| d.device_id.as_str()),
        });
        return println!("{}", js_stringify(&v, None));
    }
    println!("\n  PPM Cloud status\n");
    match &auth {
        Some(a) => {
            println!("  Logged in:  {}", a.email);
            println!("  Cloud URL:  {}", a.cloud_url);
        }
        None => {
            println!("  Logged in:  no");
            println!("  Run 'ppm cloud login' to sign in.");
        }
    }
    match &device {
        Some(d) => {
            println!("  Machine:    {} ({}...)", d.name, utf16_prefix(&d.device_id, 8));
            println!("  Linked at:  {}", d.linked_at);
        }
        None => {
            println!("  Machine:    not linked");
            if auth.is_some() {
                println!("  Run 'ppm cloud login' to re-link this machine.");
            }
        }
    }
    println!();
}

/// `text.slice(0, n)`: the first `n` UTF-16 code units (a split surrogate pair keeps its half).
fn utf16_prefix(text: &str, n: usize) -> String {
    String::from_utf16_lossy(&text.encode_utf16().take(n).collect::<Vec<u16>>())
}

/// `new Date(value).toLocaleString()` in en-US (`12/4/2026, 4:30:05 AM`), in the machine's zone.
fn locale_date_time(value: &Value) -> String {
    use chrono::TimeZone;
    let at = match value {
        Value::Number(n) => n.as_f64().and_then(|ms| chrono::Utc.timestamp_millis_opt(ms as i64).single()),
        Value::String(s) => chrono::DateTime::parse_from_rfc3339(s).ok().map(|t| t.with_timezone(&chrono::Utc)),
        _ => None,
    };
    match at {
        Some(t) => t.with_timezone(&chrono::Local).format("%-m/%-d/%Y, %-I:%M:%S %p").to_string(),
        None => "Invalid Date".into(),
    }
}

/// One device of `ppm cloud devices`, as the reference prints it.
fn device_lines(d: &Value) -> Vec<String> {
    let status = if d.get("computedStatus").and_then(Value::as_str) == Some("online") { "● online " } else { "○ offline" };
    let url = if js_truthy(&d["tunnelUrl"]) { js_value_string(&d["tunnelUrl"]) } else { "(no tunnel)".into() };
    let last_seen = if js_truthy(&d["lastHeartbeat"]) { locale_date_time(&d["lastHeartbeat"]) } else { "never".into() };
    let version = if js_truthy(&d["version"]) { js_value_string(&d["version"]) } else { "unknown".into() };
    vec![
        format!("  {}", js_field(d, "name")),
        format!("    Status:    {status}"),
        format!("    Tunnel:    {url}"),
        format!("    Last seen: {last_seen}"),
        format!("    Version:   {version}"),
        String::new(),
    ]
}

async fn devices(home: &Path, json_out: bool) {
    let devices = match svc::list_devices(home).await {
        Ok(d) => d,
        Err(e) => {
            eprintln!("  ✗  Failed: {e}\n");
            std::process::exit(1);
        }
    };
    if json_out {
        let mut out = Map::new();
        if let Some(d) = &devices {
            out.insert("devices".into(), d.clone());
        }
        return println!("{}", js_stringify(&Value::Object(out), None));
    }
    let list: &[Value] = devices.as_ref().and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    if list.is_empty() {
        return println!("  No devices registered.\n");
    }
    println!("\n  PPM Cloud devices ({})\n", list.len());
    for d in list {
        for line in device_lines(d) {
            println!("{line}");
        }
    }
}

async fn logout(home: &Path) {
    let Some(auth) = svc::get_cloud_auth(home) else {
        return println!("  Not logged in.\n");
    };
    // Unlink first: still logged out when Cloud cannot be reached.
    if svc::get_cloud_device(home).is_some() {
        svc::unlink_device(home).await;
        println!("  ✓  Machine unlinked");
    }
    svc::remove_cloud_auth(home);
    println!("  ✓  Logged out (was: {})\n", auth.email);
}

// =========================================================================
// login
// =========================================================================

async fn login(ctx: &CliContext, m: &Matches) {
    let home = &ctx.home;
    let cloud_url = m
        .value("--url")
        .filter(|u| !u.is_empty())
        .map(str::to_owned)
        .or_else(|| config_value(ctx, "cloud_url").filter(js_truthy).map(|v| js_value_string(&v)))
        .unwrap_or_else(|| DEFAULT_CLOUD_URL.to_owned());

    if let Some(existing) = svc::get_cloud_auth(home) {
        println!("  Already logged in as {}", existing.email);
        if svc::get_cloud_device(home).is_none() {
            match svc::link_device(home, None, configured_device_name(ctx)).await {
                Ok(device) => println!("  ✓  Machine linked: {}\n", device.name),
                Err(e) => eprintln!("  ⚠  Auto-link failed: {e}"),
            }
        } else {
            println!("  Run 'ppm cloud logout' to switch accounts.");
        }
        println!();
        return;
    }

    let display_unset = std::env::var("DISPLAY").map_or(true, |d| d.is_empty());
    let use_device_code = m.flag("--device-code")
        || (display_unset && cfg!(target_os = "linux"))
        || std::env::var("PPM_TERMINAL").as_deref() == Ok("1");

    let mut callback_server = None;
    let outcome = if use_device_code {
        device_code_login(home, &cloud_url).await
    } else {
        match browser_login(home, &cloud_url).await {
            Ok((auth, server)) => {
                callback_server = Some(server);
                Ok(auth)
            }
            Err(_) => {
                println!("  Browser login failed, switching to device code flow...\n");
                device_code_login(home, &cloud_url).await
            }
        }
    };
    let auth = match outcome {
        Ok(auth) => auth,
        Err(e) => {
            eprintln!("  ✗  Login failed: {e}\n");
            std::process::exit(1);
        }
    };
    println!("\n  ✓  Logged in as {}", auth.email);
    match svc::link_device(home, None, configured_device_name(ctx)).await {
        Ok(device) => println!("  ✓  Machine linked: {}", device.name),
        Err(e) => eprintln!("  ⚠  Auto-link failed: {e}"),
    }
    println!();
    // The callback server stays up its half second after answering, as the reference's does.
    if let Some(server) = callback_server {
        let _ = server.await;
    }
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// `startDeviceCodeLogin` (RFC 8628): a short code entered on PPM Cloud from any browser.
async fn device_code_login(home: &Path, cloud_url: &str) -> Result<CloudAuth, String> {
    let start = http::request(
        "POST",
        &format!("{cloud_url}/auth/device-code"),
        &[("Content-Type", "application/json")],
        None,
        CLOUD_TIMEOUT,
    )
    .await?;
    if !(200..300).contains(&start.status) {
        return Err(format!("Failed to initiate device code: {}", start.status));
    }
    let data = svc::bun_json(&start.body)?;

    // The box's first line is out before `data.verification_uri` can throw (a TypeError on `null`).
    println!("\n  ┌──────────────────────────────────────────┐");
    svc::js_prop(&data, "verification_uri", "data.verification_uri")?;
    println!("  │  Visit: {}", js_field(&data, "verification_uri"));
    println!("  │  Enter code: {}", js_field(&data, "user_code"));
    println!("  └──────────────────────────────────────────┘\n");

    // `(data.interval || 5) * 1000` and `Date.now() + data.expires_in * 1000`.
    let interval = if js_truthy(&data["interval"]) { js_to_number(data.get("interval")) } else { 5.0 } * 1000.0;
    let deadline = now_ms() + js_to_number(data.get("expires_in")) * 1000.0;
    let poll_body = json!({ "device_code": data.get("device_code") }).to_string();

    while now_ms() < deadline {
        if interval.is_finite() && interval > 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(interval / 1000.0)).await;
        }
        let Ok(poll) = http::request(
            "POST",
            &format!("{cloud_url}/auth/device-code/poll"),
            &[("Content-Type", "application/json")],
            Some(&poll_body),
            CLOUD_TIMEOUT,
        )
        .await
        else {
            continue; // a network error: keep polling
        };
        if !(200..300).contains(&poll.status) {
            if poll.status == 410 {
                return Err("Code expired. Try again.".into());
            }
            continue;
        }
        // A body that is not JSON, or `null` (`result.status` throws), is caught: keep polling.
        let Ok(result) = svc::bun_json(&poll.body) else {
            continue;
        };
        if result.is_null() {
            continue;
        }
        if result.get("status").and_then(Value::as_str) == Some("approved")
            && js_truthy(&result["access_token"])
            && js_truthy(&result["email"])
        {
            let auth = CloudAuth {
                access_token: js_value_string(&result["access_token"]),
                refresh_token: String::new(),
                email: js_value_string(&result["email"]),
                cloud_url: cloud_url.to_owned(),
                saved_at: now_iso(),
            };
            // A save that throws is caught by the poll's own `catch`: only an "expired" error
            // ends the loop, anything else keeps polling until the code runs out.
            match svc::save_cloud_auth(home, &auth) {
                Ok(()) => return Ok(auth),
                Err(e) if e.contains("expired") => return Err(e),
                Err(_) => continue,
            }
        }
        // Still pending: a dot.
        print!(".");
        let _ = std::io::stdout().flush();
    }
    Err("Login timed out. Try again.".into())
}

fn now_ms() -> f64 {
    chrono::Utc::now().timestamp_millis() as f64
}

fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn success_html(email: &str) -> String {
    format!(
        "<!DOCTYPE html><html><body style=\"font-family:system-ui;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0;background:#0a0a0a;color:#fff\">\n<div style=\"text-align:center\"><h1>✓ Logged in</h1><p>Logged in as <b>{}</b></p><p style=\"color:#888\">You can close this tab and return to the terminal.</p></div></body></html>",
        html_escape(email)
    )
}

fn error_html(message: &str) -> String {
    format!(
        "<!DOCTYPE html><html><body style=\"font-family:system-ui;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0;background:#0a0a0a;color:#fff\">\n<div style=\"text-align:center\"><h1>✗ Login Failed</h1><p>{message}</p></div></body></html>"
    )
}

/// `openBrowser`: the platform's opener, its output dropped and its failure ignored.
fn open_browser(url: &str) {
    let mut cmd = if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    } else if cfg!(windows) {
        let mut c = std::process::Command::new("cmd");
        c.args(["/c", "start", url]);
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    let _ = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

type LoginResult = Arc<Mutex<Option<tokio::sync::oneshot::Sender<Result<CloudAuth, String>>>>>;

/// `startLoginServer`: a callback server on a free port (every interface, as `Bun.serve` binds by
/// default) that PPM Cloud's Google sign-in redirects to. Answers the sign-in and the server task,
/// which stops half a second after the callback (at once on a callback missing its parameters).
/// What Bun prints for an error a `Bun.serve` handler threw, less the source excerpt and the stack
/// (which name the TS sources): an `fs` error is its message and its properties, then a blank line.
fn bun_handler_error(message: &str, path: &Path) -> String {
    let errno = match message.split(':').next() {
        Some("ENOENT") => Some(("ENOENT", -2)),
        Some("EACCES") => Some(("EACCES", -13)),
        Some("ENOTDIR") => Some(("ENOTDIR", -20)),
        Some("EISDIR") => Some(("EISDIR", -21)),
        _ => None,
    };
    match errno {
        Some((code, n)) => format!(
            "{message}\n    path: {},\n syscall: \"open\",\n   errno: {n},\n    code: \"{code}\"\n\n",
            serde_json::to_string(&path.display().to_string()).unwrap_or_default()
        ),
        None => format!("error: {message}\n\n"),
    }
}

async fn browser_login(home: &Path, cloud_url: &str) -> Result<(CloudAuth, tokio::task::JoinHandle<()>), String> {
    use axum::{extract::Request, response::IntoResponse};

    let listener = tokio::net::TcpListener::bind("0.0.0.0:0").await.map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let (result_tx, result_rx) = tokio::sync::oneshot::channel();
    let result_tx: LoginResult = Arc::new(Mutex::new(Some(result_tx)));
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let stop_tx = Arc::new(Mutex::new(Some(stop_tx)));
    let (home_buf, cloud) = (home.to_path_buf(), cloud_url.to_owned());

    let handler = {
        let (result_tx, stop_tx) = (result_tx.clone(), stop_tx.clone());
        move |req: Request| {
            let (result_tx, stop_tx, home, cloud) = (result_tx.clone(), stop_tx.clone(), home_buf.clone(), cloud.clone());
            async move {
                let method = req.method().to_string();
                if req.uri().path() != "/callback" {
                    return (axum::http::StatusCode::NOT_FOUND, "Not found").into_response();
                }
                let params: Vec<(String, String)> = url::form_urlencoded::parse(req.uri().query().unwrap_or("").as_bytes())
                    .into_owned()
                    .collect();
                let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).filter(|v| !v.is_empty());
                let html = |body: String| ([(axum::http::header::CONTENT_TYPE, "text/html")], body).into_response();
                let send = |r: Result<CloudAuth, String>| {
                    if let Some(tx) = result_tx.lock().unwrap().take() {
                        let _ = tx.send(r);
                    }
                };
                let stop_now = || {
                    if let Some(tx) = stop_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                };
                let (Some(access_token), Some(email)) = (get("access_token"), get("email")) else {
                    stop_now();
                    send(Err("OAuth callback missing required parameters".into()));
                    return html(error_html("Login failed — missing parameters"));
                };
                let auth = CloudAuth {
                    access_token,
                    refresh_token: get("refresh_token").unwrap_or_default(),
                    email: email.clone(),
                    cloud_url: cloud,
                    saved_at: now_iso(),
                };
                // `saveCloudAuth` throws inside Bun.serve's `fetch`: Bun reports the error, answers 500
                // and the sign-in is not resolved, so the CLI waits out its timeout and falls back.
                // Deliberately unlike Bun, the request line names the path only: Bun prints the whole
                // URL, whose query is the access token, the refresh token and the email.
                if let Err(e) = svc::save_cloud_auth(&home, &auth) {
                    eprint!("{}", bun_handler_error(&e, &svc::auth_file(&home)));
                    eprintln!("{method} - {} failed", req.uri().path());
                    return (
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        [(axum::http::header::CONTENT_TYPE, "text/html;charset=utf-8")],
                        "<!doctype html>\n<html><body>Internal Server Error</body></html>",
                    )
                        .into_response();
                }
                // The response goes out first; the server stops half a second later.
                let later = stop_tx.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    if let Some(tx) = later.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                });
                send(Ok(auth));
                html(success_html(&email))
            }
        }
    };
    let app = axum::Router::new().fallback(handler);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = stop_rx.await;
            })
            .await;
    });

    let login_url = format!("{cloud_url}/auth/google/login?cli_port={port}");
    open_browser(&login_url);
    println!("\n  Waiting for Google login...");
    println!("  If browser didn't open, visit: {login_url}\n");

    let outcome = match tokio::time::timeout(LOGIN_TIMEOUT, result_rx).await {
        Ok(Ok(r)) => r,
        Ok(Err(_)) => Err("Login server stopped".into()),
        Err(_) => Err("Login timed out after 120 seconds".into()),
    };
    match outcome {
        Ok(auth) => Ok((auth, server)),
        Err(e) => {
            if let Some(tx) = stop_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            let _ = server.await;
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_handler_fs_error_prints_as_bun_does() {
        let path = Path::new("/h/cloud-auth.json");
        assert_eq!(
            bun_handler_error("EISDIR: illegal operation on a directory, open '/h/cloud-auth.json'", path),
            "EISDIR: illegal operation on a directory, open '/h/cloud-auth.json'\n    path: \"/h/cloud-auth.json\",\n syscall: \"open\",\n   errno: -21,\n    code: \"EISDIR\"\n\n"
        );
        assert_eq!(bun_handler_error("boom", path), "error: boom\n\n");
    }

    #[test]
    fn a_device_prints_the_way_the_reference_does() {
        let d = json!({"name": "box", "computedStatus": "online", "tunnelUrl": "https://x.example", "lastHeartbeat": null, "version": ""});
        assert_eq!(
            device_lines(&d),
            ["  box", "    Status:    ● online ", "    Tunnel:    https://x.example", "    Last seen: never", "    Version:   unknown", ""]
        );
        let d = json!({"computedStatus": "offline", "lastHeartbeat": "garbage", "version": "1.2"});
        assert_eq!(
            device_lines(&d),
            ["  undefined", "    Status:    ○ offline", "    Tunnel:    (no tunnel)", "    Last seen: Invalid Date", "    Version:   1.2", ""]
        );
    }

    #[test]
    fn a_device_id_is_cut_at_eight_utf16_units() {
        assert_eq!(utf16_prefix("0123456789", 8), "01234567");
        assert_eq!(utf16_prefix("ab", 8), "ab");
    }

    #[test]
    fn the_callback_pages_escape_the_email_only() {
        assert!(success_html("a<b>&\"c").contains("<b>a&lt;b&gt;&amp;&quot;c</b>"));
        assert!(error_html("Login failed — missing parameters").contains("<p>Login failed — missing parameters</p>"));
    }
}
