//! Declaring, editing and removing an app, its staleness and its showcase design (TS
//! `design-systems.service.ts`, `design-systems-stale.ts`, `design-systems-showcase.ts`). Every change to one
//! app's files runs under the lock keyed `system:<id>`, the same map the design locks use.
use super::{
    json::{self, J},
    jsdate,
    manifest::{self, Manifest, DEFAULT_ENTRY, FILE},
    starter,
    store::{self, designs_root, slug_from_title, write_atomic},
    systems::{self, decl_dir, files_dir, is_regular, parse_file, read_file, serialize_file, File, DEFAULT},
};
use crate::{
    design_comments::{
        model::{refuse, Refusal},
        store::{design_path_refusal, lstat, private},
    },
    design_preview::slug_ok,
    Server,
};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};

const MAX_SUFFIX: usize = 999;
const GIT_TIMEOUT: Duration = Duration::from_millis(1500);
const STALE_FILE_COUNT: usize = 20;

fn mkdir_if_missing(path: &Path) -> Result<(), Refusal> {
    if lstat(path)?.is_some() {
        return Ok(());
    }
    match fs::create_dir(path) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(e.into()),
        _ => Ok(()),
    }
}
/// `normalizeLabelInput`: control characters flattened, at most 80 UTF-16 units; `None` for a non-string or empty one.
fn input_label(v: &Value) -> Option<String> {
    let flat = manifest::normalize_label(v.as_str()?, usize::MAX)?;
    let mut units = 0;
    let cut: String = flat.chars().take_while(|c| { units += c.len_utf16(); units <= 80 }).collect();
    Some(cut)
}
fn platform_of(v: &Value) -> Option<&'static str> {
    match v.as_str() {
        Some("web") => Some("web"),
        Some("mobile") => Some("mobile"),
        _ => None,
    }
}
fn bad_id() -> Refusal {
    refuse(400, "EBADSYSTEM", "Invalid app id")
}
fn valid_id(id: &str) -> bool {
    slug_ok(id) || id == DEFAULT
}
fn lock_key(id: &str) -> String {
    format!("system:{id}")
}
fn no_root() -> Refusal {
    refuse(500, "EDESIGNROOT", "Could not create designs/")
}

/// Declares an app. The id comes from `label` unless `id` is a valid slug.
pub fn create(s: &Server, project: &str, input: &Map<String, Value>) -> Result<Value, Refusal> {
    let label = input.get("label").and_then(input_label).ok_or_else(|| refuse(400, "EBADLABEL", "An app needs a label"))?;
    let platform = input.get("platform").and_then(platform_of).ok_or_else(|| refuse(400, "EBADPLATFORM", "Unknown platform"))?;
    let root = match input.get("root") {
        None | Some(Value::Null) => ".".to_owned(),
        Some(v) => v.as_str().and_then(systems::normalize_root_str).ok_or_else(|| refuse(400, "EBADROOT", "Invalid app folder"))?,
    };
    let explicit = input.get("id").and_then(Value::as_str).filter(|id| valid_id(id));
    let base = explicit.map(str::to_owned).unwrap_or_else(|| match slug_from_title(&label) {
        b if b.is_empty() => "app".to_owned(),
        b => b,
    });
    let designs = designs_root(s, project, true)?.ok_or_else(no_root)?;
    mkdir_if_missing(&designs.join("systems"))?;
    for n in 1..=MAX_SUFFIX {
        let id = if n == 1 { base.clone() } else { format!("{}-{n}", &base[..base.len().min(63 - n.to_string().len() - 1)]) };
        let dir = decl_dir(&designs, &id);
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
        let file = File { label: label.clone(), root: if id == DEFAULT { ".".into() } else { root.clone() }, platform, built_from: None };
        write_atomic(&dir.join("system.json"), &serialize_file(&file))?;
        return systems::summarize(Some(&designs), &id);
    }
    Err(refuse(409, "EEXIST", "Too many apps share this name"))
}

/// Edits a declared app, or `default` (which may have no file yet). Call with the app's lock held.
pub fn update(s: &Server, project: &str, id: &str, input: &Map<String, Value>) -> Result<Value, Refusal> {
    let designs = designs_root(s, project, true)?.ok_or_else(no_root)?;
    let dir = decl_dir(&designs, id);
    let raw = read_file(&dir);
    if id != DEFAULT && raw.is_none() {
        return Err(refuse(404, "ENOENT", format!("App not found: {id}")));
    }
    let mut file = match &raw {
        Some(r) => parse_file(r, id),
        None => parse_file("{}", id),
    };
    if let Some(v) = input.get("label") {
        file.label = input_label(v).ok_or_else(|| refuse(400, "EBADLABEL", "An app needs a label"))?;
    }
    if id != DEFAULT {
        if let Some(v) = input.get("root") {
            file.root = v.as_str().and_then(systems::normalize_root_str).ok_or_else(|| refuse(400, "EBADROOT", "Invalid app folder"))?;
        }
    } else {
        file.root = ".".into();
    }
    if let Some(v) = input.get("platform") {
        file.platform = platform_of(v).ok_or_else(|| refuse(400, "EBADPLATFORM", "Unknown platform"))?;
    }
    mkdir_if_missing(&designs.join("systems"))?;
    mkdir_if_missing(&dir)?;
    write_atomic(&dir.join("system.json"), &serialize_file(&file))?;
    systems::summarize(Some(&designs), id)
}

/// Un-declares an app (its `system.json`), and with `delete_files` its whole folder. Call with the app's lock held.
pub fn delete(s: &Server, project: &str, id: &str, delete_files: bool) -> Result<(), Refusal> {
    let missing = || refuse(404, "ENOENT", format!("App not found: {id}"));
    let designs = designs_root(s, project, false)?.ok_or_else(missing)?;
    let dir = decl_dir(&designs, id);
    if !lstat(&dir)?.is_some_and(|m| m.is_dir() && !m.file_type().is_symlink()) {
        return Err(missing());
    }
    if delete_files {
        fs::remove_dir_all(&dir)?;
    } else {
        match fs::remove_file(dir.join("system.json")) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}
pub fn lock_name(id: &str) -> String {
    lock_key(id)
}
pub fn checked_id(id: &str) -> Result<(), Refusal> {
    if valid_id(id) { Ok(()) } else { Err(bad_id()) }
}
pub fn deletable_id(id: &str) -> Result<(), Refusal> {
    if id != DEFAULT && slug_ok(id) { Ok(()) } else { Err(refuse(400, "EBADSYSTEM", "The default app cannot be removed")) }
}

// ---- staleness ----

async fn git(root: &Path, args: &[&str]) -> Option<String> {
    let run = tokio::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(GIT_TIMEOUT, run).await.ok()?.ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}
fn theme_regexes() -> &'static [Regex; 3] {
    static R: OnceLock<[Regex; 3]> = OnceLock::new();
    R.get_or_init(|| {
        [
            Regex::new(r"(?i-u)(^|/)(tailwind\.config\.\w+|postcss\.config\.\w+)$").unwrap(),
            Regex::new(r"(?i-u)\b(theme|tokens|variables)\b").unwrap(),
            Regex::new(r"(^|/)(?i-u:styles|theme)/_[^/]+\.(?i-u:scss|less)$").unwrap(),
        ]
    })
}
/// A theme or style-config file makes the app stale on its own.
pub fn is_theme_config_file(path: &str) -> bool {
    theme_regexes().iter().any(|r| r.is_match(path))
}
pub fn stale_from_changed_paths(paths: &[String]) -> Value {
    const UI: [&str; 10] = [".tsx", ".jsx", ".ts", ".js", ".vue", ".svelte", ".css", ".scss", ".sass", ".less"];
    let ui = paths.iter().filter(|p| p.rfind('.').is_some_and(|i| UI.contains(&p[i..].to_lowercase().as_str()))).count();
    json!({"stale": paths.iter().any(|p| is_theme_config_file(p)) || ui >= STALE_FILE_COUNT, "changedFiles": paths.len(), "unknown": false})
}
/// Whether the app's design system drifted from its source since the last setup (`builtFrom.commit..HEAD`, limited to the
/// app root). No `builtFrom`, no repository or a timeout answers "unknown", never a guess.
pub async fn staleness(project: &str, system: &Value) -> Result<Value, Refusal> {
    let unknown = json!({"stale": false, "unknown": true});
    let Some(built) = system["builtFrom"]["commit"].as_str() else { return Ok(unknown) };
    let root = Path::new(project).join(system["root"].as_str().unwrap_or("."));
    if !root.is_dir() {
        // simple-git refuses to start in a folder that is not there; the route turns that into a 500.
        return Err(refuse(500, "EFAIL", "Cannot use simple-git on a directory that does not exist"));
    }
    let Some(head) = git(&root, &["rev-parse", "HEAD"]).await.map(|h| h.trim().to_owned()) else { return Ok(unknown) };
    if head == built {
        return Ok(json!({"stale": false, "changedFiles": 0, "unknown": false}));
    }
    let range = format!("{built}..{head}");
    let Some(diff) = git(&root, &["diff", "--name-only", &range, "--", "."]).await else { return Ok(unknown) };
    let paths: Vec<String> = diff.split('\n').map(|l| l.trim_matches(crate::design_comments::quote::js_space).to_owned()).filter(|l| !l.is_empty()).collect();
    Ok(stale_from_changed_paths(&paths))
}
/// `recordBuiltFrom`: stamps `git rev-parse HEAD` of the app's root after a setup turn. A no-op when the root is no repository.
/// Call with the app's lock held.
#[allow(dead_code)]
pub async fn record_built_from(s: &Server, project: &str, id: &str) {
    if !slug_ok(id) && id != DEFAULT {
        return;
    }
    let Ok(Some(designs)) = designs_root(s, project, true) else { return };
    let Ok(system) = systems::summarize(Some(&designs), id) else { return };
    let root = Path::new(project).join(system["root"].as_str().unwrap_or("."));
    let Some(head) = git(&root, &["rev-parse", "HEAD"]).await.map(|h| h.trim().to_owned()) else { return };
    if !(7..=40).contains(&head.len()) || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return;
    }
    let dir = decl_dir(&designs, id);
    let mut file = parse_file(&read_file(&dir).unwrap_or_else(|| "{}".into()), id);
    file.built_from = Some((head, jsdate::now_iso()));
    if mkdir_if_missing(&designs.join("systems")).is_ok() && mkdir_if_missing(&dir).is_ok() {
        let _ = write_atomic(&dir.join("system.json"), &serialize_file(&file));
    }
}

// ---- showcase ----

/// The showcase design of an app, `designs/system-<id>/`, created on first use and reused afterwards.
pub fn ensure_showcase(s: &Server, project: &str, id: &str) -> Result<Value, Refusal> {
    let system = systems::get(designs_root(s, project, false)?.as_deref(), id)?;
    let slug = format!("system-{id}");
    if !slug_ok(&slug) {
        return Err(refuse(400, "EBADSLUG", "Invalid design slug"));
    }
    let root = designs_root(s, project, true)?.ok_or_else(|| refuse(404, "ENOENT", format!("Design not found: {slug}")))?;
    let dir: PathBuf = root.join(&slug);
    if let Some(st) = lstat(&dir)? {
        if st.file_type().is_symlink() {
            return Err(design_path_refusal("A design folder may not be a symlink"));
        }
        if !st.is_dir() {
            return Err(design_path_refusal(&format!("designs/{slug} is not a directory")));
        }
        let real = fs::canonicalize(&dir)?;
        if real == root || !real.starts_with(&root) {
            return Err(design_path_refusal("Design folder resolves outside designs/"));
        }
        if private(s, &real) {
            return Err(design_path_refusal("Design folder is not allowed"));
        }
        return store::get(&real, &slug);
    }
    match fs::create_dir(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return store::get(&dir, &slug),
        Err(e) => return Err(e.into()),
    }
    (|| -> Result<Value, Refusal> {
        let now = jsdate::now_iso();
        let label = system["label"].as_str().unwrap_or(id);
        let extra = vec![
            ("tweaks".to_owned(), J::Arr(Vec::new())),
            ("system".to_owned(), J::Str(id.to_owned())),
            ("showcaseFor".to_owned(), J::Str(id.to_owned())),
        ];
        let m = Manifest { title: format!("{label} design system"), kind: "page", entry: DEFAULT_ENTRY.into(), created_at: now.clone(), updated_at: now, extra };
        let dot = dir.join(".design");
        if lstat(&dot)?.is_none() {
            fs::create_dir(&dot)?;
        }
        if lstat(&dot.join(".gitignore"))?.is_none() {
            fs::write(dot.join(".gitignore"), "*\n")?;
        }
        fs::write(dir.join(DEFAULT_ENTRY), starter::showcase_html(&system))?;
        fs::write(dir.join(FILE), manifest::serialize(&m))?;
        Ok(store::summarize(&dir, &slug, &m)?.1)
    })()
    .inspect_err(|_| {
        let _ = fs::remove_dir_all(&dir);
    })
}
#[allow(dead_code)]
fn _keep(_: &Path, _: fn(&Path, &str) -> PathBuf, _: fn(&Path) -> bool, _: Option<json::J>) {
    let _ = (files_dir, is_regular, json::parse);
}
