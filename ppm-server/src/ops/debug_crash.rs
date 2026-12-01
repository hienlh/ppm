//! `GET /api/debug/crash`: opt-in crash route behind auth (`src/server/routes/debug-crash.ts`).
//! Enabled only when `PPM_DEBUG_CRASH_ROUTE` is `1` or `true` (case-insensitive, trimmed).
use crate::Server;
use axum::{
    extract::OriginalUri,
    http::{header, HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use std::time::Duration;

pub fn is_enabled_value(raw: Option<&str>) -> bool {
    matches!(
        raw.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true")
    )
}

pub fn is_enabled() -> bool {
    is_enabled_value(std::env::var("PPM_DEBUG_CRASH_ROUTE").ok().as_deref())
}

async fn unmatched(
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    if method == Method::GET {
        return crate::app_shell(uri, headers).await;
    }
    (StatusCode::NOT_FOUND, "404 Not Found").into_response()
}

pub fn routes() -> Router<Server> {
    let debug = Router::new()
        .route("/crash", get(crash))
        .fallback(unmatched)
        .method_not_allowed_fallback(unmatched);
    Router::new().nest("/api/debug", debug)
}

async fn crash(OriginalUri(uri): OriginalUri, headers: HeaderMap) -> Response {
    if !is_enabled() {
        return crate::app_shell(uri, headers).await;
    }
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(25)).await;
        std::process::exit(1);
    });
    (
        StatusCode::ACCEPTED,
        [(header::CONTENT_TYPE, "text/plain; charset=UTF-8")],
        "exiting",
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_flag_parsing_matches_ts() {
        assert!(is_enabled_value(Some("1")));
        assert!(is_enabled_value(Some("true")));
        assert!(is_enabled_value(Some(" TRUE ")));
        assert!(is_enabled_value(Some("  1\n")));
        assert!(!is_enabled_value(None));
        assert!(!is_enabled_value(Some("")));
        assert!(!is_enabled_value(Some("0")));
        assert!(!is_enabled_value(Some("false")));
        assert!(!is_enabled_value(Some("yes")));
    }
}
