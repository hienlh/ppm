//! `ppm skills` CLI command group (`b22b8718:src/cli/commands/skills-cmd.ts`,
//! `src/services/slash-discovery/*`, `src/shared/fuzzy-search.ts`):
//! `skills [--project <path>]`,
//! `skills list [--json] [--project <path>]`,
//! `skills search <query> [--json] [--project <path>]`,
//! `skills info <name> [--json] [--project <path>]`.

use super::{
    export::{resolve_path, user_home_dir},
    print_banner,
};
use crate::storage;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    path::{Path, PathBuf},
};

const BUILTIN_COMMANDS_JSON: &str = include_str!("../chat/builtin-commands.json");

const PROJECT_ECOSYSTEMS: [(&str, &str); 5] = [
    (".ppm", "project-ppm"),
    (".claw", "project-claw"),
    (".codex", "project-codex"),
    (".claude", "project-claude"),
    (".agents", "project-agents"),
];

const USER_ECOSYSTEMS: [(&str, &str); 7] = [
    (".ppm", "user-ppm"),
    (".claw", "user-claw"),
    (".codex", "user-codex"),
    (".claude", "user-claude"),
    (".gemini/antigravity", "user-antigravity"),
    (".gemini/antigravity/builtin", "user-antigravity"),
    (".gemini/config", "user-antigravity"),
];

const ORIGINS: [&str; 3] = ["skills", "commands", "agents"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SkillRoot {
    pub path: String,
    pub source: String,
    pub origin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct ShadowedBy {
    pub name: String,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SlashItem {
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub argument_hint: Option<String>,
    pub scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aliases: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handler: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SlashItemWithSource {
    #[serde(flatten)]
    pub item: SlashItem,
    pub source: String,
    pub root_path: String,
    pub file_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ShadowedItem {
    #[serde(flatten)]
    pub item: SlashItemWithSource,
    pub shadowed_by: ShadowedBy,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct DiscoveryResult {
    pub active: Vec<SlashItemWithSource>,
    pub shadowed: Vec<ShadowedItem>,
    pub roots: Vec<SkillRoot>,
}

fn source_priority(source: &str) -> u8 {
    match source {
        "project-ppm" => 0,
        "project-claw" => 1,
        "project-codex" => 2,
        "project-claude" => 3,
        "project-agents" => 4,
        "env-var" => 5,
        "user-ppm" => 6,
        "user-claw" => 7,
        "user-codex" => 8,
        "user-claude" => 9,
        "user-antigravity" => 10,
        "user-plugin" => 11,
        "bundled" => 12,
        _ => 13,
    }
}

fn source_to_scope(source: &str) -> &'static str {
    if source == "bundled" {
        "bundled"
    } else if source.starts_with("project-") || source == "env-var" {
        "project"
    } else {
        "user"
    }
}

fn is_dir(p: &Path) -> bool {
    fs::metadata(p).map(|m| m.is_dir()).unwrap_or(false)
}

fn add_root(
    roots: &mut Vec<SkillRoot>,
    seen: &mut HashSet<PathBuf>,
    base_path: &Path,
    origin: &str,
    source: &str,
    plugin_name: Option<&str>,
) {
    let full = resolve_path(base_path, Path::new(origin));
    if !is_dir(&full) {
        return;
    }
    if !seen.insert(full.clone()) {
        return;
    }
    roots.push(SkillRoot {
        path: full.to_string_lossy().into_owned(),
        source: source.to_owned(),
        origin: origin.to_owned(),
        plugin_name: plugin_name.map(str::to_owned),
    });
}

fn read_enabled_plugins(file_path: &Path) -> Map<String, Value> {
    let Ok(raw) = read_text_lossy(file_path) else {
        return Map::new();
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
        return Map::new();
    };
    parsed
        .get("enabledPlugins")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn load_disabled_plugin_keys(home: &Path, project_path: &Path) -> HashSet<String> {
    let mut merged = Map::new();
    for file in [
        home.join(".claude").join("settings.json"),
        project_path.join(".claude").join("settings.json"),
        project_path.join(".claude").join("settings.local.json"),
    ] {
        for (k, v) in read_enabled_plugins(&file) {
            merged.insert(k, v);
        }
    }
    merged
        .into_iter()
        .filter_map(|(k, v)| (v == Value::Bool(false)).then_some(k))
        .collect()
}

struct InstalledPlugin {
    key: Option<String>,
    path: PathBuf,
}

fn resolve_installed_plugins(plugins_dir: &Path) -> Vec<InstalledPlugin> {
    if let Ok(raw) = read_text_lossy(plugins_dir.join("installed_plugins.json")) {
        if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
            let mut installs = Vec::new();
            if let Some(plugins) = parsed.get("plugins").and_then(Value::as_object) {
                for (key, entries) in plugins {
                    for entry in entries.as_array().into_iter().flatten() {
                        if let Some(p) = entry.get("installPath").and_then(Value::as_str) {
                            let pb = PathBuf::from(p);
                            if is_dir(&pb) {
                                installs.push(InstalledPlugin {
                                    key: Some(key.clone()),
                                    path: pb,
                                });
                            }
                        }
                    }
                }
            }
            if !installs.is_empty() {
                return installs;
            }
        }
    }

    let Ok(entries) = fs::read_dir(plugins_dir) else {
        return Vec::new();
    };
    let mut fallback = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if is_dir(&path) && path.join(".claude-plugin").join("plugin.json").exists() {
            fallback.push(InstalledPlugin { key: None, path });
        }
    }
    fallback
}

fn resolve_plugin_name(plugin: &InstalledPlugin) -> String {
    if let Some(key) = &plugin.key {
        if let Some(prefix) = key.split('@').next().map(str::trim).filter(|s| !s.is_empty()) {
            return prefix.to_owned();
        }
    }
    if let Ok(raw) = read_text_lossy(plugin.path.join(".claude-plugin").join("plugin.json")) {
        if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
            if let Some(name) = parsed
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return name.to_owned();
            }
        }
    }
    plugin
        .path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_owned()
}

/// TS reads `<package root>/assets/skills`, never the working directory. The Rust counterpart is an
/// `assets/skills` folder beside the executable (or one or two levels up); a plain `cargo build`
/// or a copied binary has none, so the skill embedded in the executable is written to
/// `<PPM dir>/bundled-skills/skills` (only when missing or different) and used from there.
fn detect_bundled_skills_dir() -> Option<PathBuf> {
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            for rel in ["assets/skills", "../assets/skills", "../../assets/skills"] {
                let candidate = resolve_path(dir, Path::new(rel));
                if is_dir(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }
    let home = storage::data_home_path().ok()?;
    materialize_embedded_skills(&home)
}

/// A symlink, or on Windows any reparse point (junction, mount point).
fn is_link_like(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    let reparse = {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    };
    #[cfg(not(windows))]
    let reparse = false;
    meta.file_type().is_symlink() || reparse
}

/// Walks `rel` below `base`, creating each missing directory one level at a time and refusing any
/// level that is a link or not a directory, so nothing is ever written through a redirected path.
fn ensure_real_dirs(base: &Path, rel: &Path) -> Option<PathBuf> {
    let mut cur = base.to_path_buf();
    for part in rel.components() {
        cur.push(part);
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.is_dir() && !is_link_like(&meta) => {}
            Ok(_) => return None,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => fs::create_dir(&cur).ok()?,
            Err(_) => return None,
        }
    }
    Some(cur)
}

/// Replaces `dest` with `content` without following a link at `dest`: the bytes go to a new file
/// (`create_new` never follows a link either) beside it, which is renamed over `dest` — a rename
/// replaces a final symlink itself instead of writing through it.
fn publish_file(dest: &Path, content: &[u8]) -> Option<()> {
    use std::io::Write;
    let dir = dest.parent()?;
    let name = dest.file_name()?.to_string_lossy().into_owned();
    for attempt in 0..16u32 {
        let tmp = dir.join(format!(".{name}.tmp-{}-{attempt}", std::process::id()));
        let mut file = match fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        };
        let written = file.write_all(content).and_then(|()| file.sync_all());
        drop(file);
        if written.is_err() || fs::rename(&tmp, dest).is_err() {
            let _ = fs::remove_file(&tmp);
            return None;
        }
        return Some(());
    }
    None
}

/// Writes the embedded `ppm` skill under `<home>/bundled-skills/skills/ppm`, leaving regular files
/// that already match alone. Returns the skills root, or `None` when a directory on the way is a
/// link or the files cannot be written (the skill is then simply not listed, as when TS has no
/// assets).
fn materialize_embedded_skills(home: &Path) -> Option<PathBuf> {
    // The PPM dir itself is trusted (`data_home_path` validated it, and users may link it);
    // only what is below it is checked level by level.
    storage::platform_win::create_private_dir_all(home).ok()?;
    let root = ensure_real_dirs(home, Path::new("bundled-skills/skills"))?;
    for (rel, content) in super::export::BUNDLED_SKILL_FILES {
        let rel = Path::new(rel);
        let dir = ensure_real_dirs(&root, &Path::new("ppm").join(rel.parent()?.to_path_buf()))?;
        let dest = dir.join(rel.file_name()?);
        let current_matches = fs::symlink_metadata(&dest)
            .is_ok_and(|m| m.is_file() && !is_link_like(&m))
            && fs::read(&dest).is_ok_and(|b| b == content.as_bytes());
        if !current_matches {
            publish_file(&dest, content.as_bytes())?;
        }
    }
    Some(root)
}

/// TS `readFileSync(path, "utf-8")`: invalid bytes become U+FFFD instead of failing the read.
fn read_text_lossy(path: impl AsRef<Path>) -> std::io::Result<String> {
    fs::read(path).map(|b| String::from_utf8_lossy(&b).into_owned())
}

pub(crate) struct DiscoverEnv<'a> {
    pub cwd: &'a Path,
    pub home: &'a Path,
    pub ppm_skills_dir: Option<&'a str>,
    pub claude_config_dir: Option<&'a str>,
    pub bundled_skills_dir: Option<&'a Path>,
}

/// Discovers skill/command/agent roots matching `b22b8718:src/services/slash-discovery/discover-skill-roots.ts`.
pub(crate) fn discover_skill_roots_with(
    project_path: &Path,
    provider_id: Option<&str>,
    d_env: &DiscoverEnv<'_>,
) -> Vec<SkillRoot> {
    let mut roots = Vec::new();
    let mut seen = HashSet::new();
    let project_resolved = resolve_path(d_env.cwd, project_path);

    // 1. Walk ancestors from projectPath upward, stopping at git root boundary.
    let mut current = project_resolved.clone();
    while current.parent().is_some() {
        for (dir, source) in PROJECT_ECOSYSTEMS {
            let base = resolve_path(&current, Path::new(dir));
            for origin in ORIGINS {
                add_root(&mut roots, &mut seen, &base, origin, source, None);
            }
        }
        if is_dir(&current.join(".git")) {
            break;
        }
        let Some(parent) = current.parent().map(Path::to_path_buf) else {
            break;
        };
        if parent == current {
            break;
        }
        current = parent;
    }

    // 2. Environment variable roots.
    if let Some(ppm_skills_dir) = d_env.ppm_skills_dir.filter(|s| !s.is_empty()) {
        let resolved = resolve_path(d_env.cwd, Path::new(ppm_skills_dir));
        if is_dir(&resolved) && seen.insert(resolved.clone()) {
            roots.push(SkillRoot {
                path: resolved.to_string_lossy().into_owned(),
                source: "env-var".to_owned(),
                origin: "skills".to_owned(),
                plugin_name: None,
            });
        }
    }
    if let Some(claude_cfg) = d_env.claude_config_dir.filter(|s| !s.is_empty()) {
        let base = resolve_path(d_env.cwd, Path::new(claude_cfg));
        for origin in ORIGINS {
            add_root(&mut roots, &mut seen, &base, origin, "env-var", None);
        }
    }

    // 3. User-global ecosystem roots.
    for (dir, source) in USER_ECOSYSTEMS {
        let base = resolve_path(d_env.home, Path::new(dir));
        for origin in ORIGINS {
            add_root(&mut roots, &mut seen, &base, origin, source, None);
        }
    }

    // 4. Installed Claude Code plugins.
    let plugins_dir = resolve_path(d_env.home, Path::new(".claude/plugins"));
    if is_dir(&plugins_dir) {
        let disabled = load_disabled_plugin_keys(d_env.home, &project_resolved);
        for plugin in resolve_installed_plugins(&plugins_dir) {
            if plugin
                .key
                .as_deref()
                .is_some_and(|k| disabled.contains(k))
            {
                continue;
            }
            let plugin_name = resolve_plugin_name(&plugin);
            for origin in ORIGINS {
                add_root(
                    &mut roots,
                    &mut seen,
                    &plugin.path,
                    origin,
                    "user-plugin",
                    Some(&plugin_name),
                );
            }
        }
    }

    // 5. Bundled skills root (if present on disk).
    if let Some(bundled) = d_env.bundled_skills_dir {
        let resolved = resolve_path(d_env.cwd, bundled);
        if is_dir(&resolved) && seen.insert(resolved.clone()) {
            roots.push(SkillRoot {
                path: resolved.to_string_lossy().into_owned(),
                source: "bundled".to_owned(),
                origin: "skills".to_owned(),
                plugin_name: None,
            });
        }
    }

    if provider_id == Some("claude") {
        roots.retain(|r| r.source != "project-agents" && r.source != "user-antigravity");
    }
    roots
}

fn coerce_yaml_str(val: Option<&Value>) -> Option<String> {
    match val? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn coerce_tool_list(val: Option<&Value>) -> Option<Vec<String>> {
    match val? {
        Value::Array(arr) => {
            let items: Vec<String> = arr
                .iter()
                .filter_map(|v| coerce_yaml_str(Some(v)).filter(|s| !s.is_empty()))
                .collect();
            Some(items)
        }
        Value::String(s) => {
            let parts: Vec<String> = s
                .split(',')
                .map(|p| p.trim().to_owned())
                .filter(|p| !p.is_empty())
                .collect();
            (!parts.is_empty()).then_some(parts)
        }
        _ => None,
    }
}

/// Parses YAML frontmatter matching `skill-loader.ts:parseFrontmatter` (`/^---\r?\n([\s\S]*?)\r?\n---/`).
fn parse_frontmatter(content: &str) -> Map<String, Value> {
    let rest = if let Some(r) = content.strip_prefix("---\r\n") {
        r
    } else if let Some(r) = content.strip_prefix("---\n") {
        r
    } else {
        return Map::new();
    };

    let bytes = rest.as_bytes();
    let mut end = None;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let after_nl = &rest[i + 1..];
            if after_nl.starts_with("---") {
                let block_end = if i > 0 && bytes[i - 1] == b'\r' {
                    i - 1
                } else {
                    i
                };
                end = Some(block_end);
                break;
            }
        }
        i += 1;
    }

    let Some(block_end) = end else {
        return Map::new();
    };
    let yaml_block = &rest[..block_end];
    if yaml_block.is_empty() {
        return Map::new();
    }
    match serde_yaml_ng::from_str::<Value>(yaml_block) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

fn walk_dir_files(
    dir: &Path,
    boundary: &Path,
    visited: &mut HashSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) {
    let resolved = resolve_path(boundary, dir);
    if !visited.insert(resolved.clone()) {
        return;
    }
    if resolved != boundary && !resolved.starts_with(boundary) {
        return;
    }
    let Ok(read_dir) = fs::read_dir(&resolved) else {
        return;
    };
    let mut entries: Vec<PathBuf> = read_dir.flatten().map(|e| e.path()).collect();
    entries.sort();
    for full in entries {
        let Ok(meta) = fs::metadata(&full) else {
            continue;
        };
        if meta.is_dir() {
            walk_dir_files(&full, boundary, visited, out);
        } else if meta.is_file() {
            out.push(full);
        }
    }
}

fn rel_posix(root: &Path, target: &Path) -> String {
    let Ok(rel) = target.strip_prefix(root) else {
        return String::new();
    };
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn qualify_name(
    plugin_name: Option<&str>,
    path_name: &str,
    declared: Option<&str>,
    prefer_declared: bool,
) -> (String, Option<Vec<String>>) {
    let Some(plugin) = plugin_name else {
        return (declared.unwrap_or(path_name).to_owned(), None);
    };
    if prefer_declared {
        let suffix = declared.filter(|s| !s.is_empty()).unwrap_or(path_name);
        return if suffix.is_empty() {
            (String::new(), None)
        } else {
            (format!("{plugin}:{suffix}"), None)
        };
    }
    let suffix = if !path_name.is_empty() {
        path_name
    } else {
        declared.unwrap_or("")
    };
    if suffix.is_empty() {
        return (String::new(), None);
    }
    let name = format!("{plugin}:{suffix}");
    let aliases = declared
        .filter(|d| !d.is_empty() && *d != name)
        .map(|d| vec![d.to_owned()]);
    (name, aliases)
}

fn load_items_from_root(root: &SkillRoot) -> Vec<SlashItemWithSource> {
    let root_path = PathBuf::from(&root.path);
    if !root_path.exists() {
        return Vec::new();
    }
    let scope = source_to_scope(&root.source).to_owned();
    let mut files = Vec::new();
    walk_dir_files(&root_path, &root_path, &mut HashSet::new(), &mut files);

    let mut items = Vec::new();
    match root.origin.as_str() {
        "commands" => {
            for file in files {
                if !file.to_string_lossy().ends_with(".md") {
                    continue;
                }
                let Ok(content) = read_text_lossy(&file) else {
                    continue;
                };
                let meta = parse_frontmatter(&content);
                let rel = rel_posix(&root_path, &file);
                let path_name = rel.strip_suffix(".md").unwrap_or(&rel);
                let declared = coerce_yaml_str(meta.get("name"));
                let (name, aliases) =
                    qualify_name(root.plugin_name.as_deref(), path_name, declared.as_deref(), false);
                if name.is_empty() {
                    continue;
                }
                items.push(SlashItemWithSource {
                    item: SlashItem {
                        kind: "command".to_owned(),
                        name,
                        description: coerce_yaml_str(meta.get("description")).unwrap_or_default(),
                        argument_hint: coerce_yaml_str(meta.get("argument-hint")),
                        scope: scope.clone(),
                        category: None,
                        aliases,
                        model: None,
                        tools: None,
                        handler: None,
                    },
                    source: root.source.clone(),
                    root_path: root.path.clone(),
                    file_path: file.to_string_lossy().into_owned(),
                });
            }
        }
        "agents" => {
            for file in files {
                if !file.to_string_lossy().ends_with(".md") {
                    continue;
                }
                let Ok(content) = read_text_lossy(&file) else {
                    continue;
                };
                let meta = parse_frontmatter(&content);
                let rel = rel_posix(&root_path, &file);
                let path_name = rel.strip_suffix(".md").unwrap_or(&rel);
                let declared = coerce_yaml_str(meta.get("name"));
                let (name, _) =
                    qualify_name(root.plugin_name.as_deref(), path_name, declared.as_deref(), true);
                if name.is_empty() {
                    continue;
                }
                items.push(SlashItemWithSource {
                    item: SlashItem {
                        kind: "agent".to_owned(),
                        name,
                        description: coerce_yaml_str(meta.get("description")).unwrap_or_default(),
                        argument_hint: None,
                        scope: scope.clone(),
                        category: None,
                        aliases: None,
                        model: coerce_yaml_str(meta.get("model")),
                        tools: coerce_tool_list(meta.get("tools")),
                        handler: None,
                    },
                    source: root.source.clone(),
                    root_path: root.path.clone(),
                    file_path: file.to_string_lossy().into_owned(),
                });
            }
        }
        _ => {
            // "skills": Pass 1 = SKILL.md directories; Pass 2 (project/env only) = loose .md files.
            let strict_mode = scope == "user" || scope == "bundled";
            let mut dirs_with_skill_md = HashSet::<PathBuf>::new();

            for file in &files {
                if file.file_name().and_then(|s| s.to_str()) != Some("SKILL.md") {
                    continue;
                }
                let Ok(content) = read_text_lossy(file) else {
                    continue;
                };
                let meta = parse_frontmatter(&content);
                let Some(skill_dir) = file.parent().map(Path::to_path_buf) else {
                    continue;
                };
                dirs_with_skill_md.insert(skill_dir.clone());
                let path_name = rel_posix(&root_path, &skill_dir);
                let declared = coerce_yaml_str(meta.get("name"));
                let (name, aliases) = qualify_name(
                    root.plugin_name.as_deref(),
                    &path_name,
                    declared.as_deref(),
                    false,
                );
                if name.is_empty() {
                    continue;
                }
                items.push(SlashItemWithSource {
                    item: SlashItem {
                        kind: "skill".to_owned(),
                        name,
                        description: coerce_yaml_str(meta.get("description")).unwrap_or_default(),
                        argument_hint: coerce_yaml_str(meta.get("argument-hint")),
                        scope: scope.clone(),
                        category: None,
                        aliases,
                        model: None,
                        tools: None,
                        handler: None,
                    },
                    source: root.source.clone(),
                    root_path: root.path.clone(),
                    file_path: file.to_string_lossy().into_owned(),
                });
            }

            if !strict_mode {
                for file in &files {
                    let is_md = file.to_string_lossy().ends_with(".md");
                    let is_skill_md =
                        file.file_name().and_then(|s| s.to_str()) == Some("SKILL.md");
                    if !is_md || is_skill_md {
                        continue;
                    }
                    let mut inside_skill_dir = false;
                    let mut anc = file.parent().map(Path::to_path_buf);
                    while let Some(dir) = anc {
                        if dir == root_path || !dir.starts_with(&root_path) {
                            break;
                        }
                        if dirs_with_skill_md.contains(&dir) {
                            inside_skill_dir = true;
                            break;
                        }
                        anc = dir.parent().map(Path::to_path_buf);
                    }
                    if inside_skill_dir {
                        continue;
                    }
                    let Ok(content) = read_text_lossy(file) else {
                        continue;
                    };
                    let meta = parse_frontmatter(&content);
                    let rel = rel_posix(&root_path, file);
                    let path_name = rel.strip_suffix(".md").unwrap_or(&rel);
                    let declared = coerce_yaml_str(meta.get("name"));
                    let (name, aliases) = qualify_name(
                        root.plugin_name.as_deref(),
                        path_name,
                        declared.as_deref(),
                        false,
                    );
                    if name.is_empty() {
                        continue;
                    }
                    items.push(SlashItemWithSource {
                        item: SlashItem {
                            kind: "skill".to_owned(),
                            name,
                            description: coerce_yaml_str(meta.get("description"))
                                .unwrap_or_default(),
                            argument_hint: coerce_yaml_str(meta.get("argument-hint")),
                            scope: scope.clone(),
                            category: None,
                            aliases,
                            model: None,
                            tools: None,
                            handler: None,
                        },
                        source: root.source.clone(),
                        root_path: root.path.clone(),
                        file_path: file.to_string_lossy().into_owned(),
                    });
                }
            }
        }
    }
    items
}

fn resolve_overrides(items: Vec<SlashItemWithSource>, roots: Vec<SkillRoot>) -> DiscoveryResult {
    let mut order: Vec<(String, String)> = Vec::new();
    let mut groups: HashMap<(String, String), Vec<SlashItemWithSource>> = HashMap::new();
    for item in items {
        let key = (item.item.kind.clone(), item.item.name.clone());
        let entry = groups.entry(key.clone()).or_insert_with(|| {
            order.push(key);
            Vec::new()
        });
        entry.push(item);
    }

    let mut active = Vec::new();
    let mut shadowed = Vec::new();
    for key in order {
        let Some(mut group) = groups.remove(&key) else {
            continue;
        };
        group.sort_by_key(|i| source_priority(&i.source));
        let mut iter = group.into_iter();
        let Some(winner) = iter.next() else {
            continue;
        };
        let winner_name = winner.item.name.clone();
        let winner_source = winner.source.clone();
        active.push(winner);
        for loser in iter {
            shadowed.push(ShadowedItem {
                item: loser,
                shadowed_by: ShadowedBy {
                    name: winner_name.clone(),
                    source: winner_source.clone(),
                },
            });
        }
    }
    DiscoveryResult {
        active,
        shadowed,
        roots,
    }
}

fn builtin_slash_items() -> Vec<SlashItemWithSource> {
    let builtins: Vec<SlashItem> =
        serde_json::from_str(BUILTIN_COMMANDS_JSON).unwrap_or_default();
    builtins
        .into_iter()
        .map(|item| SlashItemWithSource {
            item,
            source: "bundled".to_owned(),
            root_path: String::new(),
            file_path: String::new(),
        })
        .collect()
}

pub(crate) fn list_slash_items_detailed_with(
    project_path: &Path,
    provider_id: Option<&str>,
    d_env: &DiscoverEnv<'_>,
) -> DiscoveryResult {
    let roots = discover_skill_roots_with(project_path, provider_id, d_env);
    let raw_items: Vec<SlashItemWithSource> =
        roots.iter().flat_map(load_items_from_root).collect();
    let mut result = resolve_overrides(raw_items, roots);
    let mut active = builtin_slash_items();
    active.extend(result.active);
    result.active = active;
    result
}

fn list_slash_items_detailed(project_path: &Path, provider_id: Option<&str>) -> DiscoveryResult {
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let home = user_home_dir();
    let ppm_skills_dir = env::var("PPM_SKILLS_DIR").ok();
    let claude_config_dir = env::var("CLAUDE_CONFIG_DIR").ok();
    let bundled = detect_bundled_skills_dir();
    let d_env = DiscoverEnv {
        cwd: &cwd,
        home: &home,
        ppm_skills_dir: ppm_skills_dir.as_deref(),
        claude_config_dir: claude_config_dir.as_deref(),
        bundled_skills_dir: bundled.as_deref(),
    };
    list_slash_items_detailed_with(project_path, provider_id, &d_env)
}

fn levenshtein_u16(a: &[u16], b: &[u16]) -> usize {
    if a == b {
        return 0;
    }
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0usize; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (curr[j] + 1).min(prev[j + 1] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

/// Exact match to `b22b8718:src/shared/fuzzy-search.ts:scoreFuzzy`.
pub(crate) fn score_fuzzy(query: &str, candidate: &str) -> Option<(i32, usize)> {
    let lq: Vec<u16> = query.to_lowercase().encode_utf16().collect();
    let lc: Vec<u16> = candidate.to_lowercase().encode_utf16().collect();

    if lq.is_empty() {
        return Some((0, 0));
    }
    if lc.starts_with(&lq) {
        return Some((0, 0));
    }
    if let Some(pos) = lc.windows(lq.len()).position(|w| w == lq.as_slice()) {
        return Some((1, pos));
    }
    let max_dist = ((lq.len() as f64 * 0.4).floor() as usize).max(2);
    let slice_len = lc.len().min(lq.len() + max_dist);
    let dist = levenshtein_u16(&lq, &lc[..slice_len]);
    (dist <= max_dist).then_some((2, dist))
}

/// Exact match to `b22b8718:src/shared/fuzzy-search.ts:searchFuzzy` (with `recentNames = []`).
pub(crate) fn search_slash_items(items: Vec<SlashItem>, query: &str, limit: usize) -> Vec<SlashItem> {
    if query.is_empty() {
        return items;
    }
    // Cap query to 50 UTF-16 code units matching JS `query.slice(0, 50)`.
    let q_units: Vec<u16> = query.encode_utf16().take(50).collect();
    let q = String::from_utf16_lossy(&q_units);

    let mut scored: Vec<(i32, usize, SlashItem)> = Vec::new();
    for item in items {
        let name_score = score_fuzzy(&q, &item.name);
        let desc_score = score_fuzzy(&q, &item.description);
        let best = [name_score, desc_score]
            .into_iter()
            .flatten()
            .min();
        if let Some((rank, distance)) = best {
            scored.push((rank, distance, item));
        }
    }

    let collator = icu_collator::Collator::try_new(Default::default(), Default::default()).ok();
    scored.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| match &collator {
                Some(c) => c.compare(&a.2.name, &b.2.name),
                None => a.2.name.cmp(&b.2.name),
            })
    });
    scored.into_iter().take(limit).map(|(_, _, i)| i).collect()
}

fn is_help_flag(args: &[String]) -> bool {
    args.iter().any(|a| a == "-h" || a == "--help")
}

fn print_skills_help() {
    println!(
        "Usage: ppm skills [options] [command]\n\n\
         Manage and inspect discovered skills & commands\n\n\
         Options:\n\
         \x20 --project <path>  Project path\n\
         \x20 -h, --help        display help for command\n\n\
         Commands:\n\
         \x20 list [options]              List all discovered skills and commands\n\
         \x20 search [options] <query>    Fuzzy search skills and commands\n\
         \x20 info [options] <name>       Show detailed info for a specific skill\n\
         \x20 help [command]              display help for command"
    );
}

fn print_skills_list_help() {
    println!(
        "Usage: ppm skills list [options]\n\n\
         List all discovered skills and commands\n\n\
         Options:\n\
         \x20 --json            JSON output\n\
         \x20 --project <path>  Project path\n\
         \x20 -h, --help        display help for command"
    );
}

fn print_skills_search_help() {
    println!(
        "Usage: ppm skills search [options] <query>\n\n\
         Fuzzy search skills and commands\n\n\
         Options:\n\
         \x20 --json            JSON output\n\
         \x20 --project <path>  Project path\n\
         \x20 -h, --help        display help for command"
    );
}

fn print_skills_info_help() {
    println!(
        "Usage: ppm skills info [options] <name>\n\n\
         Show detailed info for a specific skill\n\n\
         Options:\n\
         \x20 --json            JSON output\n\
         \x20 --project <path>  Project path\n\
         \x20 -h, --help        display help for command"
    );
}

fn pad_right_utf16(s: &str, width: usize) -> String {
    let len = s.encode_utf16().count();
    if len >= width {
        s.to_owned()
    } else {
        format!("{s}{}", " ".repeat(width - len))
    }
}

fn run_list_action(project_path: &Path, json_mode: bool) {
    if !json_mode {
        print_banner();
    }
    let result = list_slash_items_detailed(project_path, None);
    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(&result).unwrap_or_else(|_| "{}".into())
        );
        return;
    }

    if !result.roots.is_empty() {
        println!("\nSkill Roots:");
        for root in &result.roots {
            println!("  {}  ({})", root.path, root.source);
        }
    }

    let skills_count = result
        .active
        .iter()
        .filter(|i| i.item.kind == "skill")
        .count();
    let commands_count = result
        .active
        .iter()
        .filter(|i| i.item.kind == "command")
        .count();
    let builtins_count = result
        .active
        .iter()
        .filter(|i| i.item.kind == "builtin")
        .count();
    println!(
        "\n{skills_count} skills, {commands_count} commands, {builtins_count} built-in ({} shadowed)\n",
        result.shadowed.len()
    );

    let non_builtin: Vec<&SlashItemWithSource> = result
        .active
        .iter()
        .filter(|i| i.item.kind != "builtin")
        .collect();
    if !non_builtin.is_empty() {
        let name_w = non_builtin
            .iter()
            .map(|i| i.item.name.encode_utf16().count())
            .max()
            .unwrap_or(0)
            .max(4);
        let type_w = 7usize;
        let src_w = non_builtin
            .iter()
            .map(|i| i.source.encode_utf16().count())
            .max()
            .unwrap_or(0)
            .max(6);
        println!(
            "  {}  {}  {}  Description",
            pad_right_utf16("Name", name_w),
            pad_right_utf16("Type", type_w),
            pad_right_utf16("Source", src_w),
        );
        println!(
            "  {}  {}  {}  {}",
            "-".repeat(name_w),
            "-".repeat(type_w),
            "-".repeat(src_w),
            "-".repeat(20),
        );
        for entry in non_builtin {
            let type_label = if entry.item.kind == "skill" {
                "skill"
            } else {
                "command"
            };
            println!(
                "  {}  {}  {}  {}",
                pad_right_utf16(&entry.item.name, name_w),
                pad_right_utf16(type_label, type_w),
                pad_right_utf16(&entry.source, src_w),
                entry.item.description,
            );
        }
    }

    if !result.shadowed.is_empty() {
        println!("\nShadowed:");
        for s in &result.shadowed {
            println!(
                "  {}  [{}]  {}  ← shadowed by {}",
                s.item.item.name, s.item.item.kind, s.item.source, s.shadowed_by.source
            );
        }
    }
    println!();
}

pub(super) fn cmd_skills(args: &[String]) {
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    // Parse parent options (`--project <path>`) before an optional subcommand.
    let mut parent_project: Option<String> = None;
    let mut idx = 0usize;
    while idx < args.len() {
        let arg = args[idx].as_str();
        match arg {
            "-h" | "--help" => {
                print_skills_help();
                return;
            }
            "--project" => {
                let Some(v) = args.get(idx + 1) else {
                    eprintln!("error: option '--project <path>' argument missing");
                    std::process::exit(1);
                };
                parent_project = Some(v.clone());
                idx += 2;
            }
            other if other.starts_with("--project=") => {
                parent_project = Some(other["--project=".len()..].to_owned());
                idx += 1;
            }
            other if other.starts_with('-') => {
                eprintln!("error: unknown option '{other}'");
                std::process::exit(1);
            }
            _ => break,
        }
    }

    let rest = &args[idx..];
    let Some(sub) = rest.first().map(String::as_str) else {
        // Default action: `ppm skills [--project <path>]` -> human list.
        let project = parent_project.map(PathBuf::from).unwrap_or(cwd);
        run_list_action(&project, false);
        return;
    };

    let sub_args = &rest[1..];
    match sub {
        "help" => match sub_args.first().map(String::as_str) {
            Some("list") => print_skills_list_help(),
            Some("search") => print_skills_search_help(),
            Some("info") => print_skills_info_help(),
            _ => print_skills_help(),
        },
        "list" => {
            if is_help_flag(sub_args) {
                print_skills_list_help();
                return;
            }
            let mut json_mode = false;
            let mut i = 0;
            while i < sub_args.len() {
                match sub_args[i].as_str() {
                    "--json" => json_mode = true,
                    "--project" => {
                        let Some(v) = sub_args.get(i + 1) else {
                            eprintln!("error: option '--project <path>' argument missing");
                            std::process::exit(1);
                        };
                        // The value is read (and required) but not used: see the note below.
                        let _ = v;
                        i += 1;
                    }
                    other if other.starts_with("--project=") => {}
                    other if other.starts_with('-') => {
                        eprintln!("error: unknown option '{other}'");
                        std::process::exit(1);
                    }
                    other => {
                        eprintln!("error: too many arguments for 'list'. Expected 0 arguments but got '{other}'.");
                        std::process::exit(1);
                    }
                }
                i += 1;
            }
            // TS `{ ...skills.opts(), ...opts }`: the parent `skills --project` consumes the flag wherever it
            // stands and the subcommand's own default (`process.cwd()`) wins the merge, so a subcommand
            // always reads the working directory. Only bare `ppm skills --project X` honours X.
            let project = cwd.clone();
            run_list_action(&project, json_mode);
        }
        "search" => {
            if is_help_flag(sub_args) {
                print_skills_search_help();
                return;
            }
            let mut json_mode = false;
            let mut positionals: Vec<String> = Vec::new();
            let mut i = 0;
            while i < sub_args.len() {
                match sub_args[i].as_str() {
                    "--json" => json_mode = true,
                    "--project" => {
                        let Some(v) = sub_args.get(i + 1) else {
                            eprintln!("error: option '--project <path>' argument missing");
                            std::process::exit(1);
                        };
                        // The value is read (and required) but not used: see the note below.
                        let _ = v;
                        i += 1;
                    }
                    other if other.starts_with("--project=") => {}
                    other if other.starts_with('-') => {
                        eprintln!("error: unknown option '{other}'");
                        std::process::exit(1);
                    }
                    other => positionals.push(other.to_owned()),
                }
                i += 1;
            }
            let Some(query) = positionals.first() else {
                eprintln!("error: missing required argument 'query'");
                std::process::exit(1);
            };
            if positionals.len() > 1 {
                eprintln!(
                    "error: too many arguments for 'search'. Expected 1 arguments but got {}.",
                    positionals.len()
                );
                std::process::exit(1);
            }
            if !json_mode {
                print_banner();
            }
            let project = cwd.clone();
            // TS `skills search` calls `listSlashItems(project)` which defaults to `providerId = "claude"`.
            let detailed = list_slash_items_detailed(&project, Some("claude"));
            let flat: Vec<SlashItem> = detailed.active.into_iter().map(|i| i.item).collect();
            let results = search_slash_items(flat, query, 20);
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&results).unwrap_or_else(|_| "[]".into())
                );
                return;
            }
            if results.is_empty() {
                println!("No matches for \"{query}\"");
                return;
            }
            println!("\nSearch results for \"{query}\" ({} matches)\n", results.len());
            for item in results {
                let type_label = match item.kind.as_str() {
                    "builtin" => "builtin",
                    "skill" => "skill",
                    _ => "command",
                };
                println!("  /{}  [{type_label}]  {}", item.name, item.description);
            }
            println!();
        }
        "info" => {
            if is_help_flag(sub_args) {
                print_skills_info_help();
                return;
            }
            let mut json_mode = false;
            let mut positionals: Vec<String> = Vec::new();
            let mut i = 0;
            while i < sub_args.len() {
                match sub_args[i].as_str() {
                    "--json" => json_mode = true,
                    "--project" => {
                        let Some(v) = sub_args.get(i + 1) else {
                            eprintln!("error: option '--project <path>' argument missing");
                            std::process::exit(1);
                        };
                        // The value is read (and required) but not used: see the note below.
                        let _ = v;
                        i += 1;
                    }
                    other if other.starts_with("--project=") => {}
                    other if other.starts_with('-') => {
                        eprintln!("error: unknown option '{other}'");
                        std::process::exit(1);
                    }
                    other => positionals.push(other.to_owned()),
                }
                i += 1;
            }
            let Some(name) = positionals.first() else {
                eprintln!("error: missing required argument 'name'");
                std::process::exit(1);
            };
            if positionals.len() > 1 {
                eprintln!(
                    "error: too many arguments for 'info'. Expected 1 arguments but got {}.",
                    positionals.len()
                );
                std::process::exit(1);
            }
            if !json_mode {
                print_banner();
            }
            let project = cwd.clone();
            let result = list_slash_items_detailed(&project, None);
            if let Some(item) = result.active.iter().find(|i| i.item.name == *name) {
                if json_mode {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(item).unwrap_or_else(|_| "{}".into())
                    );
                    return;
                }
                let path_str = if item.file_path.is_empty() {
                    "(built-in)"
                } else {
                    item.file_path.as_str()
                };
                let desc_str = if item.item.description.is_empty() {
                    "(none)"
                } else {
                    item.item.description.as_str()
                };
                println!("\n/{}", item.item.name);
                println!("  Type:        {}", item.item.kind);
                println!("  Source:      {}", item.source);
                println!("  Scope:       {}", item.item.scope);
                println!("  Path:        {path_str}");
                println!("  Description: {desc_str}");
                println!();
                return;
            }
            if let Some(sh) = result.shadowed.iter().find(|i| i.item.item.name == *name) {
                if json_mode {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(sh).unwrap_or_else(|_| "{}".into())
                    );
                    return;
                }
                let path_str = if sh.item.file_path.is_empty() {
                    "(built-in)"
                } else {
                    sh.item.file_path.as_str()
                };
                let desc_str = if sh.item.item.description.is_empty() {
                    "(none)"
                } else {
                    sh.item.item.description.as_str()
                };
                println!("\n/{}", sh.item.item.name);
                println!("  Type:        {}", sh.item.item.kind);
                println!("  Source:      {}", sh.item.source);
                println!("  Scope:       {}", sh.item.item.scope);
                println!("  Path:        {path_str}");
                println!("  Description: {desc_str}");
                println!("  Shadowed by: {}", sh.shadowed_by.source);
                println!();
                return;
            }
            eprintln!("✗ Skill \"{name}\" not found");
            std::process::exit(1);
        }
        other => {
            eprintln!("error: unknown command '{other}'");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_resolves_priority_overrides_and_claude_provider_filter() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let project = dir.path().join("proj");
        fs::create_dir_all(project.join(".git")).unwrap();

        // Same skill `deploy` in project-ppm (priority 0) and user-claude (priority 9)
        fs::create_dir_all(project.join(".ppm/skills/deploy")).unwrap();
        fs::write(
            project.join(".ppm/skills/deploy/SKILL.md"),
            "---\nname: deploy\ndescription: Project deploy\n---\nbody\n",
        )
        .unwrap();
        fs::create_dir_all(home.join(".claude/skills/deploy")).unwrap();
        fs::write(
            home.join(".claude/skills/deploy/SKILL.md"),
            "---\nname: deploy\ndescription: User deploy\n---\nbody\n",
        )
        .unwrap();

        // Agents-only skill in `.agents/skills` (excluded when providerId == "claude")
        fs::create_dir_all(project.join(".agents/skills/codex-only")).unwrap();
        fs::write(
            project.join(".agents/skills/codex-only/SKILL.md"),
            "---\nname: codex-only\ndescription: Agents skill\n---\n",
        )
        .unwrap();

        // Relaxed loose .md in project vs strict user root
        fs::write(
            project.join(".ppm/skills/quick-note.md"),
            "---\ndescription: Loose project skill\n---\n",
        )
        .unwrap();
        fs::write(
            home.join(".claude/skills/ignored-loose.md"),
            "---\ndescription: Should be ignored in strict user root\n---\n",
        )
        .unwrap();

        let d_env = DiscoverEnv {
            cwd: &project,
            home: &home,
            ppm_skills_dir: None,
            claude_config_dir: None,
            bundled_skills_dir: None,
        };
        let all = list_slash_items_detailed_with(&project, None, &d_env);
        let winner = all
            .active
            .iter()
            .find(|i| i.item.name == "deploy")
            .expect("deploy active");
        assert_eq!(winner.source, "project-ppm");
        assert_eq!(winner.item.description, "Project deploy");

        let loser = all
            .shadowed
            .iter()
            .find(|i| i.item.item.name == "deploy")
            .expect("deploy shadowed");
        assert_eq!(loser.item.source, "user-claude");
        assert_eq!(loser.shadowed_by.source, "project-ppm");

        assert!(all.active.iter().any(|i| i.item.name == "codex-only"));
        assert!(all.active.iter().any(|i| i.item.name == "quick-note"));
        assert!(!all.active.iter().any(|i| i.item.name == "ignored-loose"));
        assert!(all
            .active
            .iter()
            .any(|i| i.item.kind == "builtin" && i.item.name == "skills"));

        // Claude provider filter excludes project-agents and user-antigravity
        let claude_only = list_slash_items_detailed_with(&project, Some("claude"), &d_env);
        assert!(!claude_only.active.iter().any(|i| i.item.name == "codex-only"));
    }

    #[test]
    fn a_command_with_an_invalid_utf8_body_is_still_listed() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let project = dir.path().join("proj");
        fs::create_dir_all(project.join(".claude/commands")).unwrap();
        // TS `readFileSync(..., "utf-8")` replaces the 0xff byte and keeps the frontmatter.
        let mut body = b"---\ndescription: Demo command\n---\nbody ".to_vec();
        body.push(0xff);
        fs::write(project.join(".claude/commands/demo.md"), body).unwrap();

        let d_env = DiscoverEnv {
            cwd: &project,
            home: &home,
            ppm_skills_dir: None,
            claude_config_dir: None,
            bundled_skills_dir: None,
        };
        let all = list_slash_items_detailed_with(&project, None, &d_env);
        let demo = all
            .active
            .iter()
            .find(|i| i.item.name == "demo")
            .expect("demo listed despite the invalid byte");
        assert_eq!(demo.item.description, "Demo command");
        assert!(read_text_lossy(&project.join(".claude/commands/demo.md"))
            .unwrap()
            .ends_with("body \u{fffd}"));
    }

    #[test]
    fn the_embedded_ppm_skill_is_written_once_and_listed_as_bundled() {
        let dir = tempfile::tempdir().unwrap();
        let ppm_home = dir.path().join("ppm-home");
        fs::create_dir_all(&ppm_home).unwrap();
        let root = ppm_home.join("bundled-skills/skills");
        let got = materialize_embedded_skills(&ppm_home).expect("written");
        assert_eq!(got, root);
        for (rel, content) in super::super::export::BUNDLED_SKILL_FILES {
            assert_eq!(fs::read_to_string(root.join("ppm").join(rel)).unwrap(), content);
        }
        // A changed file is repaired, a matching one is left alone.
        fs::write(root.join("ppm/SKILL.md"), "stale").unwrap();
        materialize_embedded_skills(&ppm_home).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("ppm/SKILL.md")).unwrap(),
            super::super::export::BUNDLED_SKILL_FILES[0].1
        );

        let project = dir.path().join("proj");
        fs::create_dir_all(&project).unwrap();
        let d_env = DiscoverEnv {
            cwd: &project,
            home: &dir.path().join("home"),
            ppm_skills_dir: None,
            claude_config_dir: None,
            bundled_skills_dir: Some(&root),
        };
        let all = list_slash_items_detailed_with(&project, None, &d_env);
        assert!(all
            .active
            .iter()
            .any(|i| i.item.name == "ppm" && i.source == "bundled"));
    }

    #[cfg(unix)]
    mod linked_cache {
        use super::super::*;
        use std::os::unix::fs::symlink;

        fn sentinel(dir: &Path) -> PathBuf {
            let p = dir.join("sentinel.txt");
            fs::write(&p, "do not touch").unwrap();
            p
        }

        #[test]
        fn a_linked_cache_file_is_replaced_not_written_through() {
            let dir = tempfile::tempdir().unwrap();
            let ppm_home = dir.path().join("home");
            let outside = dir.path().join("outside");
            fs::create_dir_all(&outside).unwrap();
            let secret = sentinel(&outside);
            materialize_embedded_skills(&ppm_home).expect("first write");
            let skill = ppm_home.join("bundled-skills/skills/ppm/SKILL.md");
            fs::remove_file(&skill).unwrap();
            symlink(&secret, &skill).unwrap();

            materialize_embedded_skills(&ppm_home).expect("repaired");

            assert_eq!(fs::read_to_string(&secret).unwrap(), "do not touch");
            assert!(!fs::symlink_metadata(&skill).unwrap().file_type().is_symlink());
            assert_eq!(
                fs::read_to_string(&skill).unwrap(),
                super::super::super::export::BUNDLED_SKILL_FILES[0].1
            );
            // No temp file is left behind.
            let leftovers = fs::read_dir(skill.parent().unwrap())
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
                .count();
            assert_eq!(leftovers, 0);
        }

        #[test]
        fn a_linked_directory_on_the_way_is_refused_and_nothing_is_written() {
            for linked in ["bundled-skills", "bundled-skills/skills", "bundled-skills/skills/ppm", "bundled-skills/skills/ppm/references"] {
                let dir = tempfile::tempdir().unwrap();
                let ppm_home = dir.path().join("home");
                let outside = dir.path().join("outside");
                fs::create_dir_all(&outside).unwrap();
                let secret = sentinel(&outside);
                fs::write(outside.join("SKILL.md"), "outside skill").unwrap();
                fs::create_dir_all(&ppm_home).unwrap();
                // Make every level above the link real, then put the link in place.
                let link = ppm_home.join(linked);
                if let Some(parent) = link.parent() {
                    fs::create_dir_all(parent).unwrap();
                }
                symlink(&outside, &link).unwrap();

                assert!(materialize_embedded_skills(&ppm_home).is_none(), "{linked}");

                assert_eq!(fs::read_to_string(&secret).unwrap(), "do not touch", "{linked}");
                assert_eq!(fs::read_to_string(outside.join("SKILL.md")).unwrap(), "outside skill", "{linked}");
                let created: Vec<_> = fs::read_dir(&outside)
                    .unwrap()
                    .filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n != "sentinel.txt" && n != "SKILL.md")
                    .collect();
                assert!(created.is_empty(), "{linked}: wrote {created:?} through the link");
            }
        }
    }

    #[test]
    fn fuzzy_search_ranks_prefix_before_contains_before_typo() {
        let mk = |name: &str, desc: &str| SlashItem {
            kind: "skill".into(),
            name: name.into(),
            description: desc.into(),
            argument_hint: None,
            scope: "project".into(),
            category: None,
            aliases: None,
            model: None,
            tools: None,
            handler: None,
        };
        let items = vec![
            mk("dploy", "typo match"),
            mk("auto-deploy", "contains match"),
            mk("deploy", "prefix match"),
            mk("unrelated", "nothing here"),
        ];
        let results = search_slash_items(items, "deploy", 20);
        let names: Vec<&str> = results.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["deploy", "auto-deploy", "dploy"]);
    }
}
