//! Headless Chromium-family browser discovery and launch for `design_screenshot`
//! (`src/services/design/shots/headless-browser.ts`).
use crate::web_browser::cdp::{connect_ws_cdp, CdpConnection};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::process::{Child, Command};

pub(crate) const NO_BROWSER_MESSAGE: &str =
    "No Chrome, Edge or Chromium was found on the machine PPM runs on, so PPM cannot render the design to PNG. Install one, or set PPM_HEADLESS_BROWSER to its path.";

const START_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(unix)]
const PIPE_HELLO_TIMEOUT: Duration = Duration::from_secs(5);

const PATH_NAMES: &[&str] = &[
    "google-chrome",
    "google-chrome-stable",
    "chromium",
    "chromium-browser",
    "microsoft-edge",
    "microsoft-edge-stable",
];

fn platform_candidates() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let mut out = Vec::new();
        for key in ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"] {
            let Some(root) = std::env::var_os(key).filter(|v| !v.is_empty()) else {
                continue;
            };
            let root = PathBuf::from(root);
            out.push(root.join("Microsoft").join("Edge").join("Application").join("msedge.exe"));
            out.push(root.join("Google").join("Chrome").join("Application").join("chrome.exe"));
            out.push(root.join("Chromium").join("Application").join("chrome.exe"));
        }
        out
    }
    #[cfg(target_os = "macos")]
    {
        vec![
            PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
            PathBuf::from("/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
            PathBuf::from("/Applications/Chromium.app/Contents/MacOS/Chromium"),
        ]
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Vec::new()
    }
}

/// The browser binary to use, or `None` when this machine has none PPM knows how to find.
pub(crate) fn find_headless_browser() -> Option<PathBuf> {
    let override_var = std::env::var("PPM_HEADLESS_BROWSER").ok();
    find_headless_browser_with_override(override_var.as_deref())
}

pub(crate) fn find_headless_browser_with_override(override_var: Option<&str>) -> Option<PathBuf> {
    if let Some(named) = override_var.map(str::trim).filter(|s| !s.is_empty()) {
        let path = PathBuf::from(named);
        return path.exists().then_some(path);
    }
    for cand in platform_candidates() {
        if cand.exists() {
            return Some(cand);
        }
    }
    for name in PATH_NAMES {
        if let Some(found) = crate::storage::platform_win::which_in_path(name, None) {
            return Some(found);
        }
    }
    None
}

fn base_args() -> Vec<String> {
    #[allow(unused_mut)]
    let mut args = vec![
        "--headless=new".to_owned(),
        "--disable-gpu".to_owned(),
        "--no-first-run".to_owned(),
        "--no-default-browser-check".to_owned(),
        "--hide-scrollbars".to_owned(),
        "--disable-extensions".to_owned(),
        "--disable-sync".to_owned(),
        "--disable-background-networking".to_owned(),
        "--mute-audio".to_owned(),
    ];
    #[cfg(unix)]
    if rustix::process::getuid().is_root() {
        args.push("--no-sandbox".to_owned());
    }
    args
}

pub(crate) struct HeadlessBrowser {
    pub(crate) cdp: Arc<CdpConnection>,
    child: Option<Child>,
    profile: PathBuf,
    closed: bool,
}

impl HeadlessBrowser {
    /// Stops the browser and removes its temporary profile; never fails.
    pub(crate) async fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        let _ = self
            .cdp
            .send_timeout("Browser.close", json!({}), None, Duration::from_secs(3))
            .await;
        self.cdp.close();
        if let Some(mut child) = self.child.take() {
            stop_child_bounded(&mut child).await;
        }
        let _ = tokio::fs::remove_dir_all(&self.profile).await;
    }
}

impl Drop for HeadlessBrowser {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.cdp.close();
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
        }
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

async fn stop_child_bounded(child: &mut Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    if tokio::time::timeout(Duration::from_secs(3), child.wait())
        .await
        .is_err()
    {
        let _ = child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
    }
}

fn make_temp_profile() -> Result<PathBuf, String> {
    tempfile::Builder::new()
        .prefix("ppm-design-shot-")
        .tempdir()
        .map(|d| d.keep())
        .map_err(|e| format!("Could not create temporary browser profile: {e}"))
}

#[cfg(unix)]
async fn launch_over_pipe(binary: &Path) -> Option<HeadlessBrowser> {
    let profile = make_temp_profile().ok()?;
    let mut args = base_args();
    args.push(format!("--user-data-dir={}", profile.display()));
    args.push("--remote-debugging-pipe".to_owned());
    args.push("about:blank".to_owned());

    let mut cmd = Command::new(binary);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let exe = binary.to_string_lossy().into_owned();
    let Ok((child, cdp)) = crate::web_browser::cdp::spawn_pipe_cdp(&mut cmd, &exe) else {
        let _ = tokio::fs::remove_dir_all(&profile).await;
        return None;
    };

    let mut browser = HeadlessBrowser {
        cdp,
        child: Some(child),
        profile,
        closed: false,
    };
    if browser
        .cdp
        .send_timeout("Browser.getVersion", json!({}), None, PIPE_HELLO_TIMEOUT)
        .await
        .is_ok()
    {
        Some(browser)
    } else {
        browser.close().await;
        None
    }
}

async fn launch_over_port(binary: &Path) -> Result<HeadlessBrowser, String> {
    let profile = make_temp_profile()?;
    let mut args = base_args();
    args.push(format!("--user-data-dir={}", profile.display()));
    args.push("--remote-debugging-port=0".to_owned());
    args.push("about:blank".to_owned());

    let mut cmd = Command::new(binary);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = tokio::fs::remove_dir_all(&profile).await;
            return Err(format!("Could not start browser: {e}"));
        }
    };

    let deadline = tokio::time::Instant::now() + START_TIMEOUT;
    let port_file = profile.join("DevToolsActivePort");
    let mut active: Option<(u16, String)> = None;

    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            let _ = tokio::fs::remove_dir_all(&profile).await;
            let code = status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "null".to_owned());
            return Err(format!("The browser exited at start (code {code})"));
        }
        if let Ok(text) = tokio::fs::read_to_string(&port_file).await {
            let mut lines = text.lines();
            let port = lines
                .next()
                .and_then(|s| s.trim().parse::<u16>().ok())
                .filter(|&p| p > 0);
            let path = lines
                .next()
                .map(str::trim)
                .filter(|s| s.starts_with('/') && !s.chars().any(char::is_whitespace));
            if let (Some(p), Some(ws_path)) = (port, path) {
                active = Some((p, ws_path.to_owned()));
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let Some((port, ws_path)) = active else {
        stop_child_bounded(&mut child).await;
        let _ = tokio::fs::remove_dir_all(&profile).await;
        return Err("The browser did not open DevTools in time".to_owned());
    };

    let ws_url = format!("ws://127.0.0.1:{port}{ws_path}");
    let cdp = match connect_ws_cdp(&ws_url).await {
        Ok(c) => c,
        Err(e) => {
            stop_child_bounded(&mut child).await;
            let _ = tokio::fs::remove_dir_all(&profile).await;
            return Err(e);
        }
    };

    Ok(HeadlessBrowser {
        cdp,
        child: Some(child),
        profile,
        closed: false,
    })
}

/// Starts `binary` headless with an empty temporary profile and connects over CDP.
pub(crate) async fn launch_headless_browser(binary: &Path) -> Result<HeadlessBrowser, String> {
    #[cfg(unix)]
    if let Some(piped) = launch_over_pipe(binary).await {
        return Ok(piped);
    }
    launch_over_port(binary).await
}
