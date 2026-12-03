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

/// Owns the spawned browser process and its temporary `--user-data-dir` from creation through
/// completed teardown. Dropping it at any point (error, panic, or async cancellation) kills
/// the child first and then removes the temporary profile directory via `TempDir::drop`.
struct OwnedBrowserResources {
    child: Option<Child>,
    profile: Option<tempfile::TempDir>,
}

impl OwnedBrowserResources {
    fn new(profile: tempfile::TempDir) -> Self {
        Self {
            child: None,
            profile: Some(profile),
        }
    }

    fn profile_path(&self) -> &Path {
        self.profile
            .as_ref()
            .expect("temporary browser profile still owned")
            .path()
    }

    async fn cleanup(&mut self) {
        if let Some(child) = self.child.as_mut() {
            stop_child_bounded(child).await;
        }
        self.child = None;
        if let Some(profile) = self.profile.as_ref() {
            let _ = tokio::fs::remove_dir_all(profile.path()).await;
        }
        self.profile = None;
    }
}

impl Drop for OwnedBrowserResources {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
            drop(child);
        }
        // Dropping `self.profile` invokes `TempDir::drop` after the child has been killed.
        let _ = self.profile.take();
    }
}

pub(crate) struct HeadlessBrowser {
    pub(crate) cdp: Arc<CdpConnection>,
    owned: OwnedBrowserResources,
    close_sent: bool,
    closed: bool,
}

impl HeadlessBrowser {
    /// Stops the browser and removes its temporary profile; never fails.
    ///
    /// Cancellation-safe: `closed` is set only after teardown finishes, so cancelling while
    /// awaiting `Browser.close`, child exit, or profile removal still triggers `Drop` cleanup.
    pub(crate) async fn close(&mut self) {
        if self.closed {
            return;
        }
        if !self.close_sent {
            self.close_sent = true;
            let _ = self
                .cdp
                .send_timeout("Browser.close", json!({}), None, Duration::from_secs(3))
                .await;
        }
        self.cdp.close();
        self.owned.cleanup().await;
        self.closed = true;
    }
}

impl Drop for HeadlessBrowser {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.cdp.close();
        // `self.owned` drops immediately afterwards, killing the child and removing the TempDir.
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

fn make_temp_profile() -> Result<tempfile::TempDir, String> {
    tempfile::Builder::new()
        .prefix("ppm-design-shot-")
        .tempdir()
        .map_err(|e| format!("Could not create temporary browser profile: {e}"))
}

#[cfg(unix)]
async fn launch_over_pipe(binary: &Path) -> Option<HeadlessBrowser> {
    let mut owned = OwnedBrowserResources::new(make_temp_profile().ok()?);
    let mut args = base_args();
    args.push(format!("--user-data-dir={}", owned.profile_path().display()));
    args.push("--remote-debugging-pipe".to_owned());
    args.push("about:blank".to_owned());

    let mut cmd = Command::new(binary);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let exe = binary.to_string_lossy().into_owned();
    let (child, cdp) = crate::web_browser::cdp::spawn_pipe_cdp(&mut cmd, &exe).ok()?;
    owned.child = Some(child);

    let mut browser = HeadlessBrowser {
        cdp,
        owned,
        close_sent: false,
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
    let mut owned = OwnedBrowserResources::new(make_temp_profile()?);
    let mut args = base_args();
    args.push(format!("--user-data-dir={}", owned.profile_path().display()));
    args.push("--remote-debugging-port=0".to_owned());
    args.push("about:blank".to_owned());

    let mut cmd = Command::new(binary);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let child = cmd
        .spawn()
        .map_err(|e| format!("Could not start browser: {e}"))?;
    owned.child = Some(child);

    let deadline = tokio::time::Instant::now() + START_TIMEOUT;
    let port_file = owned.profile_path().join("DevToolsActivePort");
    let mut active: Option<(u16, String)> = None;

    while tokio::time::Instant::now() < deadline {
        if let Some(child) = owned.child.as_mut() {
            if let Ok(Some(status)) = child.try_wait() {
                owned.child = None;
                owned.cleanup().await;
                let code = status
                    .code()
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "null".to_owned());
                return Err(format!("The browser exited at start (code {code})"));
            }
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
        owned.cleanup().await;
        return Err("The browser did not open DevTools in time".to_owned());
    };

    let ws_url = format!("ws://127.0.0.1:{port}{ws_path}");
    let cdp = match connect_ws_cdp(&ws_url).await {
        Ok(c) => c,
        Err(e) => {
            owned.cleanup().await;
            return Err(e);
        }
    };

    Ok(HeadlessBrowser {
        cdp,
        owned,
        close_sent: false,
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    async fn wait_for_marker(path: &Path) -> serde_json::Value {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while tokio::time::Instant::now() < deadline {
            if let Ok(raw) = tokio::fs::read_to_string(path).await {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                    return val;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("marker file {} did not appear in time", path.display());
    }

    async fn assert_pid_gone(pid: i32) {
        let raw_pid = rustix::process::Pid::from_raw(pid).expect("valid pid");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            match rustix::process::test_kill_process(raw_pid) {
                Err(rustix::io::Errno::SRCH) => return,
                _ => {
                    // Check if Linux /proc reports zombie (reaping by Tokio orphan reaper is async).
                    if let Ok(stat) = tokio::fs::read_to_string(format!("/proc/{pid}/stat")).await {
                        if stat
                            .rsplit_once(')')
                            .and_then(|(_, rest)| rest.split_whitespace().next())
                            == Some("Z")
                        {
                            tokio::time::sleep(Duration::from_millis(25)).await;
                            continue;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            }
        }
        panic!("process {pid} is still alive after cancellation");
    }

    fn write_exec(path: &Path, body: &str) {
        std::fs::write(path, body).unwrap();
        let mut perm = std::fs::metadata(path).unwrap().permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(path, perm).unwrap();
    }

    #[tokio::test]
    async fn cancel_during_port_startup_wait_kills_process_and_removes_profile() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("port-wait.json");
        let script = dir.path().join("stall-port-file.py");
        write_exec(
            &script,
            &r#"#!/usr/bin/python3
import json, os, sys, time
marker = __MARKER__
profile = next(a.split("=", 1)[1] for a in sys.argv[1:] if a.startswith("--user-data-dir="))
tmp = marker + ".tmp"
with open(tmp, "w") as f:
    json.dump({"pid": os.getpid(), "profile": profile}, f)
os.replace(tmp, marker)
time.sleep(60)
"#
            .replace("__MARKER__", &format!("{:?}", marker.to_str().unwrap())),
        );

        let task = tokio::spawn({
            let script = script.clone();
            async move { launch_over_port(&script).await }
        });

        let info = wait_for_marker(&marker).await;
        let pid = info["pid"].as_i64().unwrap() as i32;
        let profile = PathBuf::from(info["profile"].as_str().unwrap());
        assert!(profile.is_dir(), "profile should exist while waiting");

        task.abort();
        let _ = task.await;

        assert!(
            !profile.exists(),
            "profile dir {} leaked after port-startup cancellation",
            profile.display()
        );
        assert_pid_gone(pid).await;
    }

    #[tokio::test]
    async fn cancel_during_port_ws_handshake_kills_process_and_removes_profile() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("ws-stall.json");
        let script = dir.path().join("stall-ws-handshake.py");
        write_exec(
            &script,
            &r#"#!/usr/bin/python3
import json, os, socket, sys, time
from pathlib import Path
marker = __MARKER__
profile = Path(next(a.split("=", 1)[1] for a in sys.argv[1:] if a.startswith("--user-data-dir=")))
srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", 0))
srv.listen(4)
port = srv.getsockname()[1]
(profile / "DevToolsActivePort").write_text(f"{port}\n/devtools/browser/stall\n")
conn, _ = srv.accept()
# Read the client's upgrade request, then hold open without sending 101.
conn.recv(4096)
tmp = marker + ".tmp"
with open(tmp, "w") as f:
    json.dump({"pid": os.getpid(), "profile": str(profile)}, f)
os.replace(tmp, marker)
time.sleep(60)
"#
            .replace("__MARKER__", &format!("{:?}", marker.to_str().unwrap())),
        );

        let task = tokio::spawn({
            let script = script.clone();
            async move { launch_over_port(&script).await }
        });

        let info = wait_for_marker(&marker).await;
        let pid = info["pid"].as_i64().unwrap() as i32;
        let profile = PathBuf::from(info["profile"].as_str().unwrap());
        assert!(profile.is_dir(), "profile should exist during WS handshake");

        task.abort();
        let _ = task.await;

        assert!(
            !profile.exists(),
            "profile dir {} leaked after WS-handshake cancellation",
            profile.display()
        );
        assert_pid_gone(pid).await;
    }

    #[tokio::test]
    async fn cancel_during_browser_close_kills_process_and_removes_profile() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("close-stall.json");
        let script = dir.path().join("stall-browser-close.py");
        write_exec(
            &script,
            &r#"#!/usr/bin/python3
import json, os, sys, time
marker = __MARKER__
profile = next(a.split("=", 1)[1] for a in sys.argv[1:] if a.startswith("--user-data-dir="))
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
        msg = json.loads(raw.decode("utf-8"))
        meth = msg.get("method")
        if meth == "Browser.getVersion":
            os.write(4, (json.dumps({"id": msg["id"], "result": {"product": "StallClose/1.0"}}) + "\0").encode())
        elif meth == "Browser.close":
            tmp = marker + ".tmp"
            with open(tmp, "w") as f:
                json.dump({"pid": os.getpid(), "profile": profile}, f)
            os.replace(tmp, marker)
            time.sleep(60)
"#
            .replace("__MARKER__", &format!("{:?}", marker.to_str().unwrap())),
        );

        let mut browser = launch_over_pipe(&script)
            .await
            .expect("pipe launch should succeed");
        let profile = browser.owned.profile_path().to_path_buf();
        assert!(profile.is_dir(), "profile should exist before close");

        let close_task = tokio::spawn(async move {
            browser.close().await;
        });

        let info = wait_for_marker(&marker).await;
        let pid = info["pid"].as_i64().unwrap() as i32;
        assert_eq!(info["profile"].as_str().unwrap(), profile.to_str().unwrap());

        close_task.abort();
        let _ = close_task.await;

        assert!(
            !profile.exists(),
            "profile dir {} leaked after Browser.close cancellation",
            profile.display()
        );
        assert_pid_gone(pid).await;
    }
}
