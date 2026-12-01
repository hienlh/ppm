use super::links;
use crate::{
    api::{self, Failure},
    design_preview::safe_entry,
    files::project::Project,
    Server,
};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{json, Value};
use std::collections::HashSet;

fn label(v: &Value, limit: usize) -> String {
    v.as_str()
        .unwrap_or("")
        .split(|c: char| c.is_ascii_control() || c.is_whitespace() || c == '\u{feff}')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}

fn manifest(s: &Server, link: &links::Resolved) -> Result<Value, Failure> {
    let pin = &link.pin;
    let root =
        Project::open(pin.files.clone(), &s.home, &pin.slug, s.protected.clone())?.confined();
    let meta = links::read_json(&root, "design.json", 262144).unwrap_or(Value::Null);
    let title = label(&meta["title"], 120);
    let entry = meta["entry"]
        .as_str()
        .filter(|e| safe_entry(e))
        .unwrap_or("index.html");
    let mut variants = Vec::new();
    let mut seen = HashSet::new();
    if !entry.contains('/') {
        for item in meta["variants"].as_array().into_iter().flatten() {
            let Some(file) = item["file"].as_str() else {
                continue;
            };
            if file.contains('/')
                || !safe_entry(file)
                || file
                    .rsplit_once('.')
                    .is_none_or(|(stem, _)| stem.len() > 100)
                || !seen.insert(file.to_ascii_lowercase())
            {
                continue;
            }
            variants.push((file, label(&item["label"], 40)));
        }
    }
    let first = variants
        .iter()
        .position(|(file, _)| file.eq_ignore_ascii_case(entry))
        .map(|i| variants.remove(i))
        .unwrap_or((entry, String::new()));
    variants.insert(0, first);
    let variants: Vec<_> = variants
        .into_iter()
        .take(5)
        .enumerate()
        .filter(|(i, (file, _))| {
            *i == 0
                || pin
                    .files
                    .join(file)
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file())
        })
        .map(|(_, (file, label))| json!({"file":file,"label":label}))
        .collect();
    Ok(
        json!({"linkId":link.id,"versionId":link.version,"expiresAt":link.expiry,"versionCreatedAt":pin.created,"slug":pin.slug,"title":if title.is_empty(){&pin.slug}else{&title},"kind":if meta["kind"]=="slides"{"slides"}else{"page"},"entry":entry,"variants":variants}),
    )
}

pub(super) async fn get(
    State(s): State<Server>,
    Path(code): Path<String>,
    headers: axum::http::HeaderMap,
) -> Response {
    if let Some(r) = super::read_limit(&s, super::limits::Read::Api, &headers) {
        return r;
    }
    let mut reply = match links::resolve(s.clone(), code).await {
        None => {
            Failure(StatusCode::NOT_FOUND, "This link is no longer valid".into()).into_response()
        }
        Some(link) => match manifest(&s, &link) {
            Ok(v) => api::ok(v).into_response(),
            Err(e) => e.into_response(),
        },
    };
    for (key, value) in [
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-robots-tag", "noindex, nofollow"),
        ("x-content-type-options", "nosniff"),
    ] {
        reply.headers_mut().insert(key, value.parse().unwrap());
    }
    reply
}
