use super::*;
use icu_collator::{Collator, CollatorBorrowed};
use ignore::gitignore::Gitignore;

fn children(
    root: &Project,
    parent: &std::path::Path,
    depth: i64,
    ignore: Option<&Gitignore>,
    collator: &CollatorBorrowed<'_>,
) -> Vec<Value> {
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
        let mut node = json!({"name":name.to_string_lossy(),"path":path,"type":if kind.is_dir(){"directory"}else{"file"},"modified":format!("{time:.3}")});
        if ignore.is_some_and(|g| {
            g.matched_path_or_any_parents(&path, kind.is_dir())
                .is_ignore()
        }) {
            node["ignored"] = true.into();
        }
        if kind.is_dir() {
            node["children"] = Value::Array(children(root, &path, depth - 1, ignore, collator));
        } else {
            node["size"] = meta.len().into();
        }
        nodes.push(node);
    }
    nodes.sort_by(|a, b| {
        let file = |v: &Value| v["type"] == "file";
        file(a).cmp(&file(b)).then_with(|| {
            collator.compare(a["name"].as_str().unwrap(), b["name"].as_str().unwrap())
        })
    });
    nodes
}

pub(super) async fn list(
    State(s): State<Server>,
    Path(project): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let depth = q
        .get("depth")
        .map_or(3, |s| s.trim().parse::<i64>().unwrap_or(i64::MAX));
    in_project(s, project, String::new(), move |root, _| {
        let ignore = ignore_rules(&root, true);
        let collator = Collator::try_new(Default::default(), Default::default())
            .map_err(|e| bad(e.to_string()))?;
        Ok(api::ok(Value::Array(children(
            &root,
            std::path::Path::new(""),
            depth,
            ignore.as_ref(),
            &collator,
        ))))
    })
    .await
    .or_else(|e| {
        if e.0 == StatusCode::NOT_FOUND && e.1 == "File not found: " {
            Ok(api::ok(json!([])))
        } else {
            Err(e)
        }
    })
}
