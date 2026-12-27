//! Server-side headless PNG capture for `design_screenshot`
//! (`src/services/design/shots/design-shots.service.ts` + `src/services/session-collab/collab-design-shot.ts`).
use super::browser::{find_headless_browser, launch_headless_browser, NO_BROWSER_MESSAGE};
use crate::{
    api::{self, Failure},
    mcp_http::text_result,
    web_browser::cdp::CdpConnection,
    Server,
};
use base64::Engine;
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::broadcast::error::RecvError;

pub(crate) const SHOT_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1000;
pub(crate) const MAX_KEPT_SHOTS: usize = 300;
pub(crate) const CAPTURE_DEADLINE_MS: u64 = 120_000;
pub(crate) const MAX_SHOTS_PER_CALL: usize = 6;
pub(crate) const SHOT_WIDTH: u32 = 1280;
pub(crate) const SHOT_MAX_HEIGHT: u32 = 4000;
const LOAD_TIMEOUT_MS: u64 = 20_000;
const SETTLE_MS: u64 = 600;
const MAX_INLINE_BYTES: usize = 1_500_000;
const MAX_INLINE_TOTAL: usize = 4_000_000;

/// Exact mirror of `src/shared/design-cdn-hosts.ts`.
pub(crate) const DESIGN_CDN_HOSTS: &[&str] = &[
    "cdn.tailwindcss.com",
    "cdn.jsdelivr.net",
    "unpkg.com",
    "fonts.googleapis.com",
    "fonts.gstatic.com",
];

/// Mirrors JS `encodeURIComponent`: leaves `A-Z a-z 0-9 - _ . ! ~ * ' ( )` unescaped.
const JS_ENCODE_URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

#[derive(Clone, Debug)]
pub(crate) struct CapturedShot {
    pub(crate) id: String,
    pub(crate) slug: String,
    pub(crate) file: String,
    pub(crate) label: String,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) png: Vec<u8>,
}

pub(crate) struct AbortOnDrop(tokio::task::JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Whether the headless page may load `url`: its own token's files, the design CDNs over https,
/// or inline data/blob/about:blank (`design-shots.service.ts::shotRequestAllowed`).
pub(crate) fn shot_request_allowed(url: &str, own_prefix: &str) -> bool {
    if url == "about:blank" {
        return true;
    }
    if url
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("data:") || p.eq_ignore_ascii_case("blob:"))
    {
        return true;
    }
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    if parsed.as_str().starts_with(own_prefix) {
        return true;
    }
    parsed.scheme() == "https"
        && parsed
            .host_str()
            .is_some_and(|h| DESIGN_CDN_HOSTS.contains(&h))
}

pub(crate) fn content_url(base: &str, token: &str, slug: &str, file: &str) -> String {
    let encoded = file
        .split('/')
        .map(|seg| utf8_percent_encode(seg, JS_ENCODE_URI_COMPONENT).to_string())
        .collect::<Vec<_>>()
        .join("/");
    format!("{base}/api/design-preview/content/{token}/{slug}/{encoded}")
}

fn is_shot_png_name(name: &str) -> bool {
    name.strip_suffix(".png").is_some_and(|id| {
        id.len() == 32
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn random_shot_id() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    crate::platform::fill_random_bytes(&mut bytes)
        .map_err(|e| format!("Could not generate screenshot id: {e}"))?;
    let mut out = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

fn iso_now_ms() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Deletes shots past `SHOT_TTL_MS`, then the oldest past `MAX_KEPT_SHOTS`; never fails.
pub(crate) async fn prune_shots(dir: &Path, now_ms: i64) {
    let Ok(mut rd) = tokio::fs::read_dir(dir).await else {
        return;
    };
    let mut kept: Vec<(String, i64)> = Vec::new();
    while let Ok(Some(entry)) = rd.next_entry().await {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !is_shot_png_name(name_str) {
            continue;
        }
        let Ok(meta) = tokio::fs::metadata(entry.path()).await else {
            continue;
        };
        let at = crate::storage::platform_win::mtime_ms_i64(&meta);
        kept.push((name_str[..32].to_owned(), at));
    }
    kept.sort_by(|a, b| b.1.cmp(&a.1));
    for (i, (id, at)) in kept.into_iter().enumerate() {
        if i < MAX_KEPT_SHOTS && now_ms.saturating_sub(at) <= SHOT_TTL_MS {
            continue;
        }
        let _ = tokio::fs::remove_file(dir.join(format!("{id}.png"))).await;
        let _ = tokio::fs::remove_file(dir.join(format!("{id}.json"))).await;
    }
}

pub(crate) async fn wait_load_event(
    cdp: &Arc<CdpConnection>,
    load_rx: &mut tokio::sync::broadcast::Receiver<crate::web_browser::cdp::CdpEvent>,
    session_id: &str,
    timeout: Duration,
) -> Result<(), String> {
    let closed_notify = cdp.closed_notify();
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if cdp.is_closed() {
            return Err("The browser closed the DevTools connection".to_owned());
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err("Page.loadEventFired did not arrive".to_owned());
        }
        tokio::select! {
            biased;
            _ = closed_notify.notified() => {
                if cdp.is_closed() {
                    return Err("The browser closed the DevTools connection".to_owned());
                }
            }
            ev = tokio::time::timeout(remaining, load_rx.recv()) => {
                match ev {
                    Ok(Ok(ev)) => {
                        if ev.method == "Page.loadEventFired"
                            && ev.session_id.as_deref() == Some(session_id)
                        {
                            return Ok(());
                        }
                    }
                    Ok(Err(RecvError::Lagged(_))) => continue,
                    Ok(Err(RecvError::Closed)) => {
                        return Err("The browser closed the DevTools connection".to_owned());
                    }
                    Err(_) => return Err("Page.loadEventFired did not arrive".to_owned()),
                }
            }
        }
    }
}

/// Fails every request the page makes that `shot_request_allowed` refuses, for as long as the
/// returned guard lives. Must be installed before the page navigates; covers frames of the page.
pub(crate) async fn install_request_guard(
    cdp: &Arc<CdpConnection>,
    session_id: &str,
    own_prefix: &str,
) -> Result<AbortOnDrop, String> {
    let mut guard_rx = cdp.subscribe();
    let cdp_guard = cdp.clone();
    let sid_guard = session_id.to_owned();
    let prefix_guard = own_prefix.to_owned();
    let guard_task = AbortOnDrop(tokio::spawn(async move {
        loop {
            match guard_rx.recv().await {
                Ok(ev) => {
                    if ev.method != "Fetch.requestPaused"
                        || ev.session_id.as_deref() != Some(sid_guard.as_str())
                    {
                        continue;
                    }
                    let req_id = ev.params["requestId"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                    let target = ev.params["request"]["url"].as_str().unwrap_or_default();
                    let allowed = shot_request_allowed(target, &prefix_guard);
                    let cdp_req = cdp_guard.clone();
                    let sid_req = sid_guard.clone();
                    tokio::spawn(async move {
                        let _ = if allowed {
                            cdp_req
                                .send_timeout(
                                    "Fetch.continueRequest",
                                    json!({ "requestId": req_id }),
                                    Some(&sid_req),
                                    Duration::from_secs(20),
                                )
                                .await
                        } else {
                            cdp_req
                                .send_timeout(
                                    "Fetch.failRequest",
                                    json!({ "requestId": req_id, "errorReason": "BlockedByClient" }),
                                    Some(&sid_req),
                                    Duration::from_secs(20),
                                )
                                .await
                        };
                    });
                }
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            }
        }
    }));

    cdp.send_timeout(
        "Fetch.enable",
        json!({ "patterns": [{ "urlPattern": "*" }] }),
        Some(session_id),
        Duration::from_secs(20),
    )
    .await?;
    Ok(guard_task)
}

async fn render_png(
    cdp: &Arc<CdpConnection>,
    session_id: &str,
    url: &str,
    own_prefix: &str,
    settle: Duration,
) -> Result<(Vec<u8>, u32), String> {
    let _guard = install_request_guard(cdp, session_id, own_prefix).await?;
    render_guarded(cdp, session_id, url, own_prefix, settle).await
}

async fn render_guarded(
    cdp: &Arc<CdpConnection>,
    session_id: &str,
    url: &str,
    own_prefix: &str,
    settle: Duration,
) -> Result<(Vec<u8>, u32), String> {
    cdp.send_timeout(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": SHOT_WIDTH, "height": 900, "deviceScaleFactor": 1, "mobile": false }),
        Some(session_id),
        Duration::from_secs(20),
    )
    .await?;

    let mut load_rx = cdp.subscribe();
    let nav = cdp
        .send_timeout(
            "Page.navigate",
            json!({ "url": url }),
            Some(session_id),
            Duration::from_secs(20),
        )
        .await?;
    if let Some(err_text) = nav["errorText"].as_str().filter(|s| !s.is_empty()) {
        return Err(format!("The page did not load: {err_text}"));
    }

    wait_load_event(cdp, &mut load_rx, session_id, Duration::from_millis(LOAD_TIMEOUT_MS)).await?;

    // Web fonts, then a moment for scripts that lay the page out after load.
    let _ = cdp
        .send_timeout(
            "Runtime.evaluate",
            json!({ "expression": "document.fonts ? document.fonts.ready.then(() => 1) : 1", "awaitPromise": true }),
            Some(session_id),
            Duration::from_secs(8),
        )
        .await;
    if !settle.is_zero() {
        tokio::time::sleep(settle).await;
    }

    let measured = cdp
        .send_timeout(
            "Runtime.evaluate",
            json!({
                "expression": "Math.max(document.documentElement.scrollHeight, document.body ? document.body.scrollHeight : 0)",
                "returnByValue": true
            }),
            Some(session_id),
            Duration::from_secs(20),
        )
        .await?;
    let height: u32 = match measured["result"]["value"].as_f64() {
        Some(raw) if raw.is_finite() => (raw.ceil() as i64).clamp(200, SHOT_MAX_HEIGHT as i64) as u32,
        _ => 900,
    };

    cdp.send_timeout(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": SHOT_WIDTH, "height": height, "deviceScaleFactor": 1, "mobile": false }),
        Some(session_id),
        Duration::from_secs(20),
    )
    .await?;

    // Two frames after the resize, so the picture is the page as painted at its full height.
    let _ = cdp
        .send_timeout(
            "Runtime.evaluate",
            json!({
                "expression": "new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(1))))",
                "awaitPromise": true
            }),
            Some(session_id),
            Duration::from_secs(5),
        )
        .await;

    let shot = cdp
        .send_timeout(
            "Page.captureScreenshot",
            json!({
                "format": "png",
                "captureBeyondViewport": false,
                "clip": { "x": 0, "y": 0, "width": SHOT_WIDTH, "height": height, "scale": 1 }
            }),
            Some(session_id),
            Duration::from_secs(30),
        )
        .await?;
    let Some(data_b64) = shot["data"].as_str() else {
        return Err("The browser returned no picture".to_owned());
    };
    let png = base64::engine::general_purpose::STANDARD
        .decode(data_b64)
        .map_err(|_| "The browser returned no picture".to_owned())?;

    // A page that sent itself elsewhere is not pictured: its address would be the picture's subject.
    let at = cdp
        .send_timeout(
            "Runtime.evaluate",
            json!({ "expression": "location.href", "returnByValue": true }),
            Some(session_id),
            Duration::from_secs(20),
        )
        .await?;
    let href = at["result"]["value"].as_str().unwrap_or("");
    if !href.starts_with(own_prefix) {
        return Err("The page navigated away from the design, so it was not captured.".to_owned());
    }

    Ok((png, height))
}

pub(crate) fn variants_of_summary(design: &Value) -> Vec<(String, String)> {
    if let Some(arr) = design["variants"].as_array().filter(|a| !a.is_empty()) {
        return arr
            .iter()
            .filter_map(|v| {
                let file = v["file"].as_str()?.to_owned();
                let label = v["label"].as_str().unwrap_or("").to_owned();
                Some((file, label))
            })
            .collect();
    }
    let entry = design["entry"].as_str().unwrap_or("index.html").to_owned();
    vec![(entry, String::new())]
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn capture_design_shots_with(
    s: &Server,
    project_path: &str,
    slug: &str,
    wanted: Option<&[String]>,
    base_url: Option<String>,
    browser_override: Option<PathBuf>,
    capture_deadline: Duration,
    settle: Duration,
) -> Result<Vec<CapturedShot>, String> {
    let srv = s.clone();
    let proj_path = project_path.to_owned();
    let slug_owned = slug.to_owned();
    let (design_dir, design, hidden) = tokio::task::spawn_blocking(move || {
        let dir = crate::design_comments::resolve_design_dir(&srv, &proj_path, &slug_owned)?;
        let summary = crate::design_crud::store::get(&dir, &slug_owned)?;
        let hidden = crate::design_crud::store::hidden_variants(&dir, &slug_owned)?;
        Ok::<_, crate::design_comments::model::Refusal>((dir, summary, hidden))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|r| r.message)?;

    // The canvas shows at most five variants, but design.json may list more: a page the canvas
    // hides can still be named here, while "every variant" means the ones the canvas shows.
    let shown = variants_of_summary(&design);
    let all: Vec<(String, String)> = shown.iter().cloned().chain(hidden).collect();
    let wanted_non_empty = wanted.filter(|w| !w.is_empty());
    if let Some(w) = wanted_non_empty {
        let missing: Vec<&str> = w
            .iter()
            .filter(|name| !all.iter().any(|(f, _)| f == *name))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            let quoted = missing
                .iter()
                .map(|m| format!("\"{m}\""))
                .collect::<Vec<_>>()
                .join(", ");
            let avail = all
                .iter()
                .map(|(f, _)| f.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let warnings = design["variantWarnings"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
                .filter(|w| !w.is_empty())
                .map_or_else(String::new, |w| format!(" design.json warnings: {w}"));
            return Err(format!(
                "Design \"{slug}\" has no variant {quoted}; its variants are {avail}.{warnings}"
            ));
        }
    }
    let variants: Vec<(String, String)> = match wanted_non_empty {
        Some(w) => all
            .into_iter()
            .filter(|(f, _)| w.iter().any(|name| name == f))
            .collect(),
        None => shown,
    };
    if variants.len() > MAX_SHOTS_PER_CALL {
        return Err(format!(
            "Design \"{slug}\" has {} variants; name at most {MAX_SHOTS_PER_CALL} in `variants`.",
            variants.len()
        ));
    }

    let base = base_url
        .filter(|b| !b.is_empty())
        .ok_or_else(|| "PPM's server is not listening, so the design cannot be rendered.".to_owned())?;
    let binary = browser_override
        .or_else(find_headless_browser)
        .ok_or_else(|| NO_BROWSER_MESSAGE.to_owned())?;

    let shots_dir = s.home.join("design-shots");
    tokio::fs::create_dir_all(&shots_dir)
        .await
        .map_err(|e| format!("Could not prepare screenshot folder: {e}"))?;
    prune_shots(&shots_dir, jiff::Timestamp::now().as_millisecond()).await;

    let mut browser = launch_headless_browser(&binary).await?;
    let design_title = design["title"].as_str().unwrap_or(slug).to_owned();
    let cdp = browser.cdp.clone();

    let timed = tokio::time::timeout(capture_deadline, async {
        let _ = cdp
            .send_timeout(
                "Browser.setDownloadBehavior",
                json!({ "behavior": "deny" }),
                None,
                Duration::from_secs(20),
            )
            .await;

        let mut out = Vec::with_capacity(variants.len());
        for (file, label) in variants {
            // A fresh tab per page: a tab reused for the next page can keep tiles of the one before.
            let target = cdp
                .send_timeout(
                    "Target.createTarget",
                    json!({ "url": "about:blank" }),
                    None,
                    Duration::from_secs(20),
                )
                .await?;
            let target_id = target["targetId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "The browser returned no target id".to_owned())?
                .to_owned();
            let attached = cdp
                .send_timeout(
                    "Target.attachToTarget",
                    json!({ "targetId": target_id, "flatten": true }),
                    None,
                    Duration::from_secs(20),
                )
                .await?;
            let session_id = attached["sessionId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "The browser returned no target session id".to_owned())?
                .to_owned();
            cdp.send_timeout("Page.enable", json!({}), Some(&session_id), Duration::from_secs(20))
                .await?;

            // One token per page: short-lived and scoped to this design only.
            let token = s
                .design_previews
                .mint_standalone(design_dir.clone(), slug)
                .map_err(|e| e.1)?;
            let own_prefix = format!("{base}/api/design-preview/content/{token}/");
            let url = content_url(&base, &token, slug, &file);
            let (png, height) = render_png(&cdp, &session_id, &url, &own_prefix, settle).await?;
            let _ = cdp
                .send_timeout(
                    "Target.closeTarget",
                    json!({ "targetId": target_id }),
                    None,
                    Duration::from_secs(5),
                )
                .await;

            let id = random_shot_id()?;
            let record = json!({
                "id": id,
                "projectPath": project_path,
                "slug": slug,
                "designTitle": design_title,
                "file": file,
                "label": label,
                "width": SHOT_WIDTH,
                "height": height,
                "createdAt": iso_now_ms(),
            });
            let png_path = shots_dir.join(format!("{id}.png"));
            tokio::fs::write(&png_path, &png)
                .await
                .map_err(|e| format!("Could not save screenshot: {e}"))?;
            if let Err(e) =
                tokio::fs::write(shots_dir.join(format!("{id}.json")), record.to_string()).await
            {
                let _ = tokio::fs::remove_file(&png_path).await;
                return Err(format!("Could not save screenshot metadata: {e}"));
            }

            out.push(CapturedShot {
                id,
                slug: slug.to_owned(),
                file,
                label,
                width: SHOT_WIDTH,
                height,
                png,
            });
        }
        Ok::<Vec<CapturedShot>, String>(out)
    })
    .await;

    browser.close().await;

    match timed {
        Ok(res) => res,
        Err(_) => Err(format!(
            "The design took longer than {} s to render.",
            capture_deadline.as_secs()
        )),
    }
}

/// The variant files design.json lists that the canvas does not show; empty when none or unreadable.
async fn hidden_variant_files(s: &Server, project_path: &str, slug: &str) -> Vec<String> {
    let (srv, proj, slug) = (s.clone(), project_path.to_owned(), slug.to_owned());
    tokio::task::spawn_blocking(move || {
        let dir = crate::design_comments::resolve_design_dir(&srv, &proj, &slug).ok()?;
        crate::design_crud::store::hidden_variants(&dir, &slug).ok()
    })
    .await
    .ok()
    .flatten()
    .map(|v| v.into_iter().map(|(f, _)| f).collect())
    .unwrap_or_default()
}

pub(crate) fn format_mcp_result(project_name: &str, shots: &[CapturedShot]) -> Value {
    let listed: Vec<Value> = shots
        .iter()
        .map(|s| {
            json!({
                "id": s.id,
                "design": s.slug,
                "file": s.file,
                "label": s.label,
                "width": s.width,
                "height": s.height,
            })
        })
        .collect();
    let summary = serde_json::to_string_pretty(&json!({
        "project": project_name,
        "shots": listed,
    }))
    .unwrap_or_else(|_| "{}".to_owned());
    let mut content = vec![json!({ "type": "text", "text": summary })];
    let mut total = 0usize;
    for s in shots {
        if s.png.len() > MAX_INLINE_BYTES || total.saturating_add(s.png.len()) > MAX_INLINE_TOTAL {
            continue;
        }
        total += s.png.len();
        let heading = if s.label.is_empty() {
            format!("{}:", s.file)
        } else {
            format!("{} ({}):", s.file, s.label)
        };
        content.push(json!({ "type": "text", "text": heading }));
        content.push(json!({
            "type": "image",
            "data": base64::engine::general_purpose::STANDARD.encode(&s.png),
            "mimeType": "image/png",
        }));
    }
    json!({ "content": content })
}

/// MCP handler for `design_screenshot` on `/api/sessions-mcp` (`collab-design-shot.ts`).
pub(crate) async fn mcp_call(
    s: Server,
    caller_project: String,
    caller: String,
    args: Value,
) -> Result<Value, Failure> {
    let caller_check = caller.clone();
    let is_design = api::db(s.clone(), move |db| {
        Ok(db.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM session_designs
                WHERE session_id IN (
                    ?1,
                    (SELECT id FROM codex_sessions WHERE thread_id=?1),
                    (SELECT thread_id FROM codex_sessions WHERE id=?1)
                )
            )",
            [&caller_check],
            |r| r.get::<_, bool>(0),
        )?)
    })
    .await?;
    if is_design {
        return Ok(text_result(
            "A design session cannot use the session tools.",
            true,
        ));
    }

    let Some(slug) = args
        .get("design")
        .and_then(Value::as_str)
        .filter(|v| crate::design_preview::slug_ok(v))
    else {
        return Ok(text_result(
            "`design` must be a design's slug: the name of its folder under designs/.",
            true,
        ));
    };

    let wanted: Option<Vec<String>> = match args.get("variants") {
        None => None,
        Some(Value::Array(items))
            if items.len() <= MAX_SHOTS_PER_CALL
                && items.iter().all(|v| {
                    v.as_str()
                        .is_some_and(|s| !s.is_empty() && s.encode_utf16().count() <= 200)
                }) =>
        {
            Some(
                items
                    .iter()
                    .map(|v| v.as_str().unwrap().to_owned())
                    .collect(),
            )
        }
        Some(_) => {
            return Ok(text_result(
                &format!("`variants` is a list of at most {MAX_SHOTS_PER_CALL} variant file names."),
                true,
            ));
        }
    };

    let proj_arg = args.get("project").cloned();
    let caller_proj_copy = caller_project.clone();
    let resolved = api::db(s.clone(), move |db| {
        crate::collab::create::resolve_target_project(db, &caller_proj_copy, proj_arg.as_ref())
    })
    .await;
    let (project_name, project_path) = match resolved {
        Ok(pair) => pair,
        Err(Failure(status, msg)) if status.is_client_error() => {
            return Ok(text_result(&msg, true));
        }
        Err(e) => return Err(e),
    };

    let base_url = (s.port != 0).then(|| format!("http://127.0.0.1:{}", s.port));
    // One capture runs at a time in the whole server, since each starts a browser.
    let _gate = s.design_shot_gate.0.lock().await;
    match capture_design_shots_with(
        &s,
        &project_path,
        slug,
        wanted.as_deref(),
        base_url,
        None,
        Duration::from_millis(CAPTURE_DEADLINE_MS),
        Duration::from_millis(SETTLE_MS),
    )
    .await
    {
        Ok(shots) => {
            let mut result = format_mcp_result(&project_name, &shots);
            if wanted.is_none() {
                let hidden = hidden_variant_files(&s, &project_path, slug).await;
                if !hidden.is_empty() {
                    result["content"].as_array_mut().unwrap().push(json!({
                        "type": "text",
                        "text": format!(
                            "design.json also lists {}, which the canvas does not show (it shows five variants), so they were not rendered. Name them in `variants` to render them.",
                            hidden.join(", ")
                        ),
                    }));
                }
            }
            Ok(result)
        }
        Err(msg) => Ok(text_result(&format!("No screenshot was taken: {msg}"), true)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::design_shots::browser::find_headless_browser_with_override;

    #[test]
    fn shot_request_allowed_enforces_own_prefix_cdns_and_blocks_ssrf() {
        let prefix = "http://127.0.0.1:8303/api/design-preview/content/tok-1/";
        assert!(shot_request_allowed(
            "http://127.0.0.1:8303/api/design-preview/content/tok-1/landing/index.html",
            prefix
        ));
        assert!(shot_request_allowed(
            "http://127.0.0.1:8303/api/design-preview/content/tok-1/tokens.css",
            prefix
        ));
        assert!(shot_request_allowed("about:blank", prefix));
        assert!(shot_request_allowed("data:image/png;base64,AAAA", prefix));
        assert!(shot_request_allowed("DATA:text/css,body{}", prefix));
        assert!(shot_request_allowed("blob:null/1234", prefix));
        assert!(shot_request_allowed("https://cdn.tailwindcss.com", prefix));
        assert!(shot_request_allowed(
            "https://fonts.googleapis.com/css2?family=Inter",
            prefix
        ));
        assert!(shot_request_allowed("https://fonts.gstatic.com/s/inter.woff2", prefix));
        assert!(shot_request_allowed("https://cdn.jsdelivr.net/npm/chart.js", prefix));
        assert!(shot_request_allowed("https://unpkg.com/lucide", prefix));

        // Blocked: HTTP CDN, other tokens, loopback API, cloud metadata, file://, arbitrary hosts
        assert!(!shot_request_allowed("http://cdn.tailwindcss.com/", prefix));
        assert!(!shot_request_allowed(
            "http://127.0.0.1:8303/api/design-preview/content/tok-2/landing/index.html",
            prefix
        ));
        assert!(!shot_request_allowed(
            "http://127.0.0.1:8303/api/design-preview/content/tok-1/../../../api/projects",
            prefix
        ));
        assert!(!shot_request_allowed(
            "http://127.0.0.1:8303/api/projects",
            prefix
        ));
        assert!(!shot_request_allowed(
            "http://169.254.169.254/latest/meta-data/",
            prefix
        ));
        assert!(!shot_request_allowed("https://evil.example.com/x.js", prefix));
        assert!(!shot_request_allowed("file:///etc/passwd", prefix));
        assert!(!shot_request_allowed("not a url", prefix));
    }

    #[test]
    fn find_headless_browser_honors_override_without_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("my-browser");
        std::fs::write(&fake, "x").unwrap();
        assert_eq!(
            find_headless_browser_with_override(Some(fake.to_str().unwrap())),
            Some(fake)
        );
        let missing = dir.path().join("does-not-exist");
        assert_eq!(
            find_headless_browser_with_override(Some(missing.to_str().unwrap())),
            None
        );
    }

    #[test]
    fn format_mcp_result_respects_inline_byte_and_total_caps() {
        let small = vec![1u8; 100];
        let oversized = vec![2u8; MAX_INLINE_BYTES + 1];
        let medium = vec![3u8; 1_400_000];
        let shots = vec![
            CapturedShot {
                id: "0".repeat(32),
                slug: "demo".into(),
                file: "index.html".into(),
                label: "Minimal".into(),
                width: 1280,
                height: 900,
                png: small,
            },
            CapturedShot {
                id: "1".repeat(32),
                slug: "demo".into(),
                file: "huge.html".into(),
                label: "".into(),
                width: 1280,
                height: 4000,
                png: oversized,
            },
            CapturedShot {
                id: "2".repeat(32),
                slug: "demo".into(),
                file: "v2.html".into(),
                label: "Bold".into(),
                width: 1280,
                height: 1200,
                png: medium.clone(),
            },
            CapturedShot {
                id: "3".repeat(32),
                slug: "demo".into(),
                file: "v3.html".into(),
                label: "".into(),
                width: 1280,
                height: 1200,
                png: medium.clone(),
            },
            CapturedShot {
                id: "4".repeat(32),
                slug: "demo".into(),
                file: "v4.html".into(),
                label: "OverTotal".into(),
                width: 1280,
                height: 1200,
                png: medium,
            },
        ];
        let res = format_mcp_result("alpha", &shots);
        let blocks = res["content"].as_array().unwrap();
        // Summary JSON lists all 5 shots; inline images include index.html (100B), v2 (1.4M), v3 (1.4M),
        // skip huge.html (>1.5M), and skip v4 (2.8M + 1.4M > 4.0M).
        let summary: Value = serde_json::from_str(blocks[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(summary["project"], "alpha");
        assert_eq!(summary["shots"].as_array().unwrap().len(), 5);
        assert_eq!(blocks.len(), 1 + 3 * 2);
        assert_eq!(blocks[1]["text"], "index.html (Minimal):");
        assert_eq!(blocks[2]["type"], "image");
        assert_eq!(blocks[2]["mimeType"], "image/png");
        assert_eq!(blocks[3]["text"], "v2.html (Bold):");
        assert_eq!(blocks[5]["text"], "v3.html:");
    }

    #[tokio::test]
    async fn prune_shots_removes_expired_and_excess_oldest_shots() {
        let dir = tempfile::tempdir().unwrap();
        let now_ms = jiff::Timestamp::now().as_millisecond();
        let id_old = format!("{:032x}", 1);
        let id_fresh = format!("{:032x}", 2);
        let id_noise = "not-a-shot.png";

        std::fs::write(dir.path().join(format!("{id_old}.png")), b"old").unwrap();
        std::fs::write(dir.path().join(format!("{id_old}.json")), b"{}").unwrap();
        std::fs::write(dir.path().join(format!("{id_fresh}.png")), b"fresh").unwrap();
        std::fs::write(dir.path().join(format!("{id_fresh}.json")), b"{}").unwrap();
        std::fs::write(dir.path().join(id_noise), b"keep").unwrap();

        // Advance `now_ms` past TTL -> both old and fresh expire, non-shot file untouched.
        prune_shots(dir.path(), now_ms + SHOT_TTL_MS + 10_000).await;
        assert!(!dir.path().join(format!("{id_old}.png")).exists());
        assert!(!dir.path().join(format!("{id_old}.json")).exists());
        assert!(!dir.path().join(format!("{id_fresh}.png")).exists());
        assert!(!dir.path().join(format!("{id_fresh}.json")).exists());
        assert!(dir.path().join(id_noise).exists());

        // Create MAX_KEPT_SHOTS + 3 fresh shots -> prune keeps at most MAX_KEPT_SHOTS.
        for i in 0..(MAX_KEPT_SHOTS + 3) {
            let id = format!("{i:032x}");
            std::fs::write(dir.path().join(format!("{id}.png")), b"x").unwrap();
            std::fs::write(dir.path().join(format!("{id}.json")), b"{}").unwrap();
        }
        prune_shots(dir.path(), jiff::Timestamp::now().as_millisecond()).await;
        let remaining_pngs = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_str().is_some_and(is_shot_png_name))
            .count();
        assert_eq!(remaining_pngs, MAX_KEPT_SHOTS);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn capture_with_fake_cdp_browser_verifies_pipe_port_fallback_fetch_guard_redirect_and_deadline() {

        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path().join("proj");
        let design_dir = proj.join("designs").join("landing");
        std::fs::create_dir_all(&design_dir).unwrap();
        std::fs::write(
            design_dir.join("design.json"),
            r#"{"title":"Landing","entry":"index.html","variants":[{"file":"index.html","label":"Minimal"},{"file":"v2.html","label":"Bold"},{"file":"redir.html","label":"Redir"},{"file":"hang.html","label":"Hang"}]}"#,
        )
        .unwrap();
        std::fs::write(design_dir.join("index.html"), "<html><!--H:1450--><h1>One</h1></html>").unwrap();
        std::fs::write(design_dir.join("v2.html"), "<html><!--H:5200--><h1>Two</h1></html>").unwrap();
        std::fs::write(design_dir.join("redir.html"), "<html><!--REDIR--><h1>Bye</h1></html>").unwrap();
        std::fs::write(design_dir.join("hang.html"), "<html><!--HANG--><h1>Wait</h1></html>").unwrap();

        let home_dir = dir.path().join("home");
        std::fs::create_dir_all(&home_dir).unwrap();
        let mut server = crate::test_server(&home_dir);
        let app = crate::build_app(server.clone(), "test-shot".into(), false);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        server.port = addr.port();
        let srv_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let fetch_log = dir.path().join("fetch.log");
        let fake_browser = dir.path().join("fake-browser.py");
        crate::test_fakes::write_fake(&fake_browser, &r#"#!/usr/bin/python3
import base64, hashlib, json, os, re, socket, struct, sys, threading, time, urllib.request
from pathlib import Path

PNG_B64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/bCkAAAAASUVORK5CYII="
FETCH_LOG = Path(__FETCH_LOG__)
REJECT_PIPE = os.environ.get("FAKE_REJECT_PIPE") == "1"

profile = None
mode = None
for a in sys.argv[1:]:
    if a.startswith("--user-data-dir="):
        profile = Path(a.split("=", 1)[1])
    elif a == "--remote-debugging-pipe":
        mode = "pipe"
    elif a.startswith("--remote-debugging-port="):
        mode = "port"

if mode == "pipe" and REJECT_PIPE:
    sys.exit(0)

class Session:
    def __init__(self, send_fn):
        self.send = send_fn
        self.cur_url = "about:blank"
        self.cur_html = ""
        self.resized = None
        self.pending_fetch = {}

    def handle(self, msg):
        mid = msg.get("id")
        meth = msg.get("method")
        params = msg.get("params") or {}
        sid = msg.get("sessionId")
        if meth == "Browser.getVersion":
            self.send({"id": mid, "result": {"product": "FakeChrome/1.0"}})
        elif meth == "Browser.setDownloadBehavior":
            self.send({"id": mid, "result": {}})
        elif meth == "Browser.close":
            self.send({"id": mid, "result": {}})
            return False
        elif meth == "Target.createTarget":
            self.send({"id": mid, "result": {"targetId": "t-1"}})
        elif meth == "Target.attachToTarget":
            self.send({"id": mid, "result": {"sessionId": "s-1"}})
        elif meth in ("Page.enable", "Fetch.enable", "Target.closeTarget"):
            self.send({"id": mid, "result": {}})
        elif meth == "Emulation.setDeviceMetricsOverride":
            self.resized = (params.get("width"), params.get("height"))
            self.send({"id": mid, "result": {}})
        elif meth == "Fetch.continueRequest":
            rid = params.get("requestId")
            ev = self.pending_fetch.get(rid)
            if ev:
                ev["action"] = "continue"
                ev["ev"].set()
            self.send({"id": mid, "result": {}})
        elif meth == "Fetch.failRequest":
            rid = params.get("requestId")
            ev = self.pending_fetch.get(rid)
            if ev:
                ev["action"] = f"fail:{params.get('errorReason')}"
                ev["ev"].set()
            self.send({"id": mid, "result": {}})
        elif meth == "Page.navigate":
            url = params.get("url", "")
            self.cur_url = url
            # Exercise Fetch.requestPaused for own URL, allowed CDN, and blocked SSRF.
            checks = [
                ("req-own", url),
                ("req-cdn", "https://fonts.googleapis.com/css2?family=Inter"),
                ("req-ssrf", "http://169.254.169.254/latest/meta-data/"),
            ]
            for rid, target in checks:
                self.pending_fetch[rid] = {"ev": threading.Event(), "action": None, "url": target}
                self.send({
                    "method": "Fetch.requestPaused",
                    "sessionId": sid,
                    "params": {"requestId": rid, "request": {"url": target}},
                })
            # Fetch real HTML from the standalone preview endpoint in background thread.
            def finish():
                out_lines = []
                for rid, target in checks:
                    self.pending_fetch[rid]["ev"].wait(timeout=5)
                    out_lines.append(f"{rid}:{self.pending_fetch[rid]['action']}")
                with FETCH_LOG.open("a") as f:
                    f.write(";".join(out_lines) + "\n")
                with urllib.request.urlopen(url, timeout=5) as resp:
                    self.cur_html = resp.read().decode("utf-8", "replace")
                if "<!--HANG-->" in self.cur_html:
                    time.sleep(30)
                    return
                self.send({"method": "Page.loadEventFired", "sessionId": sid, "params": {}})
            threading.Thread(target=finish, daemon=True).start()
            self.send({"id": mid, "result": {"frameId": "f-1"}})
        elif meth == "Runtime.evaluate":
            expr = params.get("expression", "")
            if "scrollHeight" in expr:
                m = re.search(r"<!--H:(\d+)-->", self.cur_html)
                val = int(m.group(1)) if m else 900
                self.send({"id": mid, "result": {"result": {"value": val}}})
            elif expr == "location.href":
                href = "http://evil.example/escaped" if "<!--REDIR-->" in self.cur_html else self.cur_url
                self.send({"id": mid, "result": {"result": {"value": href}}})
            else:
                self.send({"id": mid, "result": {"result": {"value": 1}}})
        elif meth == "Page.captureScreenshot":
            self.send({"id": mid, "result": {"data": PNG_B64}})
        else:
            self.send({"id": mid, "result": {}})
        return True

if mode == "pipe":
    lock = threading.Lock()
    def send_pipe(obj):
        data = (json.dumps(obj) + "\0").encode("utf-8")
        with lock:
            os.write(4, data)
    sess = Session(send_pipe)
    buf = b""
    while True:
        chunk = os.read(3, 65536)
        if not chunk:
            break
        buf += chunk
        while b"\0" in buf:
            raw, buf = buf.split(b"\0", 1)
            if not raw:
                continue
            if not sess.handle(json.loads(raw.decode("utf-8"))):
                sys.exit(0)
elif mode == "port":
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", 0))
    srv.listen(4)
    port = srv.getsockname()[1]
    ws_path = "/devtools/browser/fake-1"
    (profile / "DevToolsActivePort").write_text(f"{port}\n{ws_path}\n")
    conn, _ = srv.accept()
    hdr = b""
    while b"\r\n\r\n" not in hdr:
        c = conn.recv(4096)
        if not c:
            sys.exit(1)
        hdr += c
    m = re.search(rb"Sec-WebSocket-Key:\s*(\S+)", hdr, re.I)
    acc = base64.b64encode(hashlib.sha1(m.group(1) + b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest()).decode()
    conn.sendall(f"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {acc}\r\n\r\n".encode())
    lock = threading.Lock()
    def send_ws(obj):
        payload = json.dumps(obj).encode("utf-8")
        n = len(payload)
        if n < 126:
            frame = bytes([0x81, n]) + payload
        elif n <= 0xFFFF:
            frame = bytes([0x81, 126]) + struct.pack("!H", n) + payload
        else:
            frame = bytes([0x81, 127]) + struct.pack("!Q", n) + payload
        with lock:
            conn.sendall(frame)
    def recv_exact(k):
        out = b""
        while len(out) < k:
            d = conn.recv(k - len(out))
            if not d:
                return None
            out += d
        return out
    sess = Session(send_ws)
    while True:
        h = recv_exact(2)
        if not h:
            break
        op = h[0] & 0x0F
        masked = (h[1] & 0x80) != 0
        ln = h[1] & 0x7F
        if ln == 126:
            ln = struct.unpack("!H", recv_exact(2))[0]
        elif ln == 127:
            ln = struct.unpack("!Q", recv_exact(8))[0]
        mask = recv_exact(4) if masked else None
        payload = recv_exact(ln)
        if payload is None:
            break
        if mask:
            payload = bytes(b ^ mask[i & 3] for i, b in enumerate(payload))
        if op == 8:
            break
        if op == 1:
            if not sess.handle(json.loads(payload.decode("utf-8"))):
                break
    conn.close()
    srv.close()
"#
            .replace("__FETCH_LOG__", &format!("{:?}", fetch_log.to_str().unwrap())));

        let base = format!("http://127.0.0.1:{}", addr.port());
        // 1. Capture 2 variants over pipe transport; verify scrollHeight clamp (5200 -> 4000) & files on disk.
        let shots = capture_design_shots_with(
            &server,
            proj.to_str().unwrap(),
            "landing",
            Some(&["index.html".into(), "v2.html".into()]),
            Some(base.clone()),
            Some(fake_browser.clone()),
            Duration::from_secs(20),
            Duration::from_millis(0),
        )
        .await
        .unwrap();
        assert_eq!(shots.len(), 2);
        assert_eq!(shots[0].file, "index.html");
        assert_eq!(shots[0].label, "Minimal");
        assert_eq!(shots[0].width, 1280);
        assert_eq!(shots[0].height, 1450);
        assert_eq!(shots[1].file, "v2.html");
        assert_eq!(shots[1].height, 4000);
        for sh in &shots {
            assert!(server.home.join("design-shots").join(format!("{}.png", sh.id)).is_file());
            assert!(server.home.join("design-shots").join(format!("{}.json", sh.id)).is_file());
        }
        let log_text = std::fs::read_to_string(&fetch_log).unwrap();
        assert!(
            log_text.contains("req-own:continue;req-cdn:continue;req-ssrf:fail:BlockedByClient"),
            "unexpected fetch log: {log_text}"
        );

        // 2. Redirect away must refuse and write no new shot.
        let count_before = std::fs::read_dir(server.home.join("design-shots")).unwrap().count();
        let redir_err = capture_design_shots_with(
            &server,
            proj.to_str().unwrap(),
            "landing",
            Some(&["redir.html".into()]),
            Some(base.clone()),
            Some(fake_browser.clone()),
            Duration::from_secs(20),
            Duration::from_millis(0),
        )
        .await
        .unwrap_err();
        assert_eq!(
            redir_err,
            "The page navigated away from the design, so it was not captured."
        );
        assert_eq!(
            std::fs::read_dir(server.home.join("design-shots")).unwrap().count(),
            count_before
        );

        // 3. Hung page hits capture deadline cleanly and stops browser.
        let t0 = std::time::Instant::now();
        let hang_err = capture_design_shots_with(
            &server,
            proj.to_str().unwrap(),
            "landing",
            Some(&["hang.html".into()]),
            Some(base.clone()),
            Some(fake_browser.clone()),
            Duration::from_secs(1),
            Duration::from_millis(0),
        )
        .await
        .unwrap_err();
        assert_eq!(hang_err, "The design took longer than 1 s to render.");
        assert!(t0.elapsed() < Duration::from_secs(8));

        // 4. Pipe rejection falls back cleanly to --remote-debugging-port=0 WebSocket transport!
        let fake_port_only = dir.path().join("fake-port-only.sh");
        crate::test_fakes::write_fake(&fake_port_only, &format!(
                "#!/bin/sh\nFAKE_REJECT_PIPE=1 exec {:?} \"$@\"\n",
                fake_browser.to_str().unwrap()
            ));
        let port_shots = capture_design_shots_with(
            &server,
            proj.to_str().unwrap(),
            "landing",
            Some(&["index.html".into()]),
            Some(base),
            Some(fake_port_only),
            Duration::from_secs(20),
            Duration::from_millis(0),
        )
        .await
        .unwrap();
        assert_eq!(port_shots.len(), 1);
        assert_eq!(port_shots[0].height, 1450);

        srv_handle.abort();
    }
}
