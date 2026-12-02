use super::links::{self, Pin};
use crate::{
    api::Failure,
    files::{self, project::Project},
    Server,
};
use axum::{
    extract::{Path, Request, State},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use std::{
    io::Read,
    path::{Path as FsPath, PathBuf},
};

fn denied() -> Failure {
    Failure(StatusCode::FORBIDDEN, "Access denied".into())
}
fn gone() -> Failure {
    Failure(StatusCode::NOT_FOUND, "File not found".into())
}

fn location<'a>(pin: &Pin, asset: &'a str) -> Result<(PathBuf, &'a str), Failure> {
    if asset.contains(['\\', ':', '\0'])
        || asset.split('/').any(|p| p.is_empty() || p.starts_with('.'))
        || !files::preview::allowed(FsPath::new(asset))
    {
        return Err(denied());
    }
    if asset == "tokens.css" {
        return Ok((pin.designs.clone(), asset));
    }
    if let Some(tail) = asset.strip_prefix("systems/") {
        let (system, rest) = tail.split_once('/').ok_or_else(denied)?;
        if system != pin.system {
            return Err(denied());
        }
        let base = if system == "default" {
            pin.designs.clone()
        } else {
            pin.designs.join("systems").join(system)
        };
        if rest == "tokens.css" {
            return Ok((base, rest));
        }
        let rel = rest.strip_prefix("kit/").ok_or_else(denied)?;
        let kit = base.join("kit");
        if system == "default"
            && ["index.html", "design.json"]
                .iter()
                .any(|s| kit.join(s).symlink_metadata().is_ok())
        {
            return Err(denied());
        }
        return Ok((kit, rel));
    }
    Ok((
        pin.files.clone(),
        asset
            .strip_prefix(&format!("{}/", pin.slug))
            .ok_or_else(denied)?,
    ))
}

async fn serve(
    s: Server,
    pin: Pin,
    token: &str,
    asset: &str,
    req: Request,
) -> Result<Response, Failure> {
    let (base, rel) = location(&pin, asset)?;
    let root = Project::open(base.clone(), &s.home, rel, s.protected)?.confined();
    let file = root.file(rel).map_err(|e| {
        if e.0 == StatusCode::FORBIDDEN {
            denied()
        } else {
            gone()
        }
    })?;
    let real = crate::platform::fd_real_path(&file).map_err(|_| gone())?;
    let base_dir = root.directory("").map_err(|_| denied())?;
    let base_real = crate::platform::fd_real_path(&base_dir).map_err(|_| denied())?;
    let relative = real.strip_prefix(&base_real).map_err(|_| denied())?;
    if !files::preview::allowed(relative) {
        return Err(denied());
    }
    let host = req
        .headers()
        .get("host")
        .and_then(|v| v.to_str().ok())
        .filter(|h| {
            regex::Regex::new(r"(?i)^(?:[a-z0-9.-]+|\[[a-f0-9:]+\])(?::\d{1,5})?$")
                .unwrap()
                .is_match(h)
        })
        .unwrap_or("localhost");
    let policy = crate::design_preview::policy(&format!("{host}/s/{token}/f/"), false);
    let html = relative
        .extension()
        .is_some_and(|v| v.eq_ignore_ascii_case("htm") || v.eq_ignore_ascii_case("html"));
    let mut result = if html
        || relative
            .extension()
            .is_some_and(|v| v.eq_ignore_ascii_case("css"))
    {
        let bytes = tokio::task::spawn_blocking(move || {
            let mut b = Vec::new();
            file.take(64 * 1024 * 1024 + 1)
                .read_to_end(&mut b)
                .map(|_| b)
        })
        .await
        .map_err(|_| gone())?
        .map_err(|_| gone())?;
        if bytes.len() > 64 * 1024 * 1024 {
            return Err(Failure(
                StatusCode::PAYLOAD_TOO_LARGE,
                "File too large to preview".into(),
            ));
        }
        if html {
            use sha2::{Digest, Sha256};
            let text =
                String::from_utf8_lossy(bytes.strip_prefix(&[239, 187, 191]).unwrap_or(&bytes));
            let gen = format!("{:x}", Sha256::digest(text.as_bytes()));
            let query =
                axum::extract::Query::<std::collections::HashMap<String, String>>::try_from_uri(
                    req.uri(),
                )
                .ok();
            let nonce = query
                .as_ref()
                .and_then(|q| q.get("n"))
                .filter(|n| {
                    (16..=64).contains(&n.len())
                        && n.bytes()
                            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
                })
                .map_or("", String::as_str);
            let file = asset
                .strip_prefix(&format!("{}/", pin.slug))
                .map(str::to_owned)
                .unwrap_or_else(|| format!("../{asset}"));
            let (body, _) = crate::design_preview::canvas::render(
                &text,
                std::str::from_utf8(&bytes).is_ok(),
                nonce,
                &gen[..16],
                &file,
                None,
            );
            ([("content-type", "text/html; charset=utf-8")], body).into_response()
        } else {
            ([("content-type", "text/css; charset=utf-8")], bytes).into_response()
        }
    } else {
        files::raw_response(file, real.to_str().ok_or_else(denied)?, false, req).await?
    };
    result.headers_mut().insert(
        "content-security-policy",
        HeaderValue::from_str(&policy).map_err(|_| denied())?,
    );
    result.headers_mut().insert(
        "access-control-allow-origin",
        HeaderValue::from_static("null"),
    );
    Ok(result)
}
pub(super) async fn get(
    State(s): State<Server>,
    Path((code, path)): Path<(String, String)>,
    req: Request,
) -> Response {
    if let Some(r) = super::read_limit(&s, super::limits::Read::Assets, req.headers()) {
        return r;
    }
    let mut result = match links::resolve(s.clone(), code.clone()).await {
        Some(pin) => serve(s, pin.pin, &code, &path, req)
            .await
            .unwrap_or_else(IntoResponse::into_response),
        None if path.to_ascii_lowercase().ends_with(".html")
            || path.to_ascii_lowercase().ends_with(".htm") =>
        {
            super::invalid_page().await
        }
        None => {
            Failure(StatusCode::NOT_FOUND, "This link is no longer valid".into()).into_response()
        }
    };
    for (k, v) in [
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-robots-tag", "noindex, nofollow"),
        ("x-content-type-options", "nosniff"),
    ] {
        result.headers_mut().insert(k, HeaderValue::from_static(v));
    }
    result
}
