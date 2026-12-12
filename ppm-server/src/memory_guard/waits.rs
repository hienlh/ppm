//! Persistent `memory_wait` store, wake picker, wake messages, and `/api/sessions-mcp` tool handler
//! (`src/services/memory-guard/memory-waits.ts` and `src/services/session-collab/collab-memory-wait.ts`).

use super::config::{
    fmt_gb_number, DEFAULT_MEMORY_WAIT_HOURS, MAX_MEMORY_WAIT_FREE_GB, MAX_MEMORY_WAIT_HOURS,
    MAX_MEMORY_WAIT_NOTE_CHARS, MIN_MEMORY_WAIT_FREE_GB,
};
use crate::{api, mcp_http::text_result, metrics::read_system_commit, Server};
use chrono::{DateTime, SecondsFormat};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// Between two wakes for free memory, at least this long (3 minutes).
pub const WAKE_SPACING_MS: i64 = 3 * 60_000;
/// A chat woken this recently is not released for memory: its message is on the way (2 minutes).
pub const WOKEN_GRACE_MS: i64 = 2 * 60_000;

fn serialize_js_number<S: serde::Serializer>(v: &f64, s: S) -> Result<S::Ok, S::Error> {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 9.0e15 {
        s.serialize_i64(*v as i64)
    } else {
        s.serialize_f64(*v)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryWait {
    #[serde(rename = "sessionId")]
    pub session_id: String,
    #[serde(rename = "projectName")]
    pub project_name: String,
    #[serde(rename = "providerId")]
    pub provider_id: String,
    #[serde(rename = "freeGB", serialize_with = "serialize_js_number")]
    pub free_gb: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub since: i64,
    #[serde(rename = "expiresAt")]
    pub expires_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeWhy {
    Free,
    Expired,
}

impl WakeWhy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::Expired => "expired",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WakeDecision {
    pub wait: MemoryWait,
    pub why: WakeWhy,
}

/// Pure wake selector (`pickWakes`). Expired waits are always woken; at most one ready wait is
/// woken if `WAKE_SPACING_MS` has elapsed since `last_free_wake_at`, oldest first.
pub fn pick_wakes(
    waits: &[MemoryWait],
    free_mb: Option<i64>,
    now_ms: i64,
    last_free_wake_at: i64,
) -> Vec<WakeDecision> {
    let mut out: Vec<WakeDecision> = waits
        .iter()
        .filter(|w| now_ms >= w.expires_at)
        .cloned()
        .map(|wait| WakeDecision {
            wait,
            why: WakeWhy::Expired,
        })
        .collect();
    let Some(mb) = free_mb else {
        return out;
    };
    if now_ms.saturating_sub(last_free_wake_at) < WAKE_SPACING_MS {
        return out;
    }
    let mut ready: Vec<&MemoryWait> = waits
        .iter()
        .filter(|w| now_ms < w.expires_at && (mb as f64) >= w.free_gb * 1024.0)
        .collect();
    ready.sort_by_key(|w| w.since);
    if let Some(first) = ready.first() {
        out.push(WakeDecision {
            wait: (*first).clone(),
            why: WakeWhy::Free,
        });
    }
    out
}

fn fmt_gb1(mb: i64) -> String {
    format!("{:.1}", mb as f64 / 1024.0)
}

fn round1_gb(mb: i64) -> f64 {
    ((mb as f64 / 1024.0) * 10.0 + 0.5).floor() / 10.0
}

fn json_num(v: f64) -> Value {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 9.0e15 {
        json!(v as i64)
    } else {
        json!(v)
    }
}

/// Exact wake message delivered to the chat (`memoryWakeMessage`).
pub fn memory_wake_message(d: &WakeDecision, free_mb: Option<i64>) -> String {
    let asked = format!(
        "you asked PPM (memory_wait) to wake you at {} GB free",
        fmt_gb_number(d.wait.free_gb)
    );
    let free = match free_mb {
        Some(mb) => format!(" ({} GB free now)", fmt_gb1(mb)),
        None => String::new(),
    };
    let note = match d.wait.note.as_deref() {
        Some(n) if !n.is_empty() => format!("\nYour note: {n}"),
        _ => String::new(),
    };
    match d.why {
        WakeWhy::Free => format!(
            "[PPM] Memory is back: {asked}{free}. Go on with what you were waiting to run. \
             Heavy jobs still run one at a time on this machine, so if PPM holds yours again, call memory_wait again and end your turn.{note}"
        ),
        WakeWhy::Expired => format!(
            "[PPM] Your memory wait ran out: {asked}, and it did not get there before the deadline{free}. \
             Decide whether to run with less (fewer workers, a smaller heap), wait again with memory_wait, or tell whoever asked for the job.{note}"
        ),
    }
}

struct MemoryWaitsInner {
    file: Option<PathBuf>,
    waits: HashMap<String, MemoryWait>,
    woken_at: HashMap<String, i64>,
    last_free_wake_at: i64,
    loaded: bool,
}

impl MemoryWaitsInner {
    fn load(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        let Some(ref path) = self.file else {
            return;
        };
        let Ok(raw) = fs::read_to_string(path) else {
            return;
        };
        let Ok(items) = serde_json::from_str::<Vec<Value>>(&raw) else {
            return;
        };
        for item in items {
            if let Ok(w) = serde_json::from_value::<MemoryWait>(item) {
                if w.free_gb.is_finite() {
                    self.waits.insert(w.session_id.clone(), w);
                }
            }
        }
    }

    fn save(&self) {
        let Some(ref path) = self.file else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let list: Vec<&MemoryWait> = self.waits.values().collect();
        let Ok(bytes) = serde_json::to_vec(&list) else {
            return;
        };
        let tmp = path.with_extension("json.tmp");
        if write_private_file(&tmp, &bytes).is_ok() {
            let _ = fs::rename(&tmp, path);
        }
    }
}

fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(bytes)?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        fs::write(path, bytes)
    }
}

#[derive(Clone)]
pub struct MemoryWaits(Arc<Mutex<MemoryWaitsInner>>);

impl Default for MemoryWaits {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl MemoryWaits {
    pub fn in_memory() -> Self {
        Self(Arc::new(Mutex::new(MemoryWaitsInner {
            file: None,
            waits: HashMap::new(),
            woken_at: HashMap::new(),
            last_free_wake_at: 0,
            loaded: false,
        })))
    }

    pub fn for_home(home: &Path) -> Self {
        Self(Arc::new(Mutex::new(MemoryWaitsInner {
            file: Some(home.join("memory-waits.json")),
            waits: HashMap::new(),
            woken_at: HashMap::new(),
            last_free_wake_at: 0,
            loaded: false,
        })))
    }

    pub fn set(&self, wait: MemoryWait) {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        g.load();
        g.waits.insert(wait.session_id.clone(), wait);
        g.save();
    }

    pub fn clear(&self, session_id: &str) -> bool {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        g.load();
        let had = g.waits.remove(session_id).is_some();
        if had {
            g.save();
        }
        had
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn get(&self, session_id: &str) -> Option<MemoryWait> {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        g.load();
        g.waits.get(session_id).cloned()
    }

    /// Every chat waiting for free memory now, oldest wait first.
    pub fn list(&self) -> Vec<MemoryWait> {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        g.load();
        let mut all: Vec<MemoryWait> = g.waits.values().cloned().collect();
        all.sort_by(|a, b| a.since.cmp(&b.since).then_with(|| a.session_id.cmp(&b.session_id)));
        all
    }

    pub fn is_waiting(&self, session_id: &str) -> bool {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        g.load();
        g.waits.contains_key(session_id)
    }

    pub fn recently_woken(&self, session_id: &str, now_ms: i64) -> bool {
        let g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        g.woken_at
            .get(session_id)
            .is_some_and(|&at| now_ms.saturating_sub(at) < WOKEN_GRACE_MS)
    }

    pub fn take_wakes(&self, free_mb: Option<i64>, now_ms: i64) -> Vec<WakeDecision> {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        g.load();
        g.woken_at
            .retain(|_, at| now_ms.saturating_sub(*at) < WOKEN_GRACE_MS);
        let current: Vec<MemoryWait> = g.waits.values().cloned().collect();
        let picks = pick_wakes(&current, free_mb, now_ms, g.last_free_wake_at);
        if picks.is_empty() {
            return picks;
        }
        for p in &picks {
            g.waits.remove(&p.wait.session_id);
            g.woken_at.insert(p.wait.session_id.clone(), now_ms);
            if p.why == WakeWhy::Free {
                g.last_free_wake_at = now_ms;
            }
        }
        g.save();
        picks
    }
}

fn json_result(v: &Value) -> Value {
    let body = serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string());
    text_result(&body, false)
}

fn iso_utc_ms(ms: i64) -> String {
    DateTime::from_timestamp_millis(ms)
        .unwrap_or_else(|| DateTime::from_timestamp_millis(0).expect("unix epoch"))
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Pure core of the `memory_wait` MCP tool (`memoryWaitTool`).
pub fn eval_memory_wait(
    waits: &MemoryWaits,
    session_id: &str,
    project_name: &str,
    provider_id: &str,
    args: &Value,
    free_mb: Option<i64>,
    now_ms: i64,
) -> Value {
    let free_gb = match args.get("free_gb").and_then(Value::as_f64) {
        Some(n) if n.is_finite() => n,
        _ => return text_result("`free_gb` must be a number of GB.", true),
    };
    if free_gb == 0.0 {
        let had = waits.clear(session_id);
        return json_result(&json!({
            "status": if had { "cancelled" } else { "not_waiting" },
            "message": if had { "Your memory wait is cancelled." } else { "You had no memory wait." },
        }));
    }
    if !(MIN_MEMORY_WAIT_FREE_GB..=MAX_MEMORY_WAIT_FREE_GB).contains(&free_gb) {
        return text_result(
            &format!(
                "`free_gb` must be from {} to {}, or 0 to cancel.",
                fmt_gb_number(MIN_MEMORY_WAIT_FREE_GB),
                fmt_gb_number(MAX_MEMORY_WAIT_FREE_GB)
            ),
            true,
        );
    }
    let hours = match args.get("hours") {
        None => DEFAULT_MEMORY_WAIT_HOURS,
        Some(v) => match v.as_f64() {
            Some(n) if n.is_finite() && n > 0.0 && n <= MAX_MEMORY_WAIT_HOURS => n,
            _ => {
                return text_result(
                    &format!(
                        "`hours` must be more than 0 and at most {}.",
                        fmt_gb_number(MAX_MEMORY_WAIT_HOURS)
                    ),
                    true,
                );
            }
        },
    };
    let note = match args.get("note") {
        None => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                // JS `.slice(0, 500)` counts UTF-16 code units; chars matches for BMP text.
                let mut out = String::new();
                let mut units = 0usize;
                for c in trimmed.chars() {
                    let u = c.len_utf16();
                    if units + u > MAX_MEMORY_WAIT_NOTE_CHARS {
                        break;
                    }
                    out.push(c);
                    units += u;
                }
                Some(out)
            }
        }
        Some(_) => return text_result("`note` must be text.", true),
    };

    if let Some(mb) = free_mb {
        if (mb as f64) >= free_gb * 1024.0 {
            waits.clear(session_id);
            let now_gb = round1_gb(mb);
            return json_result(&json!({
                "status": "free_now",
                "free_now_gb": json_num(now_gb),
                "message": format!(
                    "{} GB is free already, at least the {} GB you asked for: go on now, no wait was set.",
                    fmt_gb_number(now_gb),
                    fmt_gb_number(free_gb)
                ),
            }));
        }
    }

    let expires_at = now_ms + (hours * 3_600_000.0).round() as i64;
    let wake_by = iso_utc_ms(expires_at);
    waits.set(MemoryWait {
        session_id: session_id.to_owned(),
        project_name: project_name.to_owned(),
        provider_id: provider_id.to_owned(),
        free_gb,
        note,
        since: now_ms,
        expires_at,
    });
    let mut obj = Map::new();
    obj.insert("status".into(), json!("waiting"));
    obj.insert("free_gb".into(), json_num(free_gb));
    let now_clause = if let Some(mb) = free_mb {
        let now_gb = round1_gb(mb);
        obj.insert("free_now_gb".into(), json_num(now_gb));
        format!(" ({} GB now)", fmt_gb_number(now_gb))
    } else {
        String::new()
    };
    obj.insert("wake_by".into(), json!(wake_by));
    obj.insert(
        "message".into(),
        json!(format!(
            "Waiting for {} GB free{now_clause}. End your turn now, and start no watcher or loop: \
             PPM frees this chat's process while it waits and sends you a message once the memory is free, or by {wake_by} at the latest.",
            fmt_gb_number(free_gb)
        )),
    );
    json_result(&Value::Object(obj))
}

/// Live `/api/sessions-mcp` handler for `memory_wait`.
pub async fn call_memory_wait_tool(
    s: Server,
    project: String,
    session: String,
    args: Value,
) -> Result<Value, api::Failure> {
    let sess_lookup = session.clone();
    let (canonical_session, provider_id) = api::db(s.clone(), move |db| {
        if let Some(tid) = db
            .query_row(
                "SELECT coalesce(thread_id, id) FROM codex_sessions WHERE id=?1 OR thread_id=?1",
                [&sess_lookup],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            return Ok((tid, "codex".to_owned()));
        }
        let is_ag: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM antigravity_sessions WHERE id=?1 OR acp_id=?1)",
                [&sess_lookup],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if is_ag {
            return Ok((sess_lookup, "antigravity".to_owned()));
        }
        let is_cursor: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM cursor_sessions WHERE id=?1 OR cli_id=?1)",
                [&sess_lookup],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if is_cursor {
            return Ok((sess_lookup, "cursor".to_owned()));
        }
        Ok((sess_lookup, "claude".to_owned()))
    })
    .await?;

    let free_mb = tokio::task::spawn_blocking(|| read_system_commit().map(|c| c.free_mb))
        .await
        .ok()
        .flatten();
    let now_ms = jiff::Timestamp::now().as_millisecond();
    Ok(eval_memory_wait(
        &s.memory_waits,
        &canonical_session,
        &project,
        &provider_id,
        &args,
        free_mb,
        now_ms,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_wakes_prioritizes_expired_and_spaces_free_wakes() {
        let now = 1_000_000;
        let waits = vec![
            MemoryWait {
                session_id: "older".into(),
                project_name: "p".into(),
                provider_id: "claude".into(),
                free_gb: 12.0,
                note: None,
                since: 100,
                expires_at: now + 600_000,
            },
            MemoryWait {
                session_id: "newer".into(),
                project_name: "p".into(),
                provider_id: "claude".into(),
                free_gb: 10.0,
                note: None,
                since: 200,
                expires_at: now + 600_000,
            },
            MemoryWait {
                session_id: "expired".into(),
                project_name: "p".into(),
                provider_id: "claude".into(),
                free_gb: 500.0,
                note: Some("nightly".into()),
                since: 50,
                expires_at: now - 1,
            },
        ];

        let first = pick_wakes(&waits, Some(15 * 1024), now, 0);
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].wait.session_id, "expired");
        assert_eq!(first[0].why, WakeWhy::Expired);
        assert_eq!(first[1].wait.session_id, "older");
        assert_eq!(first[1].why, WakeWhy::Free);

        // Within WAKE_SPACING_MS: only expired wakes, not free wakes
        let spaced = pick_wakes(&waits[..2], Some(15 * 1024), now + 60_000, now);
        assert!(spaced.is_empty());

        // After WAKE_SPACING_MS: wakes oldest ready
        let after = pick_wakes(&waits[..2], Some(15 * 1024), now + WAKE_SPACING_MS, now);
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].wait.session_id, "older");
    }

    #[test]
    fn eval_and_disk_persistence_match_ts() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryWaits::for_home(dir.path());
        let now = 1_700_000_000_000;

        // Invalid args
        assert_eq!(
            eval_memory_wait(&store, "s1", "p", "claude", &json!({}), Some(20_000), now)["content"][0]["text"],
            "`free_gb` must be a number of GB."
        );
        assert_eq!(
            eval_memory_wait(&store, "s1", "p", "claude", &json!({"free_gb": 0.5}), Some(20_000), now)["content"][0]["text"],
            "`free_gb` must be from 1 to 512, or 0 to cancel."
        );
        assert_eq!(
            eval_memory_wait(&store, "s1", "p", "claude", &json!({"free_gb": 10, "hours": 0}), Some(5_000), now)["content"][0]["text"],
            "`hours` must be more than 0 and at most 24."
        );
        assert_eq!(
            eval_memory_wait(&store, "s1", "p", "claude", &json!({"free_gb": 10, "note": 3}), Some(5_000), now)["content"][0]["text"],
            "`note` must be text."
        );

        // Already free
        let free = eval_memory_wait(&store, "s1", "p", "claude", &json!({"free_gb": 10}), Some(15 * 1024), now);
        let parsed_free: Value = serde_json::from_str(free["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(parsed_free["status"], "free_now");
        assert_eq!(parsed_free["free_now_gb"], 15);

        // Record wait & persist to disk
        let wait = eval_memory_wait(
            &store,
            "s1",
            "memproj",
            "claude",
            &json!({"free_gb": 500, "hours": 2, "note": "  run tests  "}),
            Some(8 * 1024),
            now,
        );
        let parsed_wait: Value = serde_json::from_str(wait["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(parsed_wait["status"], "waiting");
        assert_eq!(parsed_wait["free_gb"], 500);

        // Reload fresh instance from disk
        let reloaded = MemoryWaits::for_home(dir.path());
        let saved = reloaded.get("s1").unwrap();
        assert_eq!(saved.free_gb, 500.0);
        assert_eq!(saved.note.as_deref(), Some("run tests"));
        assert_eq!(saved.project_name, "memproj");

        // Cancel then not_waiting
        let c1 = eval_memory_wait(&reloaded, "s1", "memproj", "claude", &json!({"free_gb": 0}), Some(8 * 1024), now);
        assert_eq!(
            serde_json::from_str::<Value>(c1["content"][0]["text"].as_str().unwrap()).unwrap()["status"],
            "cancelled"
        );
        let c2 = eval_memory_wait(&reloaded, "s1", "memproj", "claude", &json!({"free_gb": 0}), Some(8 * 1024), now);
        assert_eq!(
            serde_json::from_str::<Value>(c2["content"][0]["text"].as_str().unwrap()).unwrap()["status"],
            "not_waiting"
        );
    }

    #[test]
    fn wake_messages_match_ts_word_for_word() {
        let wait = MemoryWait {
            session_id: "s1".into(),
            project_name: "p".into(),
            provider_id: "claude".into(),
            free_gb: 500.0,
            note: Some("nightly e2e".into()),
            since: 1,
            expires_at: 2,
        };
        let expired = memory_wake_message(&WakeDecision { wait: wait.clone(), why: WakeWhy::Expired }, Some(16 * 1024));
        assert!(expired.starts_with(
            "[PPM] Your memory wait ran out: you asked PPM (memory_wait) to wake you at 500 GB free, and it did not get there before the deadline (16.0 GB free now)."
        ));
        assert!(expired.ends_with("\nYour note: nightly e2e"));

        let free = memory_wake_message(&WakeDecision { wait, why: WakeWhy::Free }, Some(512 * 1024));
        assert!(free.starts_with(
            "[PPM] Memory is back: you asked PPM (memory_wait) to wake you at 500 GB free (512.0 GB free now)."
        ));
        assert!(free.ends_with("\nYour note: nightly e2e"));
    }
}
