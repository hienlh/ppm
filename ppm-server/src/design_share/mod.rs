mod assets;
pub(crate) mod links;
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
    let guest = Router::new()
        .route("/{code}/f/{*asset}", axum::routing::get(assets::get))
        .route("/", any(invalid_page))
        .fallback(invalid_page);
    Router::new()
        .nest("/s", guest)
        .route("/s/", any(invalid_page))
}
