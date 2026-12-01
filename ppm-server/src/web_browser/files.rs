//! Downloads and uploads for PPM's web browser (`download-manager.ts`, `upload-store.ts`).
use axum::body::Body;
use futures_util::StreamExt;
use serde::Serialize;
use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};

pub const DOWNLOAD_TICKET_PREFIX: &str = "/api/web-browser/download/";
pub const MAX_UPLOAD_BYTES: u64 = 100 * 1024 * 1024;
pub const MAX_TOTAL_UPLOAD_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_TOTAL_DOWNLOAD_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const DOWNLOAD_KEEP: Duration = Duration::from_secs(24 * 3600);
const UPLOAD_KEEP: Duration = Duration::from_secs(3600);
const TICKET_TTL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadRecord {
    pub id: String,
    pub name: String,
    pub size_bytes: Option<u64>,
    pub received_bytes: u64,
    pub state: String, // "progress" | "done" | "canceled"
}

struct TicketEntry {
    id: String,
    at: Instant,
}

#[derive(Default)]
pub struct DownloadManager {
    records: Mutex<Vec<DownloadRecord>>,
    tickets: Mutex<HashMap<String, TicketEntry>>,
}

impl DownloadManager {
    pub fn list(&self) -> Vec<DownloadRecord> {
        self.records.lock().unwrap().clone()
    }

    pub fn clear(&self) {
        self.records.lock().unwrap().clear();
        self.tickets.lock().unwrap().clear();
    }

    pub fn on_will_begin(&self, guid: String, suggested: String) -> DownloadRecord {
        let name: String = if suggested.is_empty() {
            "download".into()
        } else {
            suggested.chars().take(255).collect()
        };
        let rec = DownloadRecord {
            id: guid,
            name,
            size_bytes: None,
            received_bytes: 0,
            state: "progress".into(),
        };
        let mut list = self.records.lock().unwrap();
        if let Some(slot) = list.iter_mut().find(|r| r.id == rec.id) {
            *slot = rec.clone();
        } else {
            list.push(rec.clone());
        }
        rec
    }

    /// Returns `(updated_record, should_cancel_over_cap)`.
    pub fn on_progress(
        &self,
        guid: &str,
        received: u64,
        total: Option<u64>,
        cdp_state: &str,
    ) -> Option<(DownloadRecord, bool)> {
        let mut list = self.records.lock().unwrap();
        let idx = list.iter().position(|r| r.id == guid)?;
        list[idx].received_bytes = received;
        if let Some(t) = total.filter(|&v| v > 0) {
            list[idx].size_bytes = Some(t);
        }
        if cdp_state == "completed" {
            list[idx].state = "done".into();
        } else if cdp_state == "canceled" {
            list[idx].state = "canceled".into();
        }
        let sum: u64 = list.iter().map(|r| r.received_bytes).sum();
        let mut cancel = false;
        if list[idx].state == "progress" && sum > MAX_TOTAL_DOWNLOAD_BYTES {
            list[idx].state = "canceled".into();
            cancel = true;
        }
        Some((list[idx].clone(), cancel))
    }

    pub fn mint_ticket(&self, id: &str) -> Option<String> {
        let done = {
            let list = self.records.lock().unwrap();
            list.iter().any(|r| r.id == id && r.state == "done")
        };
        if !done {
            return None;
        }
        let mut tickets = self.tickets.lock().unwrap();
        let now = Instant::now();
        tickets.retain(|_, v| now.saturating_duration_since(v.at) <= TICKET_TTL);
        let ticket = uuid::Uuid::new_v4().to_string();
        tickets.insert(
            ticket.clone(),
            TicketEntry {
                id: id.to_string(),
                at: now,
            },
        );
        Some(ticket)
    }

    pub fn is_ticket(&self, ticket: &str) -> bool {
        let tickets = self.tickets.lock().unwrap();
        tickets
            .get(ticket)
            .is_some_and(|v| Instant::now().saturating_duration_since(v.at) <= TICKET_TTL)
    }

    pub fn spend_ticket(&self, ticket: &str, downloads_dir: &Path) -> Option<(PathBuf, String)> {
        let entry = {
            let mut tickets = self.tickets.lock().unwrap();
            tickets.remove(ticket)
        }?;
        if Instant::now().saturating_duration_since(entry.at) > TICKET_TTL {
            return None;
        }
        let rec = {
            let list = self.records.lock().unwrap();
            list.iter()
                .find(|r| r.id == entry.id && r.state == "done")
                .cloned()
        }?;
        Some((downloads_dir.join(&rec.id), rec.name))
    }

    pub fn prune_old(&self, downloads_dir: &Path) {
        let Ok(entries) = fs::read_dir(downloads_dir) else {
            return;
        };
        let now = SystemTime::now();
        let mut removed = Vec::new();
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            let Ok(mtime) = meta.modified() else { continue };
            if now.duration_since(mtime).unwrap_or_default() > DOWNLOAD_KEEP {
                let _ = fs::remove_file(entry.path());
                if let Some(n) = entry.file_name().to_str() {
                    removed.push(n.to_string());
                }
            }
        }
        if !removed.is_empty() {
            let mut list = self.records.lock().unwrap();
            list.retain(|r| !removed.contains(&r.id));
        }
    }
}

pub fn attachment_header(name: &str) -> String {
    let ascii: String = name
        .chars()
        .map(|c| {
            let code = c as u32;
            if (0x20..=0x7e).contains(&code) && c != '"' && c != '\\' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let encoded = percent_encoding::utf8_percent_encode(name, percent_encoding::NON_ALPHANUMERIC);
    format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")
}

pub fn clean_file_name(raw: &str) -> String {
    let normalized = raw.replace('\\', "/");
    let base = normalized.rsplit('/').next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| {
            let code = c as u32;
            if code <= 0x1f || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim_start_matches('.').trim();
    let name = if cleaned.is_empty() { "file" } else { cleaned };
    if name.len() <= 120 {
        return name.to_string();
    }
    let ext = match name.rfind('.') {
        Some(dot) if dot > 0 && name.len() - dot <= 12 => &name[dot..],
        _ => "",
    };
    let keep = 120usize.saturating_sub(ext.len());
    let mut prefix = String::new();
    for ch in name.chars() {
        if prefix.len() + ch.len_utf8() > keep {
            break;
        }
        prefix.push(ch);
    }
    format!("{prefix}{ext}")
}

pub fn prune_uploads(uploads_dir: &Path) {
    let Ok(entries) = fs::read_dir(uploads_dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        let Ok(mtime) = meta.modified() else { continue };
        if now.duration_since(mtime).unwrap_or_default() > UPLOAD_KEEP {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn uploads_total_bytes(uploads_dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(uploads_dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        if let Ok(inner) = fs::read_dir(entry.path()) {
            for f in inner.flatten() {
                if let Ok(m) = f.metadata() {
                    total = total.saturating_add(m.len());
                }
            }
        }
    }
    total
}

pub async fn save_upload_stream(
    uploads_dir: &Path,
    body: Body,
    raw_name: &str,
) -> Result<String, String> {
    prune_uploads(uploads_dir);
    let already = uploads_total_bytes(uploads_dir);
    if already >= MAX_TOTAL_UPLOAD_BYTES {
        return Err("too many uploads are waiting; try again in a while".into());
    }
    let id = uuid::Uuid::new_v4().to_string();
    let dir = uploads_dir.join(&id);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(clean_file_name(raw_name));
    let mut file = match fs::File::create(&path) {
        Ok(f) => f,
        Err(e) => {
            let _ = fs::remove_dir_all(&dir);
            return Err(e.to_string());
        }
    };
    let mut total = 0u64;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let bytes = match chunk {
            Ok(b) => b,
            Err(e) => {
                drop(file);
                let _ = fs::remove_dir_all(&dir);
                return Err(e.to_string());
            }
        };
        total = total.saturating_add(bytes.len() as u64);
        if total > MAX_UPLOAD_BYTES {
            drop(file);
            let _ = fs::remove_dir_all(&dir);
            return Err(format!(
                "files over {} MB are not accepted",
                MAX_UPLOAD_BYTES / 1024 / 1024
            ));
        }
        if already.saturating_add(total) > MAX_TOTAL_UPLOAD_BYTES {
            drop(file);
            let _ = fs::remove_dir_all(&dir);
            return Err("too many uploads are waiting; try again in a while".into());
        }
        if let Err(e) = file.write_all(&bytes) {
            drop(file);
            let _ = fs::remove_dir_all(&dir);
            return Err(e.to_string());
        }
    }
    let _ = file.flush();
    Ok(id)
}

pub fn upload_path(uploads_dir: &Path, id: &str) -> Option<PathBuf> {
    if id.len() != 36
        || !id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || b == b'-')
    {
        return None;
    }
    let dir = uploads_dir.join(id);
    let mut entries = fs::read_dir(&dir).ok()?;
    let first = entries.next()?.ok()?;
    Some(first.path())
}
