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
        let (entries, truncated) = scan(&root, db)?;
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
    .or_else(|failure| {
        if failure.0 == StatusCode::NOT_FOUND && failure.1 == "File not found: " {
            Ok(api::ok(json!([])).into_response())
        } else {
            Err(failure)
        }
    })
}

fn scan(root: &Project, db: &Connection) -> Result<(Vec<ppm_walk::Entry>, bool), Failure> {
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
    Ok(ppm_walk::walk_with(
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
    ))
}

fn fuzzy(query: &[u16], text: &[u16]) -> Option<usize> {
    let mut next = 0;
    let mut gaps = 0;
    for unit in query {
        let gap = text[next..]
            .iter()
            .position(|candidate| candidate == unit)?;
        if next != 0 {
            gaps += gap;
        }
        next += gap + 1;
    }
    Some(gaps)
}

fn score(query: &[u16], name: &[u16], path: &[u16]) -> Option<(usize, usize)> {
    if query == name {
        return Some((0, 0));
    }
    if name.starts_with(query) {
        return Some((1, 0));
    }
    for (tier, text) in [(2, name), (3, path)] {
        if let Some(offset) = text.windows(query.len()).position(|s| s == query) {
            return Some((tier, offset));
        }
    }
    fuzzy(query, name)
        .map(|gap| (4, gap))
        .or_else(|| fuzzy(query, path).map(|gap| (5, gap)))
}

pub(super) async fn search(
    State(s): State<Server>,
    Path(project): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<f64>().ok())
        .map(f64::trunc)
        .filter(|v| !v.is_nan() && *v != 0.)
        .unwrap_or(100.)
        .clamp(1., 500.) as usize;
    let all = q.get("kind").is_some_and(|v| v == "all");
    let query = q.get("q").cloned().unwrap_or_default().to_lowercase();
    let blank = query.trim().is_empty();
    let query = query
        .strip_prefix("./")
        .or_else(|| query.strip_prefix("../"))
        .unwrap_or(&query);
    let words: Vec<Vec<u16>> = if query.contains(' ') {
        query.split_whitespace().collect()
    } else {
        vec![query]
    }
    .into_iter()
    .map(|s| s.encode_utf16().collect())
    .collect();
    in_project(s, project, String::new(), move |root, db| {
        let (entries, _) = scan(&root, db)?;
        let mut best = std::collections::BinaryHeap::new();
        for (i, e) in entries.iter().enumerate().filter(|(_, e)| all || !e.dir) {
            if blank {
                best.push((0, 0, 0, 0, i));
                if best.len() == limit {
                    break;
                }
                continue;
            }
            let lower = e.path.to_lowercase();
            let name = lower
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or("")
                .encode_utf16()
                .collect::<Vec<_>>();
            let path = lower.encode_utf16().collect::<Vec<_>>();
            let rank = words.iter().try_fold((0, 0), |(tier, offset), word| {
                score(word, &name, &path).map(|(t, o)| (t.max(tier), offset + o))
            });
            if let Some((tier, offset)) = rank {
                best.push((
                    tier,
                    offset,
                    e.name.encode_utf16().count(),
                    e.path.split('/').count(),
                    i,
                ));
                if best.len() > limit {
                    best.pop();
                }
            }
        }
        let rows = best
            .into_sorted_vec()
            .into_iter()
            .map(|(_, _, _, _, i)| {
                let e = &entries[i];
                let mut row =
                    json!({"name":e.name,"path":e.path,"type":if e.dir{"directory"}else{"file"}});
                if e.ignored {
                    row["isIgnored"] = true.into();
                }
                row
            })
            .collect::<Vec<_>>();
        Ok(api::ok(json!(rows)))
    })
    .await
}
