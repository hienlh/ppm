pub(crate) mod address;
mod assets;
mod info;
pub(crate) mod limits;
pub(crate) mod links;
pub(crate) mod restore;
pub(crate) mod snapshots;
use crate::Server;
use axum::{
    extract::{Path, Request, State},
    http::StatusCode,
    middleware::Next,
    response::{Html, IntoResponse, Response},
    routing::any,
    Router,
};

const INVALID_PAGE_CSP: &str = "sandbox; default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'";

pub(crate) async fn invalid_page() -> Response {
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

const GUEST_PAGE_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'self'; frame-src 'self'; worker-src 'none'; manifest-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'; object-src 'none'";

async fn page(
    State(state): State<Server>,
    Path(code): Path<String>,
    headers: axum::http::HeaderMap,
) -> Response {
    if let Some(r) = read_limit(&state, limits::Read::Api, &headers) {
        return r;
    }
    if links::resolve(state, code).await.is_none() {
        return invalid_page().await;
    }
    use tokio::io::AsyncReadExt;
    const LIMIT: u64 = 1024 * 1024;
    let mut html = Vec::new();
    let loaded = async {
        let f = tokio::fs::File::open("dist/web/design-share-page/index.html").await?;
        let meta = f.metadata().await?;
        if !meta.is_file() || meta.len() > LIMIT {
            return Ok(false);
        }
        f.take(LIMIT + 1).read_to_end(&mut html).await?;
        Ok::<_, std::io::Error>(html.len() as u64 <= LIMIT)
    }
    .await;
    let mut response = if matches!(loaded, Ok(true)) {
        (
            [
                ("content-type", "text/html; charset=utf-8"),
                ("content-security-policy", GUEST_PAGE_CSP),
            ],
            html,
        )
            .into_response()
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            [("content-type", "text/plain; charset=UTF-8")],
            "The review page is not built on this server. Run: bun run build:web",
        )
            .into_response()
    };
    for (key, value) in [
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-robots-tag", "noindex, nofollow"),
        ("x-content-type-options", "nosniff"),
    ] {
        response.headers_mut().insert(key, value.parse().unwrap());
    }
    response
}

pub(crate) async fn protect_shell(req: Request, next: Next) -> Response {
    let decoded = percent_encoding::percent_decode_str(req.uri().path()).decode_utf8_lossy();
    let first = std::path::Path::new(decoded.as_ref())
        .components()
        .find_map(|part| match part {
            std::path::Component::Normal(value) => Some(value),
            _ => None,
        });
    if first.is_some_and(|part| part.eq_ignore_ascii_case("design-share-page")) {
        return (
            StatusCode::NOT_FOUND,
            [("content-type", "text/plain; charset=UTF-8")],
            "Not found",
        )
            .into_response();
    }
    next.run(req).await
}

pub fn routes() -> Router<Server> {
    let guest = Router::new()
        .route("/{code}", axum::routing::get(page).fallback(invalid_page))
        .route("/{code}/info", axum::routing::get(info::get))
        .route("/{code}/f/{*asset}", axum::routing::get(assets::get))
        .merge(crate::design_comments::guest::routes())
        .route("/", any(invalid_page))
        .fallback(invalid_page);
    Router::new()
        .nest("/s", guest)
        .route("/s/", any(invalid_page))
}

fn read_limit(
    state: &Server,
    budget: limits::Read,
    headers: &axum::http::HeaderMap,
) -> Option<Response> {
    let wait = state
        .share_limits
        .take_read(budget, &limits::client_key(headers));
    if wait == 0 {
        return None;
    }
    let mut r = crate::api::Failure(
        StatusCode::TOO_MANY_REQUESTS,
        "Too many requests; wait a moment and try again".into(),
    )
    .into_response();
    for (k, v) in [
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-robots-tag", "noindex, nofollow"),
        ("x-content-type-options", "nosniff"),
    ] {
        r.headers_mut().insert(k, v.parse().unwrap());
    }
    r.headers_mut()
        .insert("retry-after", limits::retry_after(wait).parse().unwrap());
    Some(r)
}
