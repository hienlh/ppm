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
    super::stream_file_response(file, &name, "application/zip", true, req.method()).await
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
    use axum::body::to_bytes;
    use std::io::{Cursor, Read, Write};

    #[tokio::test]
    async fn stream_file_response_serves_unlinked_zip_tempfile_without_reopening_path() {
        let spool = tempfile::tempfile().unwrap();
        let mut writer = zip::ZipWriter::new(spool);
        let options = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .compression_level(Some(5));
        writer.start_file("renamed.txt", options).unwrap();
        writer.write_all("Xin chào\n".as_bytes()).unwrap();
        let file = writer.finish().unwrap();
        let expected_len = file.metadata().unwrap().len();

        // HEAD returns headers and empty body without consuming or reopening path.
        let head_file = file.try_clone().unwrap();
        let head_res = super::super::stream_file_response(
            head_file,
            "nested.zip",
            "application/zip",
            true,
            &axum::http::Method::HEAD,
        )
        .await
        .unwrap();
        assert_eq!(head_res.status(), StatusCode::OK);
        assert_eq!(head_res.headers()["content-type"], "application/zip");
        assert_eq!(head_res.headers()["content-length"], expected_len.to_string());
        assert_eq!(
            head_res.headers()["content-disposition"],
            "attachment; filename=\"nested.zip\""
        );
        assert!(to_bytes(head_res.into_body(), usize::MAX).await.unwrap().is_empty());

        // GET streams the complete ZIP directly from the open handle.
        let res = super::super::stream_file_response(
            file,
            "nested.zip",
            "application/zip",
            true,
            &axum::http::Method::GET,
        )
        .await
        .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()["content-type"], "application/zip");
        assert_eq!(res.headers()["content-length"], expected_len.to_string());
        let body = to_bytes(res.into_body(), usize::MAX).await.unwrap();
        assert_eq!(body.len() as u64, expected_len);

        let mut archive = zip::ZipArchive::new(Cursor::new(body)).unwrap();
        let mut entry = archive.by_name("renamed.txt").unwrap();
        let mut text = String::new();
        entry.read_to_string(&mut text).unwrap();
        assert_eq!(text, "Xin chào\n");
    }

    #[tokio::test]
    async fn archive_route_streams_folder_zip_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(proj.join("nested/.git")).unwrap();
        std::fs::write(proj.join("nested/hello.txt"), "Xin chào\n").unwrap();
        std::fs::write(proj.join("nested/.git/HEAD"), "ref: refs/heads/main\n").unwrap();

        let s = crate::test_server(&home);
        {
            let db = s._db_anchor.lock().unwrap();
            db.execute(
                "INSERT INTO projects(name,path,sort_order) VALUES('demo',?,0)",
                [proj.to_str().unwrap()],
            )
            .unwrap();
        }

        let mut q = Params::new();
        q.insert("path".into(), "nested".into());

        // End-to-end GET through the ZIP archive route (spools via tempfile::tempfile() and streams open handle).
        let req = axum::http::Request::builder()
            .method(axum::http::Method::GET)
            .uri("/api/project/demo/files/download/zip?path=nested")
            .body(axum::body::Body::empty())
            .unwrap();
        let res = archive(State(s.clone()), Path("demo".into()), Query(q.clone()), req)
            .await
            .expect("GET /files/download/zip must stream directly from open spool handle");
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()["content-type"], "application/zip");
        assert_eq!(
            res.headers()["content-disposition"],
            "attachment; filename=\"nested.zip\""
        );
        let declared_len: usize = res.headers()["content-length"]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        let body = to_bytes(res.into_body(), usize::MAX).await.unwrap();
        assert_eq!(body.len(), declared_len);

        let mut zip = zip::ZipArchive::new(Cursor::new(body)).unwrap();
        assert_eq!(zip.len(), 1, ".git must be skipped");
        let mut entry = zip.by_name("hello.txt").unwrap();
        let mut text = String::new();
        entry.read_to_string(&mut text).unwrap();
        assert_eq!(text, "Xin chào\n");

        // End-to-end HEAD returns identical headers and an empty body.
        let head_req = axum::http::Request::builder()
            .method(axum::http::Method::HEAD)
            .uri("/api/project/demo/files/download/zip?path=nested")
            .body(axum::body::Body::empty())
            .unwrap();
        let head_res = archive(State(s), Path("demo".into()), Query(q), head_req)
            .await
            .expect("HEAD /files/download/zip must succeed");
        assert_eq!(head_res.status(), StatusCode::OK);
        assert_eq!(head_res.headers()["content-type"], "application/zip");
        assert_eq!(
            head_res.headers()["content-length"],
            declared_len.to_string()
        );
        assert!(to_bytes(head_res.into_body(), usize::MAX)
            .await
            .unwrap()
            .is_empty());
    }

    #[test]
    fn zip_entry_name_normalizes_nested_paths_to_forward_slashes() {
        let nested = PathBuf::from("sub").join("deep").join("nested.txt");
        assert_eq!(zip_entry_name(&nested), "sub/deep/nested.txt");

        let unicode = PathBuf::from("My Folder Tiếng Việt").join("hello thế giới.txt");
        assert_eq!(zip_entry_name(&unicode), "My Folder Tiếng Việt/hello thế giới.txt");

        assert_eq!(zip_entry_name(std::path::Path::new("./a/b/c.txt")), "a/b/c.txt");
        assert_eq!(zip_entry_name(std::path::Path::new("top.txt")), "top.txt");

        #[cfg(windows)]
        assert_eq!(zip_entry_name(std::path::Path::new(r"sub\deep\nested.txt")), "sub/deep/nested.txt");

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
