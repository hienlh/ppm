use super::in_project;
use crate::{
    api::{self, bad, Failure},
    Server,
};
use axum::{
    extract::{Multipart, Path, State},
    http::StatusCode,
    Json,
};
use serde_json::{json, Value};
use std::io::SeekFrom;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

const FILE_LIMIT: usize = 50 * 1024 * 1024;

pub(super) async fn receive(
    State(s): State<Server>,
    Path(project): Path<String>,
    mut form: Multipart,
) -> Result<(StatusCode, Json<Value>), Failure> {
    let mut target = String::new();
    let mut staged = Vec::new();
    while let Some(mut field) = form.next_field().await.map_err(|e| bad(e.to_string()))? {
        match field.name() {
            Some("targetDir") => {
                let mut bytes = Vec::new();
                while let Some(chunk) = field.chunk().await.map_err(|e| bad(e.to_string()))? {
                    if bytes.len() + chunk.len() > 4096 {
                        return Err(bad("Invalid target directory"));
                    }
                    bytes.extend_from_slice(&chunk);
                }
                target = String::from_utf8(bytes).map_err(|_| bad("Invalid target directory"))?;
            }
            Some("files") if field.file_name().is_some() => {
                if staged.len() >= 20 {
                    return Err(bad("Max 20 files per upload"));
                }
                let name = field
                    .file_name()
                    .unwrap_or_default()
                    .replace(['/', '\\'], "_");
                if matches!(name.as_str(), "" | "." | "..") {
                    return Err(bad("Invalid filename"));
                }
                let mut size = 0;
                let mut temp = tokio::fs::File::from_std(
                    tempfile::tempfile().map_err(|e| bad(e.to_string()))?,
                );
                while let Some(chunk) = field.chunk().await.map_err(|e| bad(e.to_string()))? {
                    size += chunk.len();
                    if size > FILE_LIMIT {
                        return Err(bad(format!("File \"{name}\" exceeds 50MB limit")));
                    }
                    temp.write_all(&chunk)
                        .await
                        .map_err(|e| bad(e.to_string()))?;
                }
                temp.seek(SeekFrom::Start(0))
                    .await
                    .map_err(|e| bad(e.to_string()))?;
                staged.push((name, size, temp.into_std().await));
            }
            _ => {}
        }
    }
    if staged.is_empty() {
        return Err(bad("No files provided"));
    }
    in_project(s, project, target.clone(), move |root, _| {
        let mut uploaded = Vec::new();
        for (name, size, file) in staged {
            let dst = std::path::Path::new(&target).join(&name);
            let dst = dst.to_str().ok_or_else(|| bad("Invalid path"))?;
            root.write(dst, file)?;
            let rel = std::path::Path::new(dst)
                .strip_prefix(&root.path)
                .unwrap_or(std::path::Path::new(dst));
            uploaded.push(json!({"name":name,"path":rel,"size":size}));
        }
        Ok((StatusCode::CREATED, api::ok(json!({"uploaded":uploaded}))))
    })
    .await
}
