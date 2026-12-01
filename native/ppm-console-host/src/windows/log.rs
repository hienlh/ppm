//! The service's log: `<install>\logs\service.log` plus up to four rotated copies, SYSTEM and
//! Administrators only (the folder ACL set by `install.ps1`). Logs connections, sign-in attempts,
//! surface changes, counts of input events, Ctrl+Alt+Del, start and stop. Never the content of keys,
//! text or clipboard, never a code or a key.

use crate::log_rotation::{needs_rotation, rotate, KEEP};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const FILE_NAME: &str = "service.log";
/// Lines from [`throttled`] allowed per minute; the rest are counted and summarised.
const THROTTLED_PER_MINUTE: u32 = 20;

struct Sink {
    dir: PathBuf,
    file: File,
}

static LOG: Mutex<Option<Sink>> = Mutex::new(None);
static THROTTLE: Mutex<(u64, u32, u32)> = Mutex::new((0, 0, 0));

fn open(dir: &Path) -> Option<File> {
    OpenOptions::new().create(true).append(true).open(dir.join(FILE_NAME)).ok()
}

/// Open the log in `dir`, rotating first if the last run left it over the cap.
pub fn init(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    let too_big = std::fs::metadata(dir.join(FILE_NAME)).map(|m| needs_rotation(m.len())).unwrap_or(false);
    if too_big {
        let _ = rotate(dir, FILE_NAME, KEEP);
    }
    if let Some(file) = open(dir) {
        *LOG.lock().unwrap_or_else(|e| e.into_inner()) = Some(Sink { dir: dir.to_path_buf(), file });
    }
}

pub fn line(text: &str) {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    // One record per line, whatever the text holds: control characters (a newline a remote peer
    // smuggled into a field, or the one tailscaled's errors end with) are written escaped.
    let clean: String = text.trim_end().chars().map(|c| if c.is_control() { format!("\\u{{{:x}}}", c as u32) } else { c.to_string() }).collect();
    let entry = format!("{ms} [{}] {clean}\n", std::process::id());
    let mut guard = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(sink) = guard.as_mut() else {
        eprint!("{entry}");
        return;
    };
    if sink.file.metadata().map(|m| needs_rotation(m.len())).unwrap_or(false) {
        // The handle must be closed before the file can be renamed on Windows.
        let dir = sink.dir.clone();
        *guard = None;
        let _ = rotate(&dir, FILE_NAME, KEEP);
        match open(&dir) {
            Some(file) => *guard = Some(Sink { dir, file }),
            None => {
                eprint!("{entry}");
                return;
            }
        }
    }
    if let Some(sink) = guard.as_mut() {
        let _ = sink.file.write_all(entry.as_bytes());
    }
}

/// For lines a remote peer can cause (refused connections): at most 20 a minute reach the log,
/// the rest are counted and reported once the minute is over.
pub fn throttled(text: &str) {
    let minute = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() / 60)
        .unwrap_or(0);
    let mut t = THROTTLE.lock().unwrap_or_else(|e| e.into_inner());
    if t.0 != minute {
        let skipped = t.2;
        *t = (minute, 0, 0);
        if skipped > 0 {
            line(&format!("{skipped} similar lines were not logged in the previous minute"));
        }
    }
    if t.1 < THROTTLED_PER_MINUTE {
        t.1 += 1;
        drop(t);
        line(text);
    } else {
        t.2 += 1;
    }
}
