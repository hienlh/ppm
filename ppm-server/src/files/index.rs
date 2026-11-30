use super::*;
use axum::{
    http::HeaderMap,
    response::{IntoResponse, Response},
};
use std::path::Path as FsPath;

pub(super) async fn list(
    State(s): State<Server>,
    Path(project): Path<String>,
    Query(q): Query<Params>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let max = q
        .get("max")
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(0.);
    let gzip = headers
        .get("accept-encoding")
        .and_then(|h| h.to_str().ok())
        .is_some_and(|v| v.contains("gzip"));
    in_project(s, project, String::new(), move |root, db| {
        let (patterns, use_ignore) = project_filters(db, &root, true)?;
        let excludes = patterns
            .iter()
            .map(|p| ppm_walk::glob_to_regex(p))
            .collect::<Vec<_>>();
        let mut builder = GitignoreBuilder::new(&root.path);
        let _ = builder.case_insensitive(true);
        if use_ignore {
            if let Ok(file) = root.file(".gitignore") {
                for line in BufReader::new(file).lines().map_while(Result::ok) {
                    let _ = builder.add_line(None, &line);
                }
            }
        }
        let ignore = builder.build().map_err(|e| bad(e.to_string()))?;
        let (entries, truncated) = ppm_walk::walk_with(
            FsPath::new(""),
            &excludes,
            Some(&ignore),
            ppm_walk::MAX_INDEX_ENTRIES,
            |path| {
                let dir = root
                    .directory(&path.to_string_lossy())
                    .map_err(|e| std::io::Error::other(e.1))?;
                std::fs::read_dir(descriptor_path(&dir))
            },
            |path| root.visible(path),
        );
        let build = ppm_walk::pack(&entries, truncated);
        if build.large || (max > 0. && build.count as f64 > max) {
            let mut data = json!({"tooLarge":true,"count":build.count});
            if build.truncated {
                data["truncated"] = true.into();
            }
            return Ok(api::ok(data).into_response());
        }
        let mut response = Response::builder().header("content-type", "application/json");
        if gzip {
            response = response
                .header("content-encoding", "gzip")
                .header("vary", "Accept-Encoding");
        }
        Ok(response
            .body(axum::body::Body::from(if gzip {
                build.gzip
            } else {
                build.json
            }))
            .unwrap())
    })
    .await
}
