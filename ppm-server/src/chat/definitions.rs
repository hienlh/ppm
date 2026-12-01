use crate::protected::Protected;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

struct Root {
    path: PathBuf,
    kind: &'static str,
    scope: &'static str,
    priority: usize,
    plugin: Option<String>,
}

fn add(
    roots: &mut Vec<Root>,
    base: &Path,
    scope: &'static str,
    priority: usize,
    plugin: Option<&str>,
) {
    for kind in ["skills", "commands", "agents"] {
        let path = base.join(kind);
        if path.is_dir() {
            roots.push(Root {
                path,
                kind,
                scope,
                priority,
                plugin: plugin.map(str::to_owned),
            });
        }
    }
}
fn metadata(path: &Path, protected: &Protected) -> Option<Value> {
    let file = fs::File::open(path).ok()?;
    let m = file.metadata().ok()?;
    if !m.is_file() || protected.refuses(&m).unwrap_or(true) {
        return None;
    }
    let mut lines = BufReader::new(file.take(50 * 1024 * 1024)).lines();
    if lines.next()?.ok()? != "---" {
        return Some(Value::Null);
    }
    let mut yaml = String::new();
    for line in lines {
        let line = line.ok()?;
        if line == "---" {
            return Some(serde_yaml_ng::from_str(&yaml).unwrap_or(Value::Null));
        }
        yaml.push_str(&line);
        yaml.push('\n');
    }
    Some(Value::Null)
}
fn roots(project: &Path, data: &Path, protected: &Protected) -> Vec<Root> {
    let mut roots = vec![];
    let home = env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    for ancestor in project.ancestors().take_while(|p| p.parent().is_some()) {
        for (rank, dir) in [".ppm", ".claw", ".codex", ".claude"].iter().enumerate() {
            if dir == &".ppm" && ancestor == home {
                continue;
            }
            add(&mut roots, &ancestor.join(dir), "project", rank, None);
        }
        if ancestor.join(".git").is_dir() {
            break;
        }
    }
    if let Some(path) = env::var_os("PPM_SKILLS_DIR") {
        roots.push(Root {
            path: path.into(),
            kind: "skills",
            scope: "project",
            priority: 5,
            plugin: None,
        });
    }
    if let Some(path) = env::var_os("CLAUDE_CONFIG_DIR") {
        add(&mut roots, Path::new(&path), "project", 5, None);
    }
    for (rank, path) in [
        data.to_owned(),
        home.join(".claw"),
        home.join(".codex"),
        home.join(".claude"),
    ]
    .iter()
    .enumerate()
    {
        add(&mut roots, path, "user", 6 + rank, None);
    }
    let plugins = home.join(".claude/plugins");
    let read_json = |p: &Path| {
        fs::File::open(p)
            .ok()
            .and_then(|file| {
                let metadata = file.metadata().ok()?;
                if !metadata.is_file()
                    || metadata.len() > 50 * 1024 * 1024
                    || protected.refuses(&metadata).unwrap_or(true)
                {
                    return None;
                }
                serde_json::from_reader::<_, Value>(file.take(50 * 1024 * 1024)).ok()
            })
            .unwrap_or(Value::Null)
    };
    let mut enabled = HashMap::new();
    for p in [
        home.join(".claude/settings.json"),
        project.join(".claude/settings.json"),
        project.join(".claude/settings.local.json"),
    ] {
        if let Some(flags) = read_json(&p)["enabledPlugins"].as_object() {
            enabled.extend(flags.clone());
        }
    }
    let registry = read_json(&plugins.join("installed_plugins.json"));
    let mut installed = false;
    if let Some(entries) = registry["plugins"].as_object() {
        for (key, rows) in entries {
            for row in rows.as_array().into_iter().flatten() {
                if let Some(dir) = row["installPath"]
                    .as_str()
                    .map(Path::new)
                    .filter(|p| p.is_dir())
                {
                    installed = true;
                    if enabled.get(key) != Some(&Value::Bool(false)) {
                        add(&mut roots, dir, "user", 11, key.split('@').next());
                    }
                }
            }
        }
    }
    if !installed {
        if let Ok(entries) = plugins.read_dir() {
            for entry in entries.flatten() {
                let path = entry.path();
                let manifest = path.join(".claude-plugin/plugin.json");
                if manifest.is_file() {
                    let v = read_json(&manifest);
                    add(
                        &mut roots,
                        &path,
                        "user",
                        11,
                        v["name"].as_str().or_else(|| path.file_name()?.to_str()),
                    );
                }
            }
        }
    }
    roots.push(Root {
        path: "assets/skills".into(),
        kind: "skills",
        scope: "bundled",
        priority: 12,
        plugin: None,
    });
    roots
}
pub fn discover(project: &Path, data: &Path, protected: &Protected) -> Vec<Value> {
    let mut out: Vec<(usize, Value)> = vec![];
    let mut seen = HashMap::new();
    let mut visited = HashSet::new();
    for root in roots(project, data, protected) {
        if !visited.insert(root.path.clone()) || !root.path.is_dir() {
            continue;
        }
        let mut builder = ignore::WalkBuilder::new(&root.path);
        builder
            .standard_filters(false)
            .follow_links(false)
            .sort_by_file_path(|a, b| a.cmp(b));
        let files: Vec<_> = builder
            .build()
            .flatten()
            .map(|e| e.into_path())
            .filter(|p| p.extension().is_some_and(|s| s == "md") && p.is_file())
            .collect();
        let dirs: HashSet<_> = files
            .iter()
            .filter(|p| p.ends_with("SKILL.md"))
            .filter_map(|p| p.parent())
            .collect();
        for file in &files {
            let skill = root.kind == "skills" && file.ends_with("SKILL.md");
            if root.kind == "skills"
                && !skill
                && (root.scope != "project" || file.ancestors().skip(1).any(|p| dirs.contains(p)))
            {
                continue;
            }
            let Some(meta) = metadata(file, protected) else {
                continue;
            };
            let rel = file.strip_prefix(&root.path).unwrap();
            let path = if skill {
                rel.parent().unwrap().to_owned()
            } else {
                rel.with_extension("")
            };
            let path = path.to_string_lossy();
            let declared = meta["name"].as_str();
            let kind = match root.kind {
                "skills" => "skill",
                "agents" => "agent",
                _ => "command",
            };
            let name = if let Some(plugin) = &root.plugin {
                let suffix = if kind == "agent" || path.is_empty() {
                    declared.unwrap_or(&path)
                } else {
                    &path
                };
                if suffix.is_empty() {
                    continue;
                }
                format!("{plugin}:{suffix}")
            } else {
                declared.unwrap_or(&path).to_owned()
            };
            if name.is_empty() {
                continue;
            }
            let mut item = json!({"type":kind,"name":name,"scope":root.scope,"description":meta["description"].as_str().unwrap_or("")});
            if kind == "agent" {
                if let Some(v) = meta["model"].as_str() {
                    item["model"] = json!(v);
                }
                if let Some(v) = meta["tools"].as_array() {
                    item["tools"] = json!(v);
                } else if let Some(v) = meta["tools"].as_str() {
                    let tools: Vec<_> = v
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect();
                    if !tools.is_empty() {
                        item["tools"] = json!(tools);
                    }
                }
            } else {
                if let Some(v) = meta["argument-hint"].as_str() {
                    item["argumentHint"] = json!(v);
                }
                if root.plugin.is_some() {
                    if let Some(alias) = declared.filter(|a| *a != name) {
                        item["aliases"] = json!([alias]);
                    }
                }
            }
            let index = *seen.entry((kind, name)).or_insert(out.len());
            if index == out.len() {
                out.push((root.priority, item));
            } else if root.priority < out[index].0 {
                out[index] = (root.priority, item);
            }
        }
    }
    out.into_iter().map(|(_, v)| v).collect()
}

pub(crate) fn managed_paths(project: &Path, data: &Path, protected: &Protected) -> Vec<PathBuf> {
    let mut candidates = roots(project, data, protected);
    for parent in project.ancestors().take_while(|p| p.parent().is_some()) {
        add(&mut candidates, &parent.join(".agents"), "project", 4, None);
        if parent.join(".git").is_dir() {
            break;
        }
    }
    if let Some(home) = env::var_os("HOME") {
        for dir in [
            ".gemini/antigravity",
            ".gemini/antigravity/builtin",
            ".gemini/config",
        ] {
            add(
                &mut candidates,
                &Path::new(&home).join(dir),
                "user",
                10,
                None,
            );
        }
    }
    candidates
        .into_iter()
        .map(|r| r.path)
        .filter(|p| p.is_dir())
        .collect()
}
