use serde_json::{json, Value};
use std::{fs, path::Path};

const IGNORE: &[&str] = &[
    ".git",
    ".ppm",
    ".ppm-rs",
    "node_modules",
    "bower_components",
    "vendor",
    "target",
    "__pycache__",
    ".venv",
    "venv",
    ".tox",
    ".gradle",
    ".m2",
    ".cargo",
    ".rustup",
    ".cache",
    ".npm",
    ".pnpm",
    ".yarn",
    ".bun",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".terraform",
    ".idea",
    ".vscode",
    ".Trash",
];

pub fn list(root: &Path) -> Value {
    list_with_display_and_limit(root, root, 20_000)
}

/// Scans `scan_root` on disk (already validated/canonicalized) while projecting reported `root`
/// and child `path` values onto `display_root` (the registered spelling). Never follows or
/// re-opens `display_root` during the walk.
pub(crate) fn list_with_display(scan_root: &Path, display_root: &Path) -> Value {
    list_with_display_and_limit(scan_root, display_root, 20_000)
}

pub(crate) fn list_with_limit(root: &Path, remaining: usize) -> Value {
    list_with_display_and_limit(root, root, remaining)
}

pub(crate) fn list_with_display_and_limit(
    scan_root: &Path,
    display_root: &Path,
    mut remaining: usize,
) -> Value {
    let display_root = crate::platform::strip_windows_verbatim_path(display_root);
    let mut repos = Vec::new();
    let is_repo = scan_root.join(".git").exists();

    if is_repo {
        repos.push(json!({"path":&display_root,"name":display_root.file_name().unwrap_or(display_root.as_os_str()).to_string_lossy(),"relative":"."}));
    } else {
        walk(scan_root, &display_root, scan_root, 1, &mut remaining, &mut repos);
        repos.sort_by_key(|v| {
            let rel = v["relative"].as_str().unwrap_or("");
            (rel.matches('/').count(), rel.to_lowercase())
        });
    }
    let mut result = json!({"root":display_root,"rootIsRepo":is_repo,"repos":repos});
    if remaining == 0 {
        result["truncated"] = json!(true);
    }
    result
}

fn walk(
    scan_root: &Path,
    display_root: &Path,
    dir: &Path,
    depth: u8,
    remaining: &mut usize,
    repos: &mut Vec<Value>,
) {
    if depth > 2 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if *remaining == 0 {
            return;
        }
        *remaining -= 1;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if IGNORE.contains(&name.as_ref()) || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let path = entry.path();
        if path.join(".git").exists() {
            let rel = path.strip_prefix(scan_root).unwrap_or(&path);
            let display_path = display_root.join(rel);
            repos.push(json!({"path":display_path,"name":name,"relative":rel}));
        } else {
            walk(scan_root, display_root, &path, depth + 1, remaining, repos);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn list_strips_windows_verbatim_prefix_from_root() {
        let out = list(Path::new(r"\\?\C:\Users\ppm\proj"));
        assert_eq!(out["root"], r"C:\Users\ppm\proj");
        let unicode = list(Path::new(r"\\?\C:\Đồ án\proj"));
        assert_eq!(unicode["root"], r"C:\Đồ án\proj");
        let unc = list(Path::new(r"\\?\UNC\srv\share\proj"));
        assert_eq!(unc["root"], r"\\srv\share\proj");
        let vol = r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\";
        assert_eq!(list(Path::new(vol))["root"], vol);
    }
}
