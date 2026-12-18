pub(crate) mod address;
mod assets;
mod info;
pub(crate) mod limits;
pub(crate) mod links;
pub(crate) mod restore;
pub(crate) mod snapshots;
pub(crate) mod tools;
#[cfg(test)]
mod tools_tests;
use crate::Server;
use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderValue, Method, StatusCode},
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

pub(crate) async fn invalid_page_for(method: Method) -> Response {
    let mut res = invalid_page().await;
    if method == Method::HEAD {
        let len = include_str!("invalid.html").len();
        res.headers_mut()
            .insert(header::CONTENT_LENGTH, HeaderValue::from(len));
        *res.body_mut() = Body::empty();
    }
    res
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
    let page_file = state.web_dist.join("design-share-page/index.html");
    if links::resolve(state, code).await.is_none() {
        return invalid_page().await;
    }
    use tokio::io::AsyncReadExt;
    const LIMIT: u64 = 1024 * 1024;
    let mut html = Vec::new();
    let loaded = async {
        let f = tokio::fs::File::open(&page_file).await?;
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

pub fn routes() -> Router<Server> {
    let guest = Router::new()
        .route("/{code}", axum::routing::get(page).fallback(invalid_page_for))
        .route("/{code}/info", axum::routing::get(info::get).fallback(invalid_page_for))
        .route("/{code}/f/{*asset}", axum::routing::get(assets::get).fallback(invalid_page_for))
        .merge(crate::design_comments::guest::routes())
        .route("/", any(invalid_page_for))
        .fallback(invalid_page_for)
        .method_not_allowed_fallback(invalid_page_for);
    Router::new()
        .nest("/s", guest)
        .route("/s/", any(invalid_page_for))
}

fn read_limit(
    state: &Server,
    budget: limits::Read,
    headers: &axum::http::HeaderMap,
) -> Option<Response> {
    let hosts = address::cached_forwarded_hosts(state);
    let wait = state
        .share_limits
        .take_read(budget, &limits::client_key(headers, &hosts));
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
