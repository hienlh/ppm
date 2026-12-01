use crate::Server;
use axum::{
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    routing::any,
    Router,
};

const INVALID_PAGE_CSP: &str = "sandbox; default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'";

async fn invalid_page() -> Response {
    (
        StatusCode::NOT_FOUND,
        [
            ("content-security-policy", INVALID_PAGE_CSP),
            ("cache-control", "no-store"),
            ("referrer-policy", "no-referrer"),
            ("x-robots-tag", "noindex, nofollow"),
            ("x-content-type-options", "nosniff"),
        ],
        Html(include_str!("invalid.html")),
    )
        .into_response()
}

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/s", any(invalid_page))
        .route("/s/", any(invalid_page))
        .route("/s/{*path}", any(invalid_page))
}
