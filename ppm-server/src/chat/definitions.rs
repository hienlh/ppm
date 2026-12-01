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
    discover_with(project, data, protected, false)
}
/// `discover` with each item's `source`, `rootPath` and `filePath`: what a caller needs to tell which runtime can load it.
pub(crate) fn discover_detailed(project: &Path, data: &Path, protected: &Protected) -> Vec<Value> {
    discover_with(project, data, protected, true)
}
fn discover_with(project: &Path, data: &Path, protected: &Protected, detailed: bool) -> Vec<Value> {
    let mut out: Vec<(usize, Value)> = Vec::new();
    let mut seen = HashMap::new();
    for (priority, item) in items(roots(project, data, protected), protected, detailed) {
        let key = (
            item["type"].as_str().unwrap().to_owned(),
            item["name"].as_str().unwrap().to_owned(),
        );
        let index = *seen.entry(key).or_insert(out.len());
        if index == out.len() {
            out.push((priority, item));
        } else if priority < out[index].0 {
            out[index] = (priority, item);
        }
    }
    out.into_iter().map(|(_, item)| item).collect()
}
fn items(roots: Vec<Root>, protected: &Protected, detailed: bool) -> Vec<(usize, Value)> {
    let mut out = Vec::new();
    let mut visited = HashSet::new();
    for root in roots {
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
            if detailed {
                item["rootPath"] =
                    json!(std::path::absolute(&root.path).unwrap_or_else(|_| root.path.clone()));
                item["filePath"] =
                    json!(std::path::absolute(file).unwrap_or_else(|_| file.clone()));
                item["source"] = json!(SOURCES[root.priority]);
                item["readOnly"] = json!(root.scope == "bundled");
                item.as_object_mut().unwrap().remove("aliases");
            }
            out.push((root.priority, item));
        }
    }
    out
}

fn managed_roots(project: &Path, data: &Path, protected: &Protected) -> Vec<Root> {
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
    candidates.sort_by_key(|r| r.priority);
    candidates
}
const SOURCES: [&str; 13] = [
    "project-ppm",
    "project-claw",
    "project-codex",
    "project-claude",
    "project-agents",
    "env-var",
    "user-ppm",
    "user-claw",
    "user-codex",
    "user-claude",
    "user-antigravity",
    "user-plugin",
    "bundled",
];
pub(crate) fn managed_paths(project: &Path, data: &Path, protected: &Protected) -> Vec<PathBuf> {
    managed_roots(project, data, protected)
        .into_iter()
        .map(|r| r.path)
        .filter(|p| p.is_dir())
        .collect()
}
pub(crate) fn managed_list(project: &Path, data: &Path, protected: &Protected) -> Value {
    let mut winners = HashMap::<(String, String), usize>::new();
    let mut rows = Vec::<Value>::new();
    let mut stats = json!({"active":0,"project":0,"user":0,"bundled":0,"shadowed":0});
    for (_, mut item) in items(managed_roots(project, data, protected), protected, true) {
        let key = (
            item["type"].as_str().unwrap().to_owned(),
            item["name"].as_str().unwrap().to_owned(),
        );
        if let Some(i) = winners.get(&key) {
            let winner = &mut rows[*i];
            winner["overrides"] = json!(winner["overrides"].as_u64().unwrap_or(0) + 1);
            item["shadowed"] = json!(true);
            item["shadowedBy"] = json!({"name":winner["name"],"source":winner["source"]});
            stats["shadowed"] = json!(stats["shadowed"].as_u64().unwrap() + 1);
        } else {
            winners.insert(key, rows.len());
            item["shadowed"] = json!(false);
            for key in ["active", item["scope"].as_str().unwrap()] {
                stats[key] = json!(stats[key].as_u64().unwrap() + 1);
            }
        }
        rows.push(item);
    }
    let collator = icu_collator::Collator::try_new(Default::default(), Default::default()).unwrap();
    rows.sort_by(|a, b| {
        a["shadowed"]
            .as_bool()
            .cmp(&b["shadowed"].as_bool())
            .then_with(|| {
                collator.compare(a["name"].as_str().unwrap(), b["name"].as_str().unwrap())
            })
    });
    let groups: Vec<_> = ["skill", "agent", "command"]
        .into_iter()
        .filter_map(|kind| {
            let entries: Vec<_> = rows.iter().filter(|v| v["type"] == kind).collect();
            (!entries.is_empty()).then(|| json!({"type":kind,"items":entries}))
        })
        .collect();
    json!({"groups":groups,"stats":stats})
}
