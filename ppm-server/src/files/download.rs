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
                let entry_name = zip_entry_name(&rel);
                if kind.is_dir() {
                    writer
                        .add_directory(&entry_name, options)
                        .map_err(|e| bad(e.to_string()))?;
                    dirs.push((rel, root.directory(&source.to_string_lossy())?));
                } else if kind.is_file() {
                    let mut file = root.file(&source.to_string_lossy())?;
                    writer
                        .start_file(&entry_name, options)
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

/// Formats a relative path as a POSIX `/`-separated ZIP entry name (ZIP APPNOTE 4.4.17.1).
/// On Windows `Path::components()` splits on both `\` and `/`, so joining `Normal` components
/// with `/` produces forward-slash ZIP paths on every OS without corrupting literal `\` in Unix names.
fn zip_entry_name(rel: &std::path::Path) -> String {
    rel.components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Read, Write};
    use std::path::Path;

    #[test]
    fn zip_entry_name_normalizes_nested_paths_to_forward_slashes() {
        let nested = PathBuf::from("sub").join("deep").join("nested.txt");
        assert_eq!(zip_entry_name(&nested), "sub/deep/nested.txt");

        let unicode = PathBuf::from("My Folder Tiếng Việt").join("hello thế giới.txt");
        assert_eq!(zip_entry_name(&unicode), "My Folder Tiếng Việt/hello thế giới.txt");

        assert_eq!(zip_entry_name(Path::new("./a/b/c.txt")), "a/b/c.txt");
        assert_eq!(zip_entry_name(Path::new("top.txt")), "top.txt");

        #[cfg(windows)]
        assert_eq!(zip_entry_name(Path::new(r"sub\deep\nested.txt")), "sub/deep/nested.txt");

        // Verify a real ZipWriter + ZipArchive round-trip of nested directory & file entries.
        let dir_entry = zip_entry_name(&PathBuf::from("sub").join("deep"));
        let file_entry = zip_entry_name(&nested);
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        writer.add_directory(&dir_entry, opts).unwrap();
        writer.start_file(&file_entry, opts).unwrap();
        writer.write_all(b"nested payload\n").unwrap();
        let buf = writer.finish().unwrap().into_inner();

        let mut archive = zip::ZipArchive::new(Cursor::new(buf)).unwrap();
        let names: Vec<String> = (0..archive.len())
            .map(|i| archive.by_index(i).unwrap().name().unwrap().into_owned())
            .collect();
        assert!(names.iter().all(|n| !n.contains('\\')), "unexpected backslash in {names:?}");
        assert!(names.contains(&"sub/deep/".to_owned()), "missing dir entry in {names:?}");
        let mut content = String::new();
        archive.by_name("sub/deep/nested.txt").unwrap().read_to_string(&mut content).unwrap();
        assert_eq!(content, "nested payload\n");
    }
}
