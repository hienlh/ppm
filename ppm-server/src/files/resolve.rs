use super::*;

pub(super) async fn by_name(
    State(s): State<Server>,
    Path(project): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let target = q
        .get("name")
        .filter(|s| !s.is_empty() && !s.contains(['/', '\\']))
        .ok_or_else(|| bad("Invalid filename"))?
        .clone();
    in_project(s, project, String::new(), move |root, _| {
        let mut builder = GitignoreBuilder::new(&root.path);
        let _ = builder.case_insensitive(true);
        if let Ok(file) = root.file(".gitignore") {
            for line in BufReader::new(file).lines().map_while(Result::ok) {
                let _ = builder.add_line(None, &line);
            }
        }
        let ignore = builder.build().map_err(|e| bad(e.to_string()))?;
        let mut pending = vec![(PathBuf::new(), true)];
        let mut matches = Vec::new();
        while let Some((path, directory)) = pending.pop() {
            if !directory {
                if path.file_name().is_some_and(|n| n == target.as_str()) {
                    matches.push(json!({"name":target,"path":path,"type":"file"}));
                    if matches.len() == 20 {
                        break;
                    }
                }
                continue;
            }
            let Ok(dir) = root.directory(&path.to_string_lossy()) else {
                continue;
            };
            let Ok(entries) = std::fs::read_dir(descriptor_path(&dir)) else {
                continue;
            };
            let mut children = Vec::new();
            for entry in entries.flatten() {
                let name = entry.file_name();
                if name == ".git" || name == "node_modules" {
                    continue;
                }
                let child = path.join(name);
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if root.visible(&child)
                    && !ignore
                        .matched_path_or_any_parents(&child, kind.is_dir())
                        .is_ignore()
                {
                    children.push((child, kind.is_dir()));
                }
            }
            pending.extend(children.into_iter().rev());
        }
        Ok(api::ok(json!({"matches":matches})))
    })
    .await
}
