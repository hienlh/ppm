//! Path-based Assistant UI navigation tools (`assistant-reveal-path.ts`,
//! `assistant-open-file-browser.ts`, `file-browser-target.ts`, pin `b22b8718`):
//! - `ui_reveal_path`: reveals a file or folder inside a registered project's Explorer tree.
//! - `ui_open_file_browser`: opens PPM's file browser at any allowed folder or file on local drives.
use super::{
    device_broker::{ask_device, assistant_ui_broker, error_result, DeviceBroker, UI_NAV_WAIT},
    family::utf16_len,
    mcp::bounded_json,
    private_paths::{is_private_path, Places},
    project_scope::{resolve_in, Listed},
    tab_target::Rules,
};
use crate::{api, database::js_trim, mcp_http::text_result, protected::Protected, Server};
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    fs,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::Duration,
};

const MAX_PATH_CHARS: usize = 4096;
const DISK_DEADLINE: Duration = Duration::from_millis(1500);
const NOT_UNDERSTOOD: &str =
    "The device answered, but not with a result PPM understands; check with ui_get_state.";
const REVEAL_PRIVATE: &str =
    "is where logins or keys are kept; PPM does not show it for the Assistant. Ask the user to open it.";
const BROWSER_PRIVATE: &str =
    "is where logins or keys are kept; PPM does not open it from here. Open it yourself if you need it.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RevealTarget {
    pub path: String,
    pub kind: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileBrowserTarget {
    pub dir: String,
    pub select: Option<String>,
    pub kind: &'static str,
}

pub(crate) struct PathEnv {
    pub ppm_dir: PathBuf,
    pub user_home: PathBuf,
    pub places: Places,
    pub project_roots: Vec<PathBuf>,
    pub guard: Option<Arc<Protected>>,
    pub win32: bool,
}

impl PathEnv {
    pub(crate) fn live(s: &Server, projects: &[Listed]) -> Self {
        let user_home = current_user_home();
        let places = Places::live(&s.home);
        let project_roots = projects
            .iter()
            .filter(|p| p.name != super::ASSISTANT_PROJECT)
            .map(|p| PathBuf::from(&p.path))
            .collect();
        Self {
            ppm_dir: s.home.as_ref().clone(),
            user_home,
            places,
            project_roots,
            guard: Some(s.protected.clone()),
            win32: cfg!(windows),
        }
    }
}

pub(crate) fn current_user_home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| cfg!(windows).then(|| std::env::var_os("USERPROFILE")).flatten())
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn fold_case() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

fn fold_str(s: &str) -> String {
    if fold_case() {
        s.to_lowercase()
    } else {
        s.to_owned()
    }
}

/// Lexical `node:path.resolve(base, raw)`.
pub(crate) fn normalise_path(base: &Path, raw: &str) -> PathBuf {
    let joined = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        base.join(raw)
    };
    let mut out = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `resolvePath` from `fs-path-guard.service.ts`: expands bare `~` or `~/` / `~\` against `user_home`.
pub(crate) fn resolve_user_path(raw: &str, user_home: &Path) -> PathBuf {
    if raw == "~" {
        return normalise_path(user_home, ".");
    }
    match raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        Some(rest) => normalise_path(user_home, rest),
        None => normalise_path(&std::env::current_dir().unwrap_or_default(), raw),
    }
}

/// Whether `path` lies inside (or equals) `root`, respecting platform case-folding and native paths.
fn is_inside_path(root: &Path, path: &Path) -> bool {
    #[cfg(windows)]
    {
        crate::storage::platform_win::path_starts_with(path, root)
    }
    #[cfg(target_os = "macos")]
    {
        let r_parts: Vec<String> = root
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect();
        let p_parts: Vec<String> = path
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect();
        p_parts.starts_with(&r_parts)
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        path.starts_with(root)
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    is_inside_path(a, b) && is_inside_path(b, a)
}

/// Checks whether a user-supplied absolute path is on a local Windows drive (when `win32`).
pub(crate) fn is_allowed_input_path(path: &Path, win32: bool) -> bool {
    if !win32 {
        return true;
    }
    let Some(s) = path.to_str() else {
        return false;
    };
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/')
}

/// Checks whether a canonical filesystem path is on a local Windows drive (preserving native `Path`).
fn is_allowed_real_path(path: &Path, win32: bool) -> bool {
    if !win32 {
        return true;
    }
    #[cfg(windows)]
    {
        use std::path::Prefix;
        matches!(
            path.components().next(),
            Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        )
    }
    #[cfg(not(windows))]
    {
        // Simulated win32 in unit tests on Unix: strip `\\?\` only when exact UTF-8.
        let Some(s) = path.to_str() else {
            return false;
        };
        let stripped = crate::platform::strip_windows_verbatim(s);
        let b = stripped.as_bytes();
        b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/')
    }
}

/// Autofs `/net` (Linux/macOS) and macOS `/Network` mounts open network connections on stat/realpath.
pub(crate) fn under_network_root(path: &Path, win32: bool) -> bool {
    if win32 {
        return false;
    }
    let raw = path.to_string_lossy();
    let check = |root: &str| raw == root || raw.starts_with(&format!("{root}/"));
    check("/net") || check("/Network")
}

/// Validates exact UTF-8 on a native path *before* stripping any Windows `\\?\` verbatim prefix.
pub(crate) fn exact_utf8_display_path(path: PathBuf) -> Result<String, String> {
    let exact = path
        .into_os_string()
        .into_string()
        .map_err(|_| "`path` is not a valid path.".to_owned())?;
    Ok(crate::platform::strip_windows_verbatim(&exact))
}

fn nearest_real_folder_in_root(path: &Path, root: &Path) -> Option<PathBuf> {
    let mut dir = path.parent()?.to_path_buf();
    while is_inside_path(root, &dir) {
        if let Ok(real) = fs::canonicalize(&dir) {
            return Some(real);
        }
        let Some(parent) = dir.parent() else {
            break;
        };
        if parent == dir {
            break;
        }
        dir = parent.to_path_buf();
    }
    None
}

fn nearest_real_folder_any(path: &Path) -> Option<PathBuf> {
    let mut dir = path.to_path_buf();
    loop {
        if let Ok(real) = fs::canonicalize(&dir) {
            return Some(real);
        }
        let Some(parent) = dir.parent() else {
            return None;
        };
        if parent == dir {
            return None;
        }
        dir = parent.to_path_buf();
    }
}

fn stored_entry_name(parent: &Path, want: &std::ffi::OsStr) -> OsString {
    let Ok(entries) = fs::read_dir(parent) else {
        return want.to_os_string();
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name == want {
            return name;
        }
        names.push(name);
    }
    if fold_case() {
        if let Some(want_str) = want.to_str() {
            let want_folded = fold_str(want_str);
            for name in names {
                if name.to_str().is_some_and(|n| fold_str(n) == want_folded) {
                    return name;
                }
            }
        }
    }
    want.to_os_string()
}

/// Resolves a project-tree reveal target (`resolveRevealPath` of `assistant-reveal-path.ts`).
pub(crate) fn resolve_reveal_path(
    project: &Listed,
    input: &Value,
    env: &PathEnv,
) -> Result<RevealTarget, String> {
    let Some(text) = input.as_str().filter(|s| !js_trim(s).is_empty()) else {
        return Err(
            "`path` is required: a folder or file of the project, relative to its folder (\".\" for the folder itself)."
                .into(),
        );
    };
    if utf16_len(text) > MAX_PATH_CHARS || text.contains('\0') {
        return Err("`path` is not a valid path.".into());
    }
    let raw = js_trim(text);
    let root = normalise_path(&std::env::current_dir().unwrap_or_default(), &project.path);
    let absolute = if Path::new(raw).is_absolute() || raw.starts_with('/') || raw.starts_with('~') {
        resolve_user_path(raw, &env.user_home)
    } else {
        normalise_path(&root, raw)
    };
    let abs_display = absolute.display().to_string();
    if !is_inside_path(&root, &absolute) {
        return Err(format!(
            "{abs_display} is not inside project \"{}\"; its Explorer shows only the project's own files. Open a file elsewhere with ui_open_tab kind \"file\".",
            project.name
        ));
    }
    let rules = Rules::new(&env.ppm_dir, &env.user_home, env.guard.clone());
    if let Some(early) = rules.refusal(&absolute, &absolute) {
        return Err(early.replace("does not open", "does not show"));
    }
    if is_private_path(&absolute, &env.places, &env.project_roots) {
        return Err(format!("{abs_display} {REVEAL_PRIVATE}"));
    }

    let real_root = fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let refuse_real = |where_path: &Path| -> Option<String> {
        if !is_inside_path(&real_root, where_path) {
            return Some(format!(
                "{abs_display} leads outside the project through a link, and its Explorer shows only the project's own files."
            ));
        }
        if let Some(late) = rules.refusal(&absolute, where_path) {
            return Some(late.replace("does not open", "does not show"));
        }
        if is_private_path(where_path, &env.places, &env.project_roots) {
            return Some(format!("{abs_display} {REVEAL_PRIVATE}"));
        }
        if fs::metadata(where_path).is_ok_and(|m| m.is_file())
            && env.guard.as_ref().is_some_and(|g| g.refuses_path(where_path).unwrap_or(true))
        {
            return Some(format!(
                "PPM does not show {abs_display}: it is in a folder PPM keeps private."
            ));
        }
        None
    };

    let real = match fs::canonicalize(&absolute) {
        Ok(r) => r,
        Err(_) => {
            if let Some(nearest) = nearest_real_folder_in_root(&absolute, &root) {
                if let Some(msg) = refuse_real(&nearest) {
                    return Err(msg);
                }
            }
            return Err(format!("There is nothing at {abs_display}."));
        }
    };
    if let Some(refused) = refuse_real(&real) {
        return Err(refused);
    }
    // Validate exact UTF-8 on the canonical target before returning any path string.
    let _ = exact_utf8_display_path(real.clone())?;
    let meta = fs::metadata(&real).map_err(|_| format!("{abs_display} could not be read."))?;
    let kind = if meta.is_dir() { "folder" } else { "file" };
    if same_path(&absolute, &root) {
        return Ok(RevealTarget { path: String::new(), kind: "folder" });
    }
    let Some(parent) = absolute.parent() else {
        return Err(format!("{abs_display} could not be read."));
    };
    let Ok(real_parent) = fs::canonicalize(parent) else {
        return Err(refuse_real(&real).unwrap_or_else(|| format!("{abs_display} could not be read.")));
    };
    if let Some(refused) = refuse_real(&real_parent) {
        return Err(refused);
    }
    let Some(want) = absolute.file_name() else {
        return Err(format!("{abs_display} could not be read."));
    };
    let stored = stored_entry_name(&real_parent, want);
    let combined = real_parent.join(&stored);
    let _ = exact_utf8_display_path(combined.clone())?;
    let rel = relative_slash_path(&real_root, &combined)?;
    Ok(RevealTarget { path: rel, kind })
}

fn relative_slash_path(root: &Path, target: &Path) -> Result<String, String> {
    #[cfg(windows)]
    {
        let root_utf8 = exact_utf8_display_path(root.to_path_buf())?;
        let target_utf8 = exact_utf8_display_path(target.to_path_buf())?;
        crate::storage::platform_win::win_path_strip_prefix_str(&target_utf8, &root_utf8)
            .map(|parts| parts.join("/"))
            .ok_or_else(|| "`path` is not a valid path.".to_owned())
    }
    #[cfg(not(windows))]
    {
        if cfg!(target_os = "macos") {
            let root_comps: Vec<String> = root
                .components()
                .map(|c| c.as_os_str().to_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| "`path` is not a valid path.".to_owned())?;
            let target_comps: Vec<String> = target
                .components()
                .map(|c| c.as_os_str().to_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| "`path` is not a valid path.".to_owned())?;
            if target_comps.len() >= root_comps.len()
                && root_comps
                    .iter()
                    .zip(target_comps.iter())
                    .all(|(r, t)| r.to_lowercase() == t.to_lowercase())
            {
                return Ok(target_comps[root_comps.len()..].join("/"));
            }
            return Err("`path` is not a valid path.".into());
        }
        let stripped = target
            .strip_prefix(root)
            .map_err(|_| "`path` is not a valid path.".to_owned())?;
        let mut parts = Vec::new();
        for c in stripped.components() {
            let s = c
                .as_os_str()
                .to_str()
                .ok_or_else(|| "`path` is not a valid path.".to_owned())?;
            parts.push(s.to_owned());
        }
        Ok(parts.join("/"))
    }
}

/// Resolves a file-browser target (`resolveFileBrowserTarget` of `file-browser-target.ts`).
pub(crate) fn resolve_file_browser_target_blocking(
    input: &Value,
    env: &PathEnv,
) -> Result<FileBrowserTarget, String> {
    let Some(text) = input.as_str().filter(|s| !js_trim(s).is_empty()) else {
        return Err(
            "`path` is required: an absolute folder or file path (\"~\" for the home folder)."
                .into(),
        );
    };
    if utf16_len(text) > MAX_PATH_CHARS || text.contains('\0') {
        return Err("`path` is not a valid path.".into());
    }
    let raw = js_trim(text);
    let is_abs = Path::new(raw).is_absolute()
        || raw.starts_with('/')
        || raw.starts_with('~')
        || (env.win32 && is_allowed_input_path(Path::new(raw), true));
    if !is_abs {
        return Err(format!(
            "{raw} is relative; give an absolute path (\"~\" for the home folder)."
        ));
    }
    let absolute = resolve_user_path(raw, &env.user_home);
    let abs_display = absolute.display().to_string();

    if !is_allowed_input_path(&absolute, env.win32) {
        return Err(format!("{abs_display} is not on one of this machine's drives."));
    }
    if under_network_root(&absolute, env.win32) {
        return Err(format!(
            "{abs_display} is on a network mount; PPM does not open it from here."
        ));
    }
    let rules = Rules::new(&env.ppm_dir, &env.user_home, env.guard.clone());
    if let Some(early) = rules.refusal(&absolute, &absolute) {
        return Err(early);
    }
    if is_private_path(&absolute, &env.places, &env.project_roots) {
        return Err(format!("{abs_display} {BROWSER_PRIVATE}"));
    }

    let unreadable = || format!("{abs_display} could not be read.");
    let refuse_real = |where_path: &Path| -> Option<String> {
        if !is_allowed_real_path(where_path, env.win32) || under_network_root(where_path, env.win32) {
            return Some(format!(
                "{abs_display} leads off this machine's drives through a link."
            ));
        }
        if let Some(late) = rules.refusal(&absolute, where_path) {
            return Some(late);
        }
        if is_private_path(where_path, &env.places, &env.project_roots) {
            return Some(format!("{abs_display} {BROWSER_PRIVATE}"));
        }
        if fs::metadata(where_path).is_ok_and(|m| m.is_file())
            && env.guard.as_ref().is_some_and(|g| g.refuses_path(where_path).unwrap_or(true))
        {
            return Some(format!(
                "PPM does not open {abs_display}: it is in a folder PPM keeps private."
            ));
        }
        None
    };

    let real = match fs::canonicalize(&absolute) {
        Ok(r) => r,
        Err(_) => {
            // Follow a dangling symlink at the end too so behind a link into `~/.ssh`,
            // "nothing at id_rsa" never leaks which keys exist.
            let start = match fs::read_link(&absolute) {
                Ok(link) => {
                    let parent = absolute.parent().unwrap_or_else(|| Path::new("/"));
                    if link.is_absolute() {
                        link
                    } else {
                        parent.join(link)
                    }
                }
                Err(_) => absolute
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| absolute.clone()),
            };
            if let Some(nearest) = nearest_real_folder_any(&start) {
                if let Some(msg) = refuse_real(&nearest) {
                    return Err(msg);
                }
            }
            return Err(format!("There is nothing at {abs_display}."));
        }
    };
    if let Some(refused) = refuse_real(&real) {
        return Err(refused);
    }
    let _ = exact_utf8_display_path(real.clone())?;

    let meta = fs::metadata(&real).map_err(|_| unreadable())?;
    let abs_utf8 = exact_utf8_display_path(absolute.clone())?;
    if meta.is_dir() {
        return Ok(FileBrowserTarget {
            dir: abs_utf8,
            select: None,
            kind: "folder",
        });
    }

    let Some(parent) = absolute.parent() else {
        return Err(unreadable());
    };
    let Ok(real_parent) = fs::canonicalize(parent) else {
        return Err(unreadable());
    };
    if let Some(refused) = refuse_real(&real_parent) {
        return Err(refused);
    }
    let Some(want) = absolute.file_name() else {
        return Err(unreadable());
    };
    let stored = if fold_case() {
        stored_entry_name(parent, want)
    } else {
        want.to_os_string()
    };
    let parent_utf8 = exact_utf8_display_path(parent.to_path_buf())?;
    let select_utf8 = exact_utf8_display_path(parent.join(stored))?;
    Ok(FileBrowserTarget {
        dir: parent_utf8,
        select: Some(select_utf8),
        kind: "file",
    })
}

async fn registered_projects(s: &Server) -> Result<Vec<Listed>, Value> {
    api::db(s.clone(), |db| {
        let mut st = db.prepare(
            "SELECT name,path FROM projects WHERE name != '__assistant__' ORDER BY sort_order,rowid",
        )?;
        let list = st
            .query_map([], |r| Ok(Listed { name: r.get(0)?, path: r.get(1)? }))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(list)
    })
    .await
    .map_err(|_| error_result("PPM could not read its projects."))
}

fn str_or_null(v: &Value) -> Value {
    if v.is_string() { v.clone() } else { Value::Null }
}

/// `ui_reveal_path` handler (`assistant-reveal-path.ts`).
pub(crate) async fn ui_reveal_path(s: &Server, session: &str, args: &Value) -> Value {
    ui_reveal_path_with(s, assistant_ui_broker(), session, args).await
}

pub(crate) async fn ui_reveal_path_with(
    s: &Server,
    broker: &DeviceBroker,
    session: &str,
    args: &Value,
) -> Value {
    let projects = match registered_projects(s).await {
        Ok(p) => p,
        Err(res) => return res,
    };
    let project = match resolve_in(&args["project"], &projects) {
        Ok(p) => p.clone(),
        Err(err) => return error_result(&err),
    };
    let env = PathEnv::live(s, &projects);
    let path_arg = args["path"].clone();
    let proj_for_block = project.clone();
    let target = match tokio::task::spawn_blocking(move || {
        resolve_reveal_path(&proj_for_block, &path_arg, &env)
    })
    .await
    {
        Ok(Ok(t)) => t,
        Ok(Err(e)) => return error_result(&e),
        Err(_) => return error_result("`path` could not be read."),
    };
    let data = match ask_device(
        broker,
        session,
        "reveal_path",
        json!({"project": project.name, "path": target.path, "kind": target.kind}),
        UI_NAV_WAIT,
        "show it in the Explorer",
        None,
    )
    .await
    {
        Ok(data) => data,
        Err(res) => return res,
    };
    let (Some(path), Some(kind)) = (
        data["path"].as_str(),
        data["kind"].as_str().filter(|k| matches!(*k, "file" | "folder")),
    ) else {
        return error_result(NOT_UNDERSTOOD);
    };
    text_result(
        &bounded_json(
            json!({
                "path": path,
                "kind": kind,
                "project": str_or_null(&data["project"]),
                "previousProject": str_or_null(&data["previousProject"]),
            }),
            None,
        ),
        false,
    )
}

/// `ui_open_file_browser` handler (`assistant-open-file-browser.ts`).
pub(crate) async fn ui_open_file_browser(s: &Server, session: &str, args: &Value) -> Value {
    ui_open_file_browser_with(s, assistant_ui_broker(), session, args).await
}

pub(crate) async fn ui_open_file_browser_with(
    s: &Server,
    broker: &DeviceBroker,
    session: &str,
    args: &Value,
) -> Value {
    let projects = match registered_projects(s).await {
        Ok(p) => p,
        Err(res) => return res,
    };
    let env = PathEnv::live(s, &projects);
    let path_arg = args["path"].clone();
    let raw_for_err = path_arg.as_str().map(js_trim).unwrap_or("").to_owned();
    let home_for_err = env.user_home.clone();
    let resolved = tokio::time::timeout(
        DISK_DEADLINE,
        tokio::task::spawn_blocking(move || resolve_file_browser_target_blocking(&path_arg, &env)),
    )
    .await;
    let target = match resolved {
        Ok(Ok(Ok(t))) => t,
        Ok(Ok(Err(e))) => return error_result(&e),
        Ok(Err(_)) | Err(_) => {
            let abs = resolve_user_path(&raw_for_err, &home_for_err);
            return error_result(&format!("{} could not be read.", abs.display()));
        }
    };
    let data = match ask_device(
        broker,
        session,
        "open_file_browser",
        json!({"dir": target.dir, "select": target.select}),
        UI_NAV_WAIT,
        "open the file browser",
        None,
    )
    .await
    {
        Ok(data) => data,
        Err(res) => return res,
    };
    let (Some(dir), Some(surface)) = (
        data["dir"].as_str(),
        data["surface"].as_str().filter(|sf| matches!(*sf, "window" | "sheet")),
    ) else {
        return error_result(NOT_UNDERSTOOD);
    };
    text_result(
        &bounded_json(
            json!({
                "dir": dir,
                "select": str_or_null(&data["select"]),
                "surface": surface,
                "kind": target.kind,
            }),
            None,
        ),
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn test_env(root: &Path, proj_dir: &Path) -> PathEnv {
        let home = root.join("home");
        let ppm_dir = home.join(".ppm");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&ppm_dir).unwrap();
        fs::create_dir_all(proj_dir).unwrap();
        let places = Places {
            home: home.clone(),
            ppm_dir: ppm_dir.clone(),
            backups: vec![home.join(".ppm-backups"), home.join(".ppm-rs-backups"), ppm_dir.join("backups")],
            env: HashMap::new(),
        };
        PathEnv {
            ppm_dir,
            user_home: home,
            places,
            project_roots: vec![proj_dir.to_path_buf()],
            guard: None,
            win32: cfg!(windows),
        }
    }

    #[test]
    fn reveal_path_resolves_root_files_folders_and_refuses_outside_and_private() {
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        let proj = base.join("work/app");
        let env = test_env(&base, &proj);
        fs::create_dir_all(proj.join("src")).unwrap();
        fs::write(proj.join("src/main.rs"), "fn main() {}").unwrap();
        let project = Listed { name: "app".into(), path: proj.to_str().unwrap().into() };

        assert_eq!(
            resolve_reveal_path(&project, &json!("."), &env).unwrap(),
            RevealTarget { path: "".into(), kind: "folder" }
        );
        assert_eq!(
            resolve_reveal_path(&project, &json!("src"), &env).unwrap(),
            RevealTarget { path: "src".into(), kind: "folder" }
        );
        assert_eq!(
            resolve_reveal_path(&project, &json!("src/main.rs"), &env).unwrap(),
            RevealTarget { path: "src/main.rs".into(), kind: "file" }
        );
        assert!(resolve_reveal_path(&project, &json!("../escape"), &env)
            .unwrap_err()
            .contains("is not inside project \"app\""));
        assert!(resolve_reveal_path(&project, &json!("missing.rs"), &env)
            .unwrap_err()
            .contains("There is nothing at"));

        #[cfg(unix)]
        {
            let ssh = env.user_home.join(".ssh");
            fs::create_dir_all(&ssh).unwrap();
            let link_ssh = proj.join("sneaky");
            std::os::unix::fs::symlink(&ssh, &link_ssh).unwrap();
            // Even a missing file behind a symlink to ~/.ssh refuses as escaping the project,
            // never saying "There is nothing at ...".
            let err = resolve_reveal_path(&project, &json!("sneaky/id_rsa"), &env).unwrap_err();
            assert!(err.contains("leads outside the project through a link"), "got: {err}");
        }
    }

    #[test]
    fn open_file_browser_refuses_relative_private_network_and_dangling_ssh_links() {
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        let proj = base.join("work/app");
        let env = test_env(&base, &proj);
        let downloads = env.user_home.join("Downloads");
        fs::create_dir_all(&downloads).unwrap();
        let report = downloads.join("report.csv");
        fs::write(&report, "a,b\n").unwrap();

        assert!(resolve_file_browser_target_blocking(&json!("rel/path"), &env)
            .unwrap_err()
            .contains("is relative; give an absolute path"));
        assert!(resolve_file_browser_target_blocking(&json!("~/.ssh"), &env)
            .unwrap_err()
            .contains("where logins or keys are kept"));
        assert!(resolve_file_browser_target_blocking(&json!("~/.ppm/ppm.db"), &env)
            .unwrap_err()
            .contains("keeps private"));

        if !cfg!(windows) {
            assert!(resolve_file_browser_target_blocking(&json!("/net/host/share"), &env)
                .unwrap_err()
                .contains("on a network mount"));
        }

        assert_eq!(
            resolve_file_browser_target_blocking(&json!("~/Downloads"), &env).unwrap(),
            FileBrowserTarget {
                dir: downloads.to_str().unwrap().into(),
                select: None,
                kind: "folder",
            }
        );
        assert_eq!(
            resolve_file_browser_target_blocking(&json!(report.to_str().unwrap()), &env).unwrap(),
            FileBrowserTarget {
                dir: downloads.to_str().unwrap().into(),
                select: Some(report.to_str().unwrap().into()),
                kind: "file",
            }
        );

        #[cfg(unix)]
        {
            let ssh = env.user_home.join(".ssh");
            fs::create_dir_all(&ssh).unwrap();
            let dangling = downloads.join("key-link");
            std::os::unix::fs::symlink(ssh.join("id_missing"), &dangling).unwrap();
            let err = resolve_file_browser_target_blocking(&json!(dangling.to_str().unwrap()), &env)
                .unwrap_err();
            assert!(err.contains("where logins or keys are kept"), "dangling link into ~/.ssh must not leak existence: {err}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_unpaired_surrogate_is_rejected_before_verbatim_strip() {
        use std::os::windows::ffi::OsStringExt;

        let mut units: Vec<u16> = r"\\?\C:\work\bad_".encode_utf16().collect();
        units.push(0xD800);
        let invalid = PathBuf::from(OsString::from_wide(&units));
        assert!(exact_utf8_display_path(invalid).is_err());
        assert_eq!(
            exact_utf8_display_path(PathBuf::from(r"\\?\C:\work\ok.txt")).unwrap(),
            r"C:\work\ok.txt"
        );
    }
}
