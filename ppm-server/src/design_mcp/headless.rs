//! `design_check` with no open canvas: PPM renders the page itself in a headless browser and asks
//! the page's design bridge to run the same self-check the canvas runs. A Design chat then never
//! needs a server or browser of its own (each of those was an approval card).
//!
//! The page is the browser's only page: loaded at the top level behind the screenshot request guard
//! (own token, design CDNs, nothing else). The page's CSP (`default-src 'none'`) keeps any frame it
//! or the hook creates from loading a network URL, so the guard, which watches this one session,
//! sees every request. The bridge wants a parent window; `headless-hook.js` gives it a hidden
//! about:blank frame. After the check the page must still be at its own address.
use super::{report::KINDS, Binding};
use crate::{
    api,
    design_shots::{
        browser::{find_headless_browser, launch_headless_browser, NO_BROWSER_MESSAGE},
        capture::{content_url, install_request_guard, variants_of_summary, wait_load_event},
    },
    mcp_http::text_result,
    web_browser::cdp::CdpConnection,
    Server,
};
use serde_json::{json, Value};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// Gate wait + browser start + check, inside the 45 s a chat gives a tool call (after the canvas wait).
const OVERALL: Duration = Duration::from_secs(32);
const GATE_WAIT: Duration = Duration::from_secs(8);
const VIEWPORT_WIDTH: u32 = 1280;
const VIEWPORT_HEIGHT: u32 = 800;
const MAX_SHOT_HEIGHT: u32 = 3000;
/// The report parser's cap on a screenshot's data URL.
const MAX_DATA_URL_CHARS: usize = 546_168;
const MAX_FINDINGS: usize = 30;
const MAX_FINDING_CHARS: usize = 300;
/// Waits inside the page; their sum stays well under what is left of `OVERALL` after the browser starts.
const READY_MS: u64 = 8_000;
const LOAD_MS: u64 = 5_000;
const SETTLE_MS: u64 = 600;
const CHECK_MS: u64 = 6_000;

/// Runs before the page's own scripts: gives the bridge a parent window and collects its messages.
const HOOK_JS: &str = include_str!("headless-hook.js");
/// Waits for the bridge, asks for the check and hands back the report with the issues it posted.
const RUN_JS: &str = include_str!("headless-run.js");

/// Entry point: the canvas did not answer (or a variant was named), so render the page here.
pub(super) async fn run(s: &Server, b: &Binding, shot: bool, file: Option<&str>) -> Value {
    let name = b.project.clone();
    let path = match api::db(s.clone(), move |db| api::project_path(db, &name)).await {
        Ok(p) => p,
        Err(e) => return text_result(&format!("The design's project could not be found: {}", e.1), true),
    };
    match check_page_at(s, &path, &b.slug, file, shot).await {
        Ok(v) => v,
        Err(msg) => text_result(&format!("The page could not be checked in PPM's own browser: {msg}"), true),
    }
}

pub(super) async fn check_page_at(
    s: &Server,
    project_path: &str,
    slug: &str,
    file: Option<&str>,
    shot: bool,
) -> Result<Value, String> {
    let (srv, proj, slug_owned) = (s.clone(), project_path.to_owned(), slug.to_owned());
    let (dir, summary, hidden) = tokio::task::spawn_blocking(move || {
        let dir = crate::design_comments::resolve_design_dir(&srv, &proj, &slug_owned)?;
        let summary = crate::design_crud::store::get(&dir, &slug_owned)?;
        let hidden = crate::design_crud::store::hidden_variants(&dir, &slug_owned)?;
        Ok::<_, crate::design_comments::model::Refusal>((dir, summary, hidden))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|r| r.message)?;
    let mut listed = variants_of_summary(&summary);
    listed.extend(hidden);
    let page = match file {
        Some(f) if listed.iter().any(|(l, _)| l == f) => f.to_owned(),
        Some(f) => {
            let names = listed.iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>().join(", ");
            return Err(format!("Design \"{slug}\" has no variant \"{f}\"; its variants are {names}."));
        }
        None => summary["entry"].as_str().unwrap_or("index.html").to_owned(),
    };

    let started = Instant::now();
    let binary = find_headless_browser().ok_or_else(|| NO_BROWSER_MESSAGE.to_owned())?;
    let base = format!("http://127.0.0.1:{}", s.loopback_port());
    // One headless browser at a time in the whole server, as for design_screenshot.
    let _gate = tokio::time::timeout(GATE_WAIT, s.design_shot_gate.0.lock())
        .await
        .map_err(|_| "PPM's browser is busy with another design capture; call design_check again in a moment.".to_owned())?;
    let token = TokenGuard(s.design_previews.clone(), s.design_previews.mint_canvas(dir.clone(), slug).map_err(|e| e.1)?);
    let too_slow = || format!("The page took longer than {} s to check.", OVERALL.as_secs());
    let mut browser = tokio::time::timeout(OVERALL.saturating_sub(started.elapsed()), launch_headless_browser(&binary))
        .await
        .map_err(|_| too_slow())??;
    let cdp = browser.cdp.clone();
    let timed = tokio::time::timeout(OVERALL.saturating_sub(started.elapsed()), measure(&cdp, &base, &token.1, slug, &page, shot)).await;
    // Closing is outside the budget: a slow shutdown must not throw away a finished check.
    browser.close().await;
    let measured = timed.map_err(|_| too_slow())??;

    let mut out = super::report::format(&measured, slug).ok_or("The check produced a report PPM could not read.")?;
    let note = format!(
        "No design canvas answered, so PPM rendered designs/{slug}/{page} itself in a headless browser at {VIEWPORT_WIDTH}x{VIEWPORT_HEIGHT} (no device frame). You do not need a server or browser of your own."
    );
    if let Some(first) = out["content"][0]["text"].as_str().map(str::to_owned) {
        out["content"][0]["text"] = json!(format!("{note}\n{first}"));
    }
    Ok(out)
}

/// Ends the check's preview token when the check is over, however it ends (a dropped call included).
struct TokenGuard(crate::design_preview::Tokens, String);
impl Drop for TokenGuard {
    fn drop(&mut self) {
        self.0.revoke(&self.1);
    }
}

async fn send(cdp: &Arc<CdpConnection>, method: &str, params: Value, session: Option<&str>, secs: u64) -> Result<Value, String> {
    cdp.send_timeout(method, params, session, Duration::from_secs(secs)).await
}

async fn measure(
    cdp: &Arc<CdpConnection>,
    base: &str,
    token: &str,
    slug: &str,
    page: &str,
    shot: bool,
) -> Result<Value, String> {
    let _ = send(cdp, "Browser.setDownloadBehavior", json!({ "behavior": "deny" }), None, 10).await;
    let target = send(cdp, "Target.createTarget", json!({ "url": "about:blank" }), None, 10).await?;
    let attached = send(cdp, "Target.attachToTarget", json!({ "targetId": target["targetId"], "flatten": true }), None, 10).await?;
    let session = attached["sessionId"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or("The browser returned no target session id")?
        .to_owned();
    let session = session.as_str();
    send(cdp, "Page.enable", json!({}), Some(session), 10).await?;

    let own_prefix = format!("{base}/api/design-preview/content/{token}/");
    let _guard = install_request_guard(cdp, session, &own_prefix).await?;
    send(
        cdp,
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": VIEWPORT_WIDTH, "height": VIEWPORT_HEIGHT, "deviceScaleFactor": 1, "mobile": false }),
        Some(session),
        10,
    )
    .await?;

    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let key = format!("__ppm{}", uuid::Uuid::new_v4().simple());
    let id = uuid::Uuid::new_v4().simple().to_string();
    let hook = format!("({HOOK_JS})({})", json!({ "nonce": nonce, "id": id, "key": key, "frame": format!("ppmframe{nonce}") }));
    send(cdp, "Page.addScriptToEvaluateOnNewDocument", json!({ "source": hook }), Some(session), 10).await?;

    let mut load_rx = cdp.subscribe();
    let url = format!("{}?n={nonce}", content_url(base, token, slug, page));
    let nav = send(cdp, "Page.navigate", json!({ "url": url }), Some(session), 15).await?;
    if let Some(err) = nav["errorText"].as_str().filter(|e| !e.is_empty()) {
        return Err(format!("The page did not load: {err}"));
    }
    wait_load_event(cdp, &mut load_rx, session, Duration::from_millis(LOAD_MS + READY_MS)).await?;

    let cfg = json!({ "key": key, "readyMs": READY_MS, "loadMs": LOAD_MS, "settleMs": SETTLE_MS, "checkMs": CHECK_MS });
    let ran = send(
        cdp,
        "Runtime.evaluate",
        json!({ "expression": format!("({RUN_JS})({cfg})"), "awaitPromise": true, "returnByValue": true }),
        Some(session),
        (READY_MS + LOAD_MS + SETTLE_MS + CHECK_MS) / 1000 + 4,
    )
    .await
    .map_err(left_the_design)?;
    if ran["exceptionDetails"].is_object() {
        return Err("The check script failed in the browser.".to_owned());
    }
    let answer = &ran["result"]["value"];
    if let Some(err) = answer["error"].as_str() {
        // Page-controlled text: short, and no fence that could end the tool result's own code block.
        return Err(super::report::neutralize(&err.chars().take(300).collect::<String>()));
    }

    // A page that sent itself elsewhere is not reported: the guard refused the request, but the answer
    // would still describe a document that is not the design.
    ensure_still_on_design(cdp, session, &own_prefix).await?;

    let mut report = answer["report"].clone();
    if !report.is_object() {
        return Err("The page returned no report.".to_owned());
    }
    // Everything in the report came from the page: keep only what the formatter reads, in the shape it needs.
    if !report["findings"].is_array() {
        report["findings"] = json!([]);
    }
    if !report["counts"].is_object() {
        report["counts"] = json!({});
    }
    fold_runtime_issues(&mut report, answer["issues"].as_array().map_or(&[][..], Vec::as_slice));
    report["file"] = json!(answer["file"].as_str().filter(|f| !f.is_empty()).unwrap_or(page));
    report["frame"] = json!("headless");

    if shot {
        let height = report["page"]["height"]
            .as_f64()
            .map_or(VIEWPORT_HEIGHT, |h| (h.ceil() as u32).clamp(200, MAX_SHOT_HEIGHT));
        match screenshot(cdp, session, height).await {
            Ok(Some(data_url)) => report["screenshot"] = json!({ "dataUrl": data_url, "width": VIEWPORT_WIDTH, "height": height }),
            Ok(None) => report["screenshotNote"] = json!("The screenshot was too large to attach."),
            Err(e) => report["screenshotNote"] = json!(format!("The screenshot failed: {e}")),
        }
    }
    if shot {
        ensure_still_on_design(cdp, session, &own_prefix).await?;
    }
    let _ = send(cdp, "Target.closeTarget", json!({ "targetId": target["targetId"] }), None, 5).await;
    Ok(report)
}

async fn ensure_still_on_design(cdp: &Arc<CdpConnection>, session: &str, own_prefix: &str) -> Result<(), String> {
    let at = send(cdp, "Runtime.evaluate", json!({ "expression": "location.href", "returnByValue": true }), Some(session), 10)
        .await
        .map_err(left_the_design)?;
    if at["result"]["value"].as_str().unwrap_or("").starts_with(own_prefix) {
        Ok(())
    } else {
        Err(NAVIGATED_AWAY.to_owned())
    }
}

const NAVIGATED_AWAY: &str = "The page navigated away from the design, so it was not checked.";

/// A page that navigates while the browser is asked about it makes the browser drop the question.
fn left_the_design(e: String) -> String {
    if e.contains("navigated or closed") { NAVIGATED_AWAY.to_owned() } else { e }
}

/// A JPEG of the page at its full height, small enough for the report; `None` when no quality
/// makes it fit.
async fn screenshot(cdp: &Arc<CdpConnection>, session: &str, height: u32) -> Result<Option<String>, String> {
    send(cdp,
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": VIEWPORT_WIDTH, "height": height, "deviceScaleFactor": 1, "mobile": false }),
        Some(session),
        20,
    )
    .await?;
    // Two frames after the resize, so the picture is the page as painted at its full height.
    let _ = send(cdp,
        "Runtime.evaluate",
        json!({ "expression": "new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(1))))", "awaitPromise": true }),
        Some(session),
        5,
    )
    .await;
    for quality in [70, 50, 30] {
        let shot = send(cdp,
            "Page.captureScreenshot",
            json!({
                "format": "jpeg",
                "quality": quality,
                "captureBeyondViewport": false,
                "clip": { "x": 0, "y": 0, "width": VIEWPORT_WIDTH, "height": height, "scale": 1 }
            }),
            Some(session),
            30,
        )
        .await?;
        let Some(data) = shot["data"].as_str() else {
            return Err("The browser returned no picture".to_owned());
        };
        let data_url = format!("data:image/jpeg;base64,{data}");
        if data_url.len() <= MAX_DATA_URL_CHARS {
            return Ok(Some(data_url));
        }
    }
    Ok(None)
}

/// Adds the script and loading errors the bridge posted to the report's findings, as the canvas
/// does (`withRuntimeIssues`): ordered by kind, capped, counted under `runtime`.
fn fold_runtime_issues(report: &mut Value, issues: &[Value]) {
    let runtime: Vec<Value> = issues
        .iter()
        .filter(|i| !matches!(i["kind"].as_str(), Some("navigate-blocked" | "layout")))
        .map(|i| {
            let source = i["source"].as_str().unwrap_or("");
            let line = i["line"].as_u64().unwrap_or(0);
            let at = match (source.is_empty(), line) {
                (true, _) => String::new(),
                (false, 0) => format!(" ({source})"),
                (false, n) => format!(" ({source}:{n})"),
            };
            let text = format!("{}: {}{at}", i["kind"].as_str().unwrap_or("error"), i["message"].as_str().unwrap_or(""));
            json!({ "kind": "runtime", "message": text.chars().take(MAX_FINDING_CHARS).collect::<String>() })
        })
        .collect();
    if runtime.is_empty() {
        return;
    }
    let mut all: Vec<Value> = report["findings"].as_array().cloned().unwrap_or_default();
    let added = runtime.len() as u64;
    all.extend(runtime);
    let rank = |f: &Value| KINDS.iter().position(|k| Some(*k) == f["kind"].as_str()).unwrap_or(KINDS.len());
    all.sort_by_key(rank);
    all.truncate(MAX_FINDINGS);
    report["findings"] = json!(all);
    let seen = report["counts"]["runtime"].as_u64().unwrap_or(0);
    report["counts"]["runtime"] = json!(seen + added);
}

#[cfg(test)]
#[path = "headless_tests.rs"]
mod tests;
