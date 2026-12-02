use super::*;
use axum::{
    http::HeaderMap,
    response::{IntoResponse, Response},
};
use std::path::Path as FsPath;

use axum::body::Bytes;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Snapshot {
    entries: Vec<ppm_walk::Entry>,
    plain: Bytes,
    gzip: Bytes,
    large: bool,
    truncated: bool,
    built: Instant,
    project_path: PathBuf,
    filters: (Vec<String>, bool),
}

type Slot = Arc<Mutex<Option<Arc<Snapshot>>>>;
#[derive(Default, Clone)]
pub(crate) struct Cache(Arc<Mutex<HashMap<String, Slot>>>);
impl Cache {
    pub(crate) fn invalidate(&self, project: &str) {
        if let Ok(mut map) = self.0.lock() {
            map.remove(project);
        }
    }
    fn get(
        &self,
        name: &str,
        root: &Project,
        db: &Connection,
        watched: bool,
    ) -> Result<Arc<Snapshot>, Failure> {
        let filters = project_filters(db, root, true)?;
        let slot = self
            .0
            .lock()
            .map_err(|_| bad("File index unavailable"))?
            .entry(name.to_owned())
            .or_default()
            .clone();
        let mut slot = slot.lock().map_err(|_| bad("File index unavailable"))?;
        if let Some(cached) = slot.as_ref() {
            if cached.project_path == root.path
                && cached.filters == filters
                && (watched || cached.built.elapsed() < Duration::from_secs(2))
            {
                return Ok(cached.clone());
            }
        }
        let (entries, truncated) = scan(root, &filters)?;
        let build = ppm_walk::pack(&entries, truncated);
        let snapshot = Arc::new(Snapshot {
            entries,
            plain: build.json.into(),
            gzip: build.gzip.into(),
            large: build.large,
            truncated,
            built: Instant::now(),
            project_path: root.path.clone(),
            filters,
        });
        *slot = Some(snapshot.clone());
        Ok(snapshot)
    }
}

async fn snapshot(s: Server, project: String) -> Result<Arc<Snapshot>, Failure> {
    let cache = s.indexes.clone();
    let watches = s.watches.clone();
    in_project(s, project.clone(), String::new(), move |root, db| {
        let watched = watches
            .lock()
            .ok()
            .and_then(|map| map.get(&project).and_then(std::sync::Weak::upgrade))
            .is_some();
        cache.get(&project, &root, db, watched)
    })
    .await
}

/// Unique non-ignored file basenames from a project's file index, in walk order (for voice cleanup context).
pub(crate) async fn file_names(s: Server, project: String, max: usize) -> Vec<String> {
    let Ok(build) = snapshot(s, project).await else {
        return vec![];
    };
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for e in &build.entries {
        if e.dir || e.ignored || e.name.is_empty() {
            continue;
        }
        if seen.insert(e.name.as_str()) {
            out.push(e.name.clone());
            if out.len() >= max {
                break;
            }
        }
    }
    out
}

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
    let build = match snapshot(s, project).await {
        Ok(build) => build,
        Err(e) if e.0 == StatusCode::NOT_FOUND && e.1 == "File not found: " => {
            return Ok(api::ok(json!([])).into_response())
        }
        Err(e) => return Err(e),
    };
    let count = build.entries.len();
    if build.large || (max > 0. && count as f64 > max) {
        let mut data = json!({"tooLarge":true,"count":count});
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
            build.gzip.clone()
        } else {
            build.plain.clone()
        }))
        .unwrap())
}

fn scan(
    root: &Project,
    filters: &(Vec<String>, bool),
) -> Result<(Vec<ppm_walk::Entry>, bool), Failure> {
    let (patterns, use_ignore) = filters;
    let excludes = patterns
        .iter()
        .map(|p| ppm_walk::glob_to_regex(p))
        .collect::<Vec<_>>();
    let ignore = ignore_rules(root, *use_ignore);
    Ok(ppm_walk::walk_with(
        FsPath::new(""),
        &excludes,
        ignore.as_ref(),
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
    let build = snapshot(s, project).await?;
    tokio::task::spawn_blocking(move || {
        let entries = &build.entries;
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
    .map_err(|e| bad(e.to_string()))?
}
