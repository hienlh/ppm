//! The basic P1-P7 routes that were 501 or 405 in `docs/p1-p7-route-coverage.md`.
//! Each submodule owns one family and is paired with a contract suite in `tests/contracts/basic-*.mjs`.
use crate::api::{bad, Failure};
use axum::{body::Bytes, http::StatusCode};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};

pub mod projects;

pub fn routes() -> axum::Router<crate::Server> {
    axum::Router::new().merge(projects::routes())
}

/// What Hono's `c.req.json()` gives: any body parses, the content type is not looked at, a failure is a 400.
pub(crate) fn json_body(bytes: &Bytes) -> Result<Value, Failure> {
    serde_json::from_slice(bytes).map_err(|e| bad(e.to_string()))
}

pub(crate) fn not_found(message: impl Into<String>) -> Failure {
    Failure(StatusCode::NOT_FOUND, message.into())
}

/// Node's `path.resolve`: absolute against the working directory, with `.` and `..` folded away.
pub(crate) fn resolve(p: &str) -> PathBuf {
    let base = if Path::new(p).is_absolute() {
        PathBuf::new()
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
    };
    let mut out = PathBuf::from("/");
    for part in base.join(p).components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(x) => out.push(x),
            _ => (),
        }
    }
    out
}
