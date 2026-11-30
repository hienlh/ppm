use super::*;
use axum::response::Response;
use zip::write::SimpleFileOptions;
pub(super) fn routes() -> Router<Server> {
    Router::new()
        .route("/api/project/{name}/files/download/token", post(token))
        .route("/api/project/{name}/files/download/zip", get(archive))
}
pub(super) fn check(s: &Server, q: &Params, project: &str) -> Result<(), Failure> {
    if q.get("dl_token")
        .is_some_and(|t| !s.downloads.project(t, project))
    {
        return Err(Failure(
            StatusCode::FORBIDDEN,
            "Download token invalid for this project".into(),
        ));
    }
    Ok(())
}
async fn token(State(s): State<Server>, Path(project): Path<String>) -> Reply {
    let downloads = s.downloads.clone();
    api::db(s, move |db| {
        api::project_path(db, &project)?;
        let token = downloads.issue(system::DownloadScope::Project(project))?;
        Ok(api::ok(json!({"token":token})))
    })
    .await
}
async fn archive(
    State(s): State<Server>,
    Path(project): Path<String>,
    Query(q): Query<Params>,
    req: axum::extract::Request,
) -> Result<Response, Failure> {
    check(&s, &q, &project)?;
    let path = q
        .get("path")
        .filter(|p| !p.is_empty())
        .cloned()
        .ok_or_else(|| bad("Missing query parameter: path"))?;
    let ticket = q.contains_key("dl_token");
    let (file, name) = in_project(s, project, path.clone(), move |root, _| {
        let requested = root.relative(&path)?;
        let folder = root.path.join(&requested);
        let name = folder
            .file_name()
            .and_then(|n| n.to_str())
            .or_else(|| root.path.file_name().and_then(|n| n.to_str()))
            .unwrap_or("folder")
            .to_owned();
        let directory = root.directory(&path).map_err(|e| match e.0 {
            StatusCode::NOT_FOUND => Failure(e.0, "Directory not found".into()),
            StatusCode::BAD_REQUEST => bad("Path is not a directory"),
            _ => e,
        })?;
        if ticket {
            root.check_download_root(&directory)?;
        }
        let spool = tempfile::tempfile().map_err(|e| bad(e.to_string()))?;
        let mut writer = zip::ZipWriter::new(spool);
        let options = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .compression_level(Some(5));
        let mut dirs = vec![(PathBuf::new(), directory)];
        while let Some((prefix, dir)) = dirs.pop() {
            for item in std::fs::read_dir(descriptor_path(&dir)).map_err(|e| bad(e.to_string()))? {
                let item = item.map_err(|e| bad(e.to_string()))?;
                let name = item.file_name();
                if name == ".git" || name == "node_modules" {
                    continue;
                }
                let rel = prefix.join(name);
                let source = requested.join(&rel);
                if !root.visible(&source) {
                    return Err(Failure(StatusCode::FORBIDDEN, "Access denied".into()));
                }
                let kind = item.file_type().map_err(|e| bad(e.to_string()))?;
                if kind.is_dir() {
                    writer
                        .add_directory(rel.to_string_lossy(), options)
                        .map_err(|e| bad(e.to_string()))?;
                    dirs.push((rel, root.directory(&source.to_string_lossy())?));
                } else if kind.is_file() {
                    let mut file = root.file(&source.to_string_lossy())?;
                    if ticket {
                        root.check_download_root(&file)?;
                    }
                    writer
                        .start_file(rel.to_string_lossy(), options)
                        .map_err(|e| bad(e.to_string()))?;
                    std::io::copy(&mut file, &mut writer).map_err(|e| bad(e.to_string()))?;
                }
            }
        }
        Ok((
            writer.finish().map_err(|e| bad(e.to_string()))?,
            format!("{name}.zip"),
        ))
    })
    .await?;
    let mut response = super::raw_response(file, &name, true, req).await?;
    response
        .headers_mut()
        .insert("content-type", "application/zip".parse().unwrap());
    Ok(response)
}
