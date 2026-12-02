//! The reference's `corsHeaders`: a preflight is answered at once (204), and every other answer carries
//! `Access-Control-Allow-Origin: *` unless a route set its own.
use axum::{
    extract::Request,
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};

const ALLOW_METHODS: &str = "GET,HEAD,PUT,POST,DELETE,PATCH";

/// `/s` and everything under it: the design share pages, which the reference mounts ahead of its CORS layer.
fn is_share_page(path: &str) -> bool {
    path == "/s" || path.starts_with("/s/")
}

pub async fn headers(req: Request, next: Next) -> Response {
    if is_share_page(req.uri().path()) {
        let mut res = next.run(req).await;
        // Axum's MethodRouter attaches `Allow` even on custom fallbacks; Hono only sends `Allow` on 405.
        if res.status() != StatusCode::METHOD_NOT_ALLOWED {
            res.headers_mut().remove(header::ALLOW);
        }
        return res;
    }
    if req.method() == Method::OPTIONS {
        let mut out = HeaderMap::new();
        out.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
        out.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static(ALLOW_METHODS));
        if let Some(requested) = req.headers().get(header::ACCESS_CONTROL_REQUEST_HEADERS).and_then(|v| v.to_str().ok()).filter(|v| !v.is_empty()) {
            // `split(/\s*,\s*/).join(",")`: the list without the spaces around its commas.
            let list = requested.split(',').map(str::trim).collect::<Vec<_>>().join(",");
            if let Ok(v) = HeaderValue::from_str(&list) {
                out.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, v);
            }
            out.append(header::VARY, HeaderValue::from_static("Access-Control-Request-Headers"));
        }
        return (StatusCode::NO_CONTENT, out).into_response();
    }
    let null_origin = req.uri().path() == "/api/design-preview/content"
        || req.uri().path().starts_with("/api/design-preview/content/");
    let mut res = next.run(req).await;
    if res.status() != StatusCode::METHOD_NOT_ALLOWED {
        res.headers_mut().remove(header::ALLOW);
    }
    if !res.headers().contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN) {
        res.headers_mut().insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static(if null_origin { "null" } else { "*" }),
        );
    }
    res
}
