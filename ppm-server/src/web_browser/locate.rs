//! Browser discovery on the host (`chrome-locate.ts`).
//! Only real executables proved with `--version` are returned; cached for 60s.
use serde::Serialize;
#[cfg(not(target_os = "macos"))]
use std::path::PathBuf;
#[cfg(not(windows))]
use std::process::Stdio;
use std::{
    collections::HashSet,
    path::Path,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

const CACHE_TTL: Duration = Duration::from_secs(60);
#[cfg(not(windows))]
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FoundBrowser {
    pub path: String,
    pub name: String,
    pub version: String,
}

struct Cache {
    at: Instant,
    path_env: String,
    list: Vec<FoundBrowser>,
}

static CACHE: OnceLock<Mutex<Option<Cache>>> = OnceLock::new();

#[cfg(all(unix, not(target_os = "macos")))]
fn which(cmd: &str) -> Option<PathBuf> {
    crate::storage::platform_win::which_in_path(cmd, None)
}

fn candidate_paths() -> Vec<(String, String)> {
    #[cfg(windows)]
    {
        let mut out = Vec::new();
        for key in ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"] {
            let Some(root) = std::env::var_os(key).filter(|v| !v.is_empty()) else {
                continue;
            };
            let root = PathBuf::from(root);
            out.push((
                root.join("Google")
                    .join("Chrome")
                    .join("Application")
                    .join("chrome.exe")
                    .to_string_lossy()
                    .into_owned(),
                "Google Chrome".into(),
            ));
            out.push((
                root.join("Microsoft")
                    .join("Edge")
                    .join("Application")
                    .join("msedge.exe")
                    .to_string_lossy()
                    .into_owned(),
                "Microsoft Edge".into(),
            ));
            out.push((
                root.join("Chromium")
                    .join("Application")
                    .join("chrome.exe")
                    .to_string_lossy()
                    .into_owned(),
                "Chromium".into(),
            ));
        }
        out
    }
    #[cfg(target_os = "macos")]
    {
        vec![
            (
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into(),
                "Google Chrome".into(),
            ),
            (
                "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge".into(),
                "Microsoft Edge".into(),
            ),
            (
                "/Applications/Chromium.app/Contents/MacOS/Chromium".into(),
                "Chromium".into(),
            ),
        ]
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let mut out = Vec::new();
        for cmd in [
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
            "microsoft-edge",
        ] {
            if let Some(p) = which(cmd) {
                out.push((p.to_string_lossy().into_owned(), cmd.to_string()));
            }
        }
        out.push(("/usr/bin/google-chrome".into(), "Google Chrome".into()));
        out.push(("/snap/bin/chromium".into(), "Chromium".into()));
        out
    }
}

#[cfg(not(windows))]
fn extract_version(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut start = None;
    let mut end = 0usize;
    for (i, b) in trimmed.bytes().enumerate() {
        if b.is_ascii_digit() || b == b'.' {
            if start.is_none() {
                start = Some(i);
            }
            end = i + 1;
        } else if start.is_some() {
            break;
        }
    }
    match start {
        Some(s) => Some(trimmed[s..end].to_string()),
        None => Some(trimmed.to_string()),
    }
}

#[cfg(windows)]
fn is_dotted_quad(s: &str) -> bool {
    let mut parts = 0usize;
    for p in s.split('.') {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        parts += 1;
    }
    parts == 4
}

async fn version_of(path: &str) -> Option<String> {
    #[cfg(windows)]
    {
        // chrome.exe --version prints nothing on Windows; the sibling folder is named after the version.
        let dir = Path::new(path).parent()?;
        let entries = std::fs::read_dir(dir).ok()?;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_dotted_quad(&name) {
                return Some(name);
            }
        }
        Some("unknown".into())
    }
    #[cfg(not(windows))]
    {
        let child = tokio::process::Command::new(path)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let out = match tokio::time::timeout(VERSION_TIMEOUT, child.wait_with_output()).await {
            Ok(Ok(o)) if o.status.success() => o,
            _ => return None,
        };
        let text = String::from_utf8_lossy(&out.stdout);
        extract_version(&text)
    }
}

pub async fn find_browsers() -> Vec<FoundBrowser> {
    let path_env = std::env::var("PATH").unwrap_or_default();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    {
        let guard = cache.lock().unwrap();
        if let Some(c) = guard.as_ref() {
            if c.path_env == path_env && c.at.elapsed() < CACHE_TTL {
                return c.list.clone();
            }
        }
    }
    let mut seen = HashSet::new();
    let mut list = Vec::new();
    for (path, name) in candidate_paths() {
        let key = path.to_ascii_lowercase();
        if !seen.insert(key) || !Path::new(&path).exists() {
            continue;
        }
        if let Some(version) = version_of(&path).await {
            list.push(FoundBrowser {
                path,
                name,
                version,
            });
        }
    }
    *cache.lock().unwrap() = Some(Cache {
        at: Instant::now(),
        path_env,
        list: list.clone(),
    });
    list
}

pub async fn pick_browser(configured: Option<&str>) -> Option<FoundBrowser> {
    let list = find_browsers().await;
    if let Some(cfg) = configured {
        if let Some(found) = list.iter().find(|b| b.path.eq_ignore_ascii_case(cfg)) {
            return Some(found.clone());
        }
    }
    list.into_iter().next()
}

pub fn install_hint() -> &'static str {
    #[cfg(windows)]
    {
        "Install Google Chrome or Microsoft Edge."
    }
    #[cfg(target_os = "macos")]
    {
        "Install Google Chrome (brew install --cask google-chrome)."
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        "Install Chromium or Google Chrome (for example: sudo apt install chromium)."
    }
}
