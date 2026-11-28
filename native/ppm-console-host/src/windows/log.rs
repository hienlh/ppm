//! The spike's log: `<install>\logs\spike.log`, SYSTEM and Administrators only (the folder ACL
//! set by `install.ps1`). Logs connections, sign-in attempts, surface changes, counts of input
//! events, Ctrl+Alt+Del, start and stop. Never the content of keys or text, never the code.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

static LOG: Mutex<Option<File>> = Mutex::new(None);

/// Open (or start over, when it has grown past 5 MB) the log in `dir`.
pub fn init(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    let path = dir.join("spike.log");
    let too_big = std::fs::metadata(&path).map(|m| m.len() > MAX_LOG_BYTES).unwrap_or(false);
    let file = OpenOptions::new().create(true).append(!too_big).write(true).truncate(too_big).open(&path);
    if let Ok(f) = file {
        *LOG.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    }
}

pub fn line(text: &str) {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let entry = format!("{ms} [{}] {text}\n", std::process::id());
    let mut guard = LOG.lock().unwrap_or_else(|e| e.into_inner());
    match guard.as_mut() {
        Some(f) => {
            let _ = f.write_all(entry.as_bytes());
        }
        None => eprint!("{entry}"),
    }
}
