//! Encrypted attachment file storage and magic-byte sniffing.
use ring::rand::{SecureRandom, SystemRandom};
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const RETIRED_DIR_NAME: &str = "retired";
pub const RETIRED_MAX_AGE_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const MAX_FILE_NAME: usize = 255;

pub fn vault_files_dir(home: &Path) -> PathBuf {
    home.join("vault-files")
}

pub fn sniff_vault_file_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 3 && bytes[0] == 0xff && bytes[1] == 0xd8 && bytes[2] == 0xff {
        return Some("image/jpeg");
    }
    if bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        return Some("image/png");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.len() >= 5 && &bytes[..5] == b"%PDF-" {
        return Some("application/pdf");
    }
    None
}

pub fn clean_file_name(name: Option<&str>, mime: &str) -> String {
    let ext = match mime {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "application/pdf" => "pdf",
        _ => "bin",
    };
    let raw = name.unwrap_or("");
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .filter(|&c| {
            let cp = c as u32;
            cp >= 0x20 && cp != 0x7f && c != '"'
        })
        .collect();
    let trimmed = cleaned.trim();
    let truncated: String = {
        // Match JS .slice(0, MAX_FILE_NAME) (UTF-16 code units).
        let mut units = 0usize;
        let mut out = String::new();
        for ch in trimmed.chars() {
            let u = ch.len_utf16();
            if units + u > MAX_FILE_NAME {
                break;
            }
            units += u;
            out.push(ch);
        }
        out
    };
    if truncated.is_empty() {
        format!("file.{ext}")
    } else {
        truncated
    }
}

pub fn is_vault_file_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn vault_file_name(file_id: &str) -> Result<String, String> {
    if !is_vault_file_id(file_id) {
        return Err("Invalid vault file id".into());
    }
    Ok(format!("{file_id}.bin"))
}

pub fn new_vault_file_id() -> Result<String, String> {
    let mut raw = [0u8; 16];
    SystemRandom::new()
        .fill(&mut raw)
        .map_err(|_| "Random generation failed".to_string())?;
    Ok(raw.iter().map(|b| format!("{b:02x}")).collect())
}

fn ensure_dir(dir: &Path) -> std::io::Result<()> {
    if !dir.exists() {
        fs::DirBuilder::new().mode(0o700).recursive(true).create(dir)?;
    }
    Ok(())
}

pub fn write_vault_file(file_id: &str, bytes: &[u8], dir: &Path) -> Result<(), String> {
    ensure_dir(dir).map_err(|_| "Could not create vault files directory".to_string())?;
    let target = dir.join(vault_file_name(file_id)?);
    let mut suffix = [0u8; 4];
    SystemRandom::new()
        .fill(&mut suffix)
        .map_err(|_| "Random generation failed".to_string())?;
    let hex_suffix: String = suffix.iter().map(|b| format!("{b:02x}")).collect();
    let tmp = dir.join(format!("{file_id}.bin.{hex_suffix}.tmp"));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|_| "Could not open vault file".to_string())?;
    let write_res = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
        return Err("Could not write vault file".into());
    }
    if fs::rename(&tmp, &target).is_err() {
        let _ = fs::remove_file(&tmp);
        return Err("Could not save vault file".into());
    }
    Ok(())
}

pub fn read_vault_file(file_id: &str, dir: &Path) -> Option<Vec<u8>> {
    let name = vault_file_name(file_id).ok()?;
    for path in [dir.join(&name), dir.join(RETIRED_DIR_NAME).join(&name)] {
        if let Ok(bytes) = fs::read(&path) {
            return Some(bytes);
        }
    }
    None
}

pub fn retire_vault_file(file_id: &str, dir: &Path, now_ms: i64) {
    let Ok(name) = vault_file_name(file_id) else {
        return;
    };
    let from = dir.join(&name);
    if !from.exists() {
        return;
    }
    let retired = dir.join(RETIRED_DIR_NAME);
    if ensure_dir(&retired).is_err() {
        return;
    }
    if fs::rename(&from, retired.join(&name)).is_ok() {
        if let Ok(mut f) = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(retired.join(format!("{file_id}.retired")))
        {
            let _ = f.write_all(now_ms.to_string().as_bytes());
        }
    }
}

pub fn retire_unreferenced(referenced: &HashSet<String>, dir: &Path, now_ms: i64) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut retired = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(stem) = name.strip_suffix(".bin") {
            if is_vault_file_id(stem) && !referenced.contains(stem) {
                retire_vault_file(stem, dir, now_ms);
                retired += 1;
            }
        } else if name.ends_with(".tmp") {
            let _ = fs::remove_file(entry.path());
        }
    }
    retired
}

pub fn purge_retired(collected_before: i64, dir: &Path, now_ms: i64) -> usize {
    let retired = dir.join(RETIRED_DIR_NAME);
    let Ok(entries) = fs::read_dir(&retired) else {
        return 0;
    };
    let mut purged = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(stem) = name.strip_suffix(".bin") else {
            continue;
        };
        if !is_vault_file_id(stem) {
            continue;
        }
        let stamp = retired.join(format!("{stem}.retired"));
        let mut at: i64 = fs::read_to_string(&stamp)
            .ok()
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0);
        if at == 0 {
            at = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            if at == 0 {
                continue;
            }
        }
        if at < collected_before || now_ms - at > RETIRED_MAX_AGE_MS {
            if fs::remove_file(entry.path()).is_ok() {
                purged += 1;
            }
            let _ = fs::remove_file(&stamp);
        }
    }
    purged
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
