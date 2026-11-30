use super::*;
use icu_collator::{Collator, CollatorBorrowed};
use ignore::gitignore::Gitignore;

#[derive(serde::Serialize)]
struct Node {
    name: String,
    path: PathBuf,
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
    modified: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    ignored: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    children: Option<Vec<Node>>,
}
#[derive(serde::Serialize)]
pub(super) struct Tree {
    ok: bool,
    data: Vec<Node>,
}

fn children(
    root: &Project,
    parent: &std::path::Path,
    depth: i64,
    ignore: Option<&Gitignore>,
    collator: &CollatorBorrowed<'_>,
) -> Vec<Node> {
    let mut nodes = Vec::new();
    if depth < 0 {
        return nodes;
    }
    let Ok(dir) = root.directory(&parent.to_string_lossy()) else {
        return nodes;
    };
    let Ok(entries) = std::fs::read_dir(descriptor_path(&dir)) else {
        return nodes;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let path = parent.join(&name);
        if name == ".git" || name == "node_modules" || !root.visible(&path) {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let rel = path.to_string_lossy();
        let file = if kind.is_dir() {
            root.directory(&rel)
        } else {
            root.file(&rel)
        };
        let Some(meta) = file.ok().and_then(|f| f.metadata().ok()) else {
            continue;
        };
        let Some(time) = meta
            .modified()
            .ok()
            .and_then(|t| jiff::Timestamp::try_from(t).ok())
        else {
            continue;
        };
        let directory = kind.is_dir();
        nodes.push(Node {
            name: name.to_string_lossy().into_owned(),
            kind: if directory { "directory" } else { "file" },
            size: (!directory).then(|| meta.len()),
            modified: format!("{time:.3}"),
            ignored: ignore
                .is_some_and(|g| g.matched_path_or_any_parents(&path, directory).is_ignore())
                .then_some(true),
            children: directory.then(|| children(root, &path, depth - 1, ignore, collator)),
            path,
        });
    }
    nodes.sort_by(|a, b| {
        a.kind
            .cmp(b.kind)
            .then_with(|| collator.compare(&a.name, &b.name))
    });
    nodes
}

pub(super) async fn list(
    State(s): State<Server>,
    Path(project): Path<String>,
    Query(q): Query<Params>,
) -> Result<Json<Tree>, Failure> {
    let depth = q
        .get("depth")
        .map_or(3, |s| s.trim().parse::<i64>().unwrap_or(i64::MAX));
    in_project(s, project, String::new(), move |root, _| {
        let ignore = ignore_rules(&root, true);
        let collator = Collator::try_new(Default::default(), Default::default())
            .map_err(|e| bad(e.to_string()))?;
        Ok(Json(Tree {
            ok: true,
            data: children(
                &root,
                std::path::Path::new(""),
                depth,
                ignore.as_ref(),
                &collator,
            ),
        }))
    })
    .await
    .or_else(|e| {
        if e.0 == StatusCode::NOT_FOUND && e.1 == "File not found: " {
            Ok(Json(Tree {
                ok: true,
                data: Vec::new(),
            }))
        } else {
            Err(e)
        }
    })
}
