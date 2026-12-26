pub(crate) mod open;
pub(crate) mod retention;
mod smooth;
pub(crate) mod stage;
use crate::Server;
use axum::{
    extract::{Path, Query, Request, State},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use serde::Deserialize;
use std::{
    collections::HashMap,
    fs::File,
    io::Read,
    path::PathBuf,
};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/card-files/{id}", get(bytes))
        .route("/api/card-files/{id}/info", get(info))
        .route("/api/card-files/{id}/open", post(open_route))
}

pub fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Deserialize, serde::Serialize)]
pub(crate) struct Metadata {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) mime: String,
    pub(crate) kind: String,
    pub(crate) size: u64,
    pub(crate) sha256: String,
    #[serde(rename = "createdAt", skip_serializing)]
    pub(crate) created_at: String,
}

pub(crate) fn regular(path: PathBuf) -> Option<File> {
    let f = crate::platform::open_regular_nofollow(&path).ok()?;
    f.metadata().ok()?.is_file().then_some(f)
}

pub(crate) fn stored(dir: &std::path::Path, id: &str) -> Option<(Metadata, File)> {
    if !valid_id(id) {
        return None;
    }
    let meta: Metadata =
        serde_json::from_reader(regular(dir.join(format!("{id}.json")))?.take(1024 * 1024)).ok()?;
    if meta.id != id {
        return None;
    }
    Some((meta, regular(dir.join(format!("{id}.bin")))?))
}

async fn info(State(s): State<Server>, Path(id): Path<String>) -> Response {
    let dir = s.home.join("card-files");
    let result = tokio::task::spawn_blocking(move || {
        let (meta, file) = stored(&dir, &id)?;
        let state = smooth::state(&dir, &meta);
        Some((dir, meta, file, state))
    })
    .await;
    let Ok(Some((dir, meta, file, state))) = result else {
        return (StatusCode::NOT_FOUND,axum::Json(serde_json::json!({"ok":false,"error":"This file is no longer kept (files stay 30 days)"}))).into_response();
    };
    if state == "pending" {
        smooth::start(dir, meta.id.clone(), file);
    }
    crate::api::ok(serde_json::json!({"file":meta,"createdAt":meta.created_at,"smooth":state}))
        .into_response()
}

/// What Read opens in an ordinary editor tab (`open.rs`): the file itself while it is still there and the editor may read
/// it, else PPM's copy placed in the uploads folder. Behind the header token like `/info`.
async fn open_route(State(s): State<Server>, Path(id): Path<String>) -> Response {
    let gone = || {
        (StatusCode::NOT_FOUND, axum::Json(serde_json::json!({"ok":false,"error":"This file is no longer kept (files stay 30 days)"})))
            .into_response()
    };
    let failed = || {
        (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(serde_json::json!({"ok":false,"error":"This file could not be opened"})))
            .into_response()
    };
    if !valid_id(&id) {
        return gone();
    }
    let projects = crate::api::db(s.clone(), |db| {
        let mut q = db.prepare("SELECT name,path FROM projects")?;
        let rows = q
            .query_map([], |r| Ok(crate::assistant::project_scope::Listed { name: r.get(0)?, path: r.get(1)? }))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
    .await;
    let Ok(projects) = projects else { return failed() };
    let (home, guard) = (s.home.clone(), s.protected.clone());
    let opened = tokio::task::spawn_blocking(move || {
        let file = open::stored_record(&home, &id)?;
        let user_home = crate::platform::user_home_dir().unwrap_or_default();
        let env = open::OpenEnv { home: &home, user_home: &user_home, guard: Some(guard), projects };
        Some(open::open_target(&env, &file))
    })
    .await;
    match opened {
        Ok(None) => gone(),
        Ok(Some(Ok(target))) => {
            crate::api::ok(serde_json::json!({"filePath":target.file_path,"projectName":target.project_name})).into_response()
        }
        _ => failed(),
    }
}

fn disposition(name: &str, attachment: bool) -> String {
    let ascii: String = name
        .encode_utf16()
        .map(|c| match c {
            32..=126 if c != 34 && c != 92 => c as u8 as char,
            _ => '_',
        })
        .collect();
    let encoded: String = name
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    format!(
        "{}; filename=\"{ascii}\"; filename*=UTF-8''{encoded}",
        if attachment { "attachment" } else { "inline" }
    )
}

/// The types a card shows inline (`<img>`, `<video>`, `<audio>`, the PDF viewer), as `sniff_card_file` names
/// them; everything else is served as an `application/octet-stream` attachment.
const PREVIEW_MIME_TYPES: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "video/mp4",
    "video/webm",
    "video/quicktime",
    "application/pdf",
    "audio/wav",
    "audio/mpeg",
    "audio/ogg",
    "audio/mp4",
    "audio/flac",
];

async fn bytes(
    State(s): State<Server>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    mut req: Request,
) -> Response {
    let missing = || (StatusCode::NOT_FOUND, "Not found").into_response();
    if !valid_id(&id) {
        return missing();
    }
    let dir = s.home.join("card-files");
    let smooth = q.get("variant").is_some_and(|v| v == "smooth");
    let data = tokio::task::spawn_blocking(move || {
        let (meta, original) = stored(&dir, &id)?;
        let file = if smooth {
            if meta.kind != "video" {
                return None;
            }
            regular(dir.join(format!("{id}.smooth.mp4")))?
        } else {
            original
        };
        Some((meta, file))
    })
    .await;
    let Ok(Some((meta, file))) = data else {
        return missing();
    };
    // Pictures, videos, PDFs and (ppm/187) audio play inline; anything else is a download.
    let allowed = PREVIEW_MIME_TYPES.contains(&meta.mime.as_str());
    let mime = if smooth {
        "video/mp4"
    } else if allowed {
        &meta.mime
    } else {
        "application/octet-stream"
    };
    let name = if smooth {
        format!(
            "{} (smooth).mp4",
            meta.name
                .rsplit_once('.')
                .filter(|(_, ext)| !ext.is_empty())
                .map_or(meta.name.as_str(), |(base, _)| base)
        )
    } else {
        meta.name
    };
    let cd = disposition(
        &name,
        !smooth && (!allowed || q.get("download").is_some_and(|v| v == "1")),
    );
    let Ok(serve_path) = crate::platform::fd_access_path(&file) else {
        return missing();
    };
    let mut service = tower_http::services::ServeFile::new_with_mime(
        serve_path,
        &mime.parse().unwrap(),
    );
    if let Some(range) = req.headers().get("range") {
        let spec = range
            .to_str()
            .ok()
            .and_then(|v| v.trim().strip_prefix("bytes="))
            .and_then(|v| v.split_once('-'));
        match spec {
            Some((a, b))
                if (!a.is_empty() || !b.is_empty())
                    && a.bytes().chain(b.bytes()).all(|v| v.is_ascii_digit()) =>
            {
                let size = file.metadata().map(|m| m.len()).unwrap_or(0);
                let number = |s: &str| s.parse::<u64>().unwrap_or(u64::MAX);
                let start = if a.is_empty() {
                    size.saturating_sub(number(b))
                } else {
                    number(a)
                };
                let end = if a.is_empty() || b.is_empty() {
                    size.saturating_sub(1)
                } else {
                    number(b).min(size.saturating_sub(1))
                };
                let value = if start >= size || start > end {
                    format!("bytes={size}-")
                } else {
                    format!("bytes={start}-{end}")
                };
                req.headers_mut().insert("range", value.parse().unwrap());
            }
            _ => {
                req.headers_mut().remove("range");
            }
        }
    }
    let Ok(response) = service.try_call(req).await else {
        return missing();
    };
    let mut response = response.into_response();
    for (key, value) in [
        ("content-disposition", cd.as_str()),
        ("cache-control", "private, max-age=3600"),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
        ("content-security-policy", "default-src 'none'; sandbox"),
    ] {
        response
            .headers_mut()
            .insert(key, HeaderValue::from_str(value).unwrap());
    }
    response
}

#[cfg(test)]
mod tests {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    /// A card's audio file is served inline as its own type, so `<audio>` plays it; Download still
    /// gets an attachment.
    #[tokio::test]
    async fn audio_is_served_inline_as_its_type() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        let dir = s.home.join("card-files");
        std::fs::create_dir_all(&dir).unwrap();
        let cases: [(&str, &[u8]); 5] = [
            ("memo.wav", b"RIFF\x24\0\0\0WAVEfmt "),
            ("memo.mp3", b"ID3\x04\0\0\0\0\0\0"),
            ("memo.ogg", b"OggS\0\x02\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x01\x13OpusHead\x01\x01"),
            ("memo.m4a", b"\0\0\0\x20ftypM4A \0\0\0\0"),
            ("memo.flac", b"fLaC\0\0\0\x22"),
        ];
        for (n, (name, head)) in cases.iter().enumerate() {
            let (kind, mime) = super::stage::sniff_card_file(head);
            assert_eq!(kind, "audio", "{name}");
            let id = format!("{:02x}", n + 0xa0).repeat(16);
            std::fs::write(dir.join(format!("{id}.bin")), head).unwrap();
            let meta = serde_json::json!({"id": id, "name": name, "mime": mime, "kind": kind, "size": head.len(), "sha256": "0".repeat(64), "createdAt": "2026-12-16"});
            std::fs::write(dir.join(format!("{id}.json")), meta.to_string()).unwrap();
            let get = |q: &str| {
                let req = Request::get(format!("/api/card-files/{id}{q}")).body(Body::empty()).unwrap();
                super::routes().with_state(s.clone()).oneshot(req)
            };
            let resp = get("").await.unwrap();
            assert_eq!(resp.status(), 200, "{name}");
            assert_eq!(resp.headers()["content-type"], mime, "{name}");
            assert!(resp.headers()["content-disposition"].to_str().unwrap().starts_with("inline;"), "{name}");
            let resp = get("?download=1").await.unwrap();
            assert_eq!(resp.headers()["content-type"], mime, "{name}");
            assert!(resp.headers()["content-disposition"].to_str().unwrap().starts_with("attachment;"), "{name}");
        }
    }
}
