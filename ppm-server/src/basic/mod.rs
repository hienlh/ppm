//! The basic P1-P7 routes that were 501 or 405 in `docs/p1-p7-route-coverage.md`.
//! Each submodule owns one family and is paired with a contract suite in `tests/contracts/basic-*.mjs`.
use crate::api::{bad, Failure};
use axum::{body::Bytes, http::StatusCode};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};

pub mod appearance;
pub mod approvals;
pub mod chat_fork;
pub mod chat_misc;
pub mod chat_reads;
pub mod chat_search;
pub mod chat_send;
pub mod chat_status;
pub mod cors;
pub mod design_skill;
pub mod file_changes;
pub mod json_error;
pub mod mcp_auth;
pub mod jsonl_parse;
pub(crate) mod peer_message;
mod process_details_darwin;
pub mod projects;
pub mod schema;
pub mod sessions;
pub mod settings_access;
pub(crate) mod thinking_block;
pub mod settings_ai;
pub mod settings_config;
pub mod settings_mcp;
pub mod settings_store;
pub mod subagent_merge;
mod subagent_stream;
pub mod system_info;
pub mod protected_pids;
pub mod system_procs;
pub mod tags;
pub mod theme_import;
pub mod turns;
mod turns_codex;
pub mod turn_usage;
pub mod usage_contributing;

pub fn routes() -> axum::Router<crate::Server> {
    axum::Router::new()
        .merge(projects::routes())
        .merge(tags::routes())
        .merge(sessions::routes())
        .merge(chat_fork::routes())
        .merge(chat_misc::routes())
        .merge(chat_reads::routes())
        .merge(chat_search::routes())
        .merge(chat_send::routes())
        .merge(chat_status::routes())
        .merge(file_changes::routes())
        .merge(approvals::routes())
        .merge(turn_usage::routes())
        .merge(usage_contributing::routes())
        .merge(appearance::routes())
        .merge(settings_access::routes())
        .merge(settings_ai::routes())
        .merge(settings_mcp::routes())
        .merge(settings_config::routes())
        .merge(crate::storage_retention::routes())
        .merge(mcp_auth::routes())
        .merge(system_info::routes())
        .merge(system_procs::routes())
        .merge(turns::routes())
}

/// What Hono's `c.req.json()` gives: any body parses, the content type is not looked at, a failure is a 400
/// carrying Bun's own wording (`JSON Parse error: …`).
pub(crate) fn json_body(bytes: &Bytes) -> Result<Value, Failure> {
    serde_json::from_slice(bytes).map_err(|_| bad(json_error::message(&String::from_utf8_lossy(bytes))))
}

/// A query string as Hono reads it: the first value of a repeated key wins (axum's `Query<HashMap>` keeps the last).
pub(crate) fn query_first(raw: Option<&str>) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    for (key, value) in url::form_urlencoded::parse(raw.unwrap_or("").as_bytes()) {
        map.entry(key.into_owned()).or_insert_with(|| value.into_owned());
    }
    map
}

pub(crate) fn not_found(message: impl Into<String>) -> Failure {
    Failure(StatusCode::NOT_FOUND, message.into())
}

/// Node's `path.resolve`: absolute against the working directory, with `.` and `..` folded away.
///
/// The drive (`C:`) and the root are kept: built from `/` and the normal parts only, a Windows path lost its drive,
/// so a project on D: read from a server started on C: pointed at the wrong drive (`\work\proj`), and so did a
/// project path changed in Settings. `..` never climbs above the root, as in Node.
pub(crate) fn resolve(p: &str) -> PathBuf {
    let base = if Path::new(p).is_absolute() {
        PathBuf::new()
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
    };
    fold_dots(&base.join(p), cfg!(windows))
}

/// `abs` without `.` and `..`. A Windows path goes by its text, which keeps its drive or share: `C:\App` once became `/App` here.
fn fold_dots(abs: &Path, windows: bool) -> PathBuf {
    if windows {
        return crate::project_key::resolve(&abs.to_string_lossy(), true).into();
    }
    let mut out = PathBuf::from("/");
    for part in abs.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(x) => out.push(x),
            _ => (),
        }
    }
    if out.as_os_str().is_empty() {
        out.push("/");
    }
    out
}

/// The reference's `parseInt(text, 10)`: leading blanks, an optional sign, then digits; anything else is NaN (None).
pub(crate) fn parse_int_prefix(text: &str) -> Option<i64> {
    let t = text.trim_start();
    let (sign, digits) = match t.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, t.strip_prefix('+').unwrap_or(t)),
    };
    let end = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
    digits[..end].parse::<i64>().ok().map(|n| n * sign)
}

/// A JSON value as the reference's SQLite driver would bind it; objects and arrays are refused.
pub(crate) fn sql_value(v: &Value) -> Result<rusqlite::types::Value, Failure> {
    use rusqlite::types::Value as V;
    Ok(match v {
        Value::Null => V::Null,
        Value::Bool(b) => V::Integer(*b as i64),
        Value::Number(n) => n.as_i64().map(V::Integer).unwrap_or_else(|| V::Real(n.as_f64().unwrap_or_default())),
        Value::String(t) => V::Text(t.clone()),
        _ => return Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, "Binding expected string, TypedArray, boolean, number, bigint or null".into())),
    })
}

/// `sessions:list_changed` on `/ws/global`: a project's chat list changed (a rename says which chat).
pub(crate) fn announce_list(s: &crate::Server, project: &str, renamed: Option<Value>) {
    let mut event = serde_json::json!({"type":"sessions:list_changed","projectName":project});
    if let Some(r) = renamed {
        event["renamed"] = r;
    }
    let _ = s.events.send(event.to_string());
}

/// Where a Claude chat's conversation file would be, or None for an id that cannot name one.
pub(crate) fn transcript_of(project_path: &str, id: &str) -> Option<PathBuf> {
    crate::chat::history::transcript_path(project_path, id).ok()
}

#[cfg(test)]
mod resolve_tests {
    use super::resolve;
    use std::path::PathBuf;

    /// `.` and `..` fold away and never climb above the root.
    #[test]
    fn resolve_folds_dots_and_stops_at_the_root() {
        if cfg!(windows) {
            assert_eq!(resolve(r"C:\a\b\..\c\.\d"), PathBuf::from(r"C:\a\c\d"));
            assert_eq!(resolve(r"C:\..\..\x"), PathBuf::from(r"C:\x"));
        } else {
            assert_eq!(resolve("/a/b/../c/./d"), PathBuf::from("/a/c/d"));
            assert_eq!(resolve("/../../x"), PathBuf::from("/x"));
            assert_eq!(resolve("/"), PathBuf::from("/"));
        }
    }

    /// Windows: the drive is kept, a path on another drive stays on it, and a drive-rooted path (`\x`) takes the
    /// working directory's drive, as Node's `path.resolve` does.
    #[cfg(windows)]
    #[test]
    fn resolve_keeps_the_drive_on_windows() {
        assert_eq!(resolve(r"D:\work\proj"), PathBuf::from(r"D:\work\proj"));
        assert_eq!(resolve(r"D:\work\proj\..\other"), PathBuf::from(r"D:\work\other"));
        let cwd = std::env::current_dir().unwrap();
        let drive = cwd.components().next().unwrap().as_os_str().to_owned();
        let mut want = PathBuf::from(&drive);
        want.push(r"\Users\bob");
        assert_eq!(resolve(r"\Users\bob"), want);
        assert_eq!(resolve("rel"), cwd.join("rel"));
    }
}

#[cfg(test)]
mod fold_dots_tests {
    use super::*;

    #[test]
    fn a_windows_path_keeps_its_drive_or_share() {
        for (path, want) in [
            (r"C:\App", r"C:\App"),
            ("C:/App/", r"C:\App"),
            (r"D:\Work\.\x\..\App", r"D:\Work\App"),
            (r"C:\", r"C:\"),
            (r"C:\..", r"C:\"),
            (r"C:\..\..\App", r"C:\App"),
            (r"\\nas\share\App\..\Other", r"\\nas\share\Other"),
            (r"\\nas\share\..", r"\\nas\share\"),
            (r"\\?\C:\App", r"\\?\C:\App"),
        ] {
            assert_eq!(fold_dots(Path::new(path), true), Path::new(want), "{path}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_unix_path_resolves_as_before() {
        for (path, want) in [("/a/./b/../c/", "/a/c"), ("/..", "/"), ("/", "/"), (r"/a\b", r"/a\b")] {
            assert_eq!(resolve(path), Path::new(want), "{path}");
        }
        assert_eq!(resolve("x/../y"), std::env::current_dir().unwrap().join("y"));
    }
}
