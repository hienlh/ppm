pub(crate) mod browser;
pub(crate) mod capture;
#[cfg(test)]
mod variants_tests;
pub(crate) use capture::mcp_call;

use crate::Server;
use axum::{
    body::Body,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::Value;
use std::sync::Arc;
use tokio::{io::AsyncReadExt, sync::Mutex};

/// Serializes server-side headless screenshot captures (one browser at a time).
#[derive(Clone, Default)]
pub(crate) struct CaptureGate(pub(crate) Arc<Mutex<()>>);

pub async fn content(State(state): State<Server>, Path(name): Path<String>) -> Response {
    let Some(id) = name.strip_suffix(".png").filter(|id| {
        id.len() == 32
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) else {
        return missing();
    };
    let dir = state.home.join("design-shots");
    let Some(meta) = tokio::fs::read(dir.join(format!("{id}.json")))
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    else {
        return missing();
    };
    if meta["id"].as_str() != Some(id)
        || meta["createdAt"]
            .as_str()
            .and_then(|s| s.parse::<jiff::Timestamp>().ok())
            .is_some_and(|at| {
                jiff::Timestamp::now().as_millisecond() - at.as_millisecond() > 604_800_000
            })
    {
        return missing();
    }
    let Ok(file) = tokio::fs::File::open(dir.join(name)).await else {
        return missing();
    };
    let Ok(info) = file.metadata().await else {
        return missing();
    };
    if !info.is_file() {
        return missing();
    }
    let stream = futures_util::stream::try_unfold(file, |mut file| async move {
        let mut bytes = vec![0; 64 * 1024];
        let count = file.read(&mut bytes).await?;
        bytes.truncate(count);
        Ok::<_, std::io::Error>((count > 0).then_some((bytes, file)))
    });
    Response::builder()
        .header("content-type", "image/png")
        .header("content-length", info.len())
        .header("cache-control", "private, max-age=3600")
        .header("x-content-type-options", "nosniff")
        .header("referrer-policy", "no-referrer")
        .header("content-security-policy", "default-src 'none'")
        .body(Body::from_stream(stream))
        .unwrap()
}

fn missing() -> Response {
    (
        StatusCode::NOT_FOUND,
        [("content-type", "text/plain; charset=UTF-8")],
        "Not found",
    )
        .into_response()
}
