//! Apps ("design systems") of a project, read only (TS `design-systems.service.ts`,
//! `design-systems-paths.ts`): `default` first, then each `designs/systems/<id>/system.json`
//! sorted by label. Declaring, editing and removing an app are not served here.
use super::{
    json::{self, J},
    jsdate,
    manifest::normalize_label,
};
use crate::{
    design_comments::{
        model::{refuse, Refusal},
        store::lstat,
    },
    design_preview::slug_ok,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

const MAX_FILE: u64 = 64 * 1024;
pub const DEFAULT: &str = "default";

pub fn decl_dir(designs: &Path, id: &str) -> PathBuf {
    designs.join("systems").join(id)
}
/// Where an app's `DESIGN.md` and `tokens.css` live: the legacy `designs/` root for `default`.
pub fn files_dir(designs: &Path, id: &str) -> PathBuf {
    if id == DEFAULT {
        designs.to_path_buf()
    } else {
        decl_dir(designs, id)
    }
}
pub fn is_regular(path: &Path) -> bool {
    lstat(path).ok().flatten().is_some_and(|m| m.is_file())
}
pub fn read_file(dir: &Path) -> Option<String> {
    let path = dir.join("system.json");
    let m = lstat(&path).ok()??;
    if m.file_type().is_symlink() || !m.is_file() || m.len() > MAX_FILE {
        return None;
    }
    fs::read(path).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}
/// A relative folder, `.` for the project itself; `None` for anything that could leave it.
fn normalize_root(raw: Option<&J>) -> Option<String> {
    normalize_root_str(raw?.str()?)
}
pub fn normalize_root_str(raw: &str) -> Option<String> {
    let trimmed = raw.trim_matches(crate::design_comments::quote::js_space).replace('\\', "/");
    if trimmed.is_empty() || trimmed == "." {
        return Some(".".into());
    }
    let b = trimmed.as_bytes();
    if trimmed.starts_with('/') || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') {
        return None;
    }
    let segs: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    if segs.is_empty() {
        return Some(".".into());
    }
    if segs.iter().any(|s| *s == ".." || *s == ".design") {
        return None;
    }
    Some(segs.join("/"))
}
pub struct File {
    pub label: String,
    pub root: String,
    pub platform: &'static str,
    pub built_from: Option<(String, String)>,
}
pub fn parse_file(raw: &str, id: &str) -> File {
    let data = if raw.encode_utf16().count() <= MAX_FILE as usize { json::parse(raw) } else { None };
    let obj = match data {
        Some(o @ J::Obj(_)) => o,
        _ => J::Obj(Vec::new()),
    };
    let built_from = obj.get("builtFrom").and_then(|b| {
        let commit = b.get("commit")?.str()?;
        let at = b.get("at")?.str()?;
        let hex = (7..=40).contains(&commit.len()) && commit.bytes().all(|c| c.is_ascii_hexdigit());
        (hex && at.chars().count() <= 40 && jsdate::parse_ms(at).is_some()).then(|| (commit.to_owned(), at.to_owned()))
    });
    File {
        label: obj.get("label").and_then(normalize_title_80).unwrap_or_else(|| id.to_owned()),
        root: normalize_root(obj.get("root")).unwrap_or_else(|| ".".into()),
        platform: if obj.get("platform").and_then(J::str) == Some("mobile") { "mobile" } else { "web" },
        built_from,
    }
}
fn normalize_title_80(v: &J) -> Option<String> {
    normalize_label(v.str()?, 80)
}
pub fn summarize(designs: Option<&Path>, id: &str) -> Result<Value, Refusal> {
    let raw = designs.and_then(|d| read_file(&decl_dir(d, id)));
    if id != DEFAULT && raw.is_none() {
        return Err(refuse(404, "ENOENT", format!("App not found: {id}")));
    }
    let file = match &raw {
        Some(r) => parse_file(r, id),
        None => File { label: if id == DEFAULT { "Default".into() } else { id.to_owned() }, root: ".".into(), platform: "web", built_from: None },
    };
    let dir = designs.map(|d| files_dir(d, id));
    let has = |name: &str| dir.as_ref().is_some_and(|d| is_regular(&d.join(name)));
    let mut out = json!({
        "id": id, "label": file.label, "root": if id == DEFAULT { "." } else { file.root.as_str() },
        "platform": file.platform, "declared": raw.is_some(),
        "hasDesignMd": has("DESIGN.md"), "hasTokensCss": has("tokens.css"),
    });
    if let Some((commit, at)) = file.built_from {
        out["builtFrom"] = json!({"commit": commit, "at": at});
    }
    Ok(out)
}
pub fn get(designs: Option<&Path>, id: &str) -> Result<Value, Refusal> {
    if !slug_ok(id) && id != DEFAULT {
        return Err(refuse(400, "EBADSYSTEM", "Invalid app id"));
    }
    summarize(designs, id)
}
pub fn list(designs: Option<&Path>) -> Result<Vec<Value>, Refusal> {
    let mut ids = vec![DEFAULT.to_owned()];
    if let Some(root) = designs {
        let dir = root.join("systems");
        if lstat(&dir)?.is_some_and(|m| m.is_dir() && !m.file_type().is_symlink()) {
            for entry in fs::read_dir(&dir)? {
                let name = entry?.file_name().to_string_lossy().into_owned();
                if !slug_ok(&name) || ids.contains(&name) {
                    continue;
                }
                let at = dir.join(&name);
                // Only a folder that still holds its system.json is offered as an app.
                if lstat(&at)?.is_some_and(|m| m.is_dir() && !m.file_type().is_symlink()) && read_file(&at).is_some() {
                    ids.push(name);
                }
            }
        }
    }
    let mut out = ids.iter().map(|id| summarize(designs, id)).collect::<Result<Vec<_>, _>>()?;
    let collator = icu_collator::Collator::try_new(Default::default(), Default::default()).map_err(|e| refuse(500, "EFAIL", e.to_string()))?;
    out.sort_by(|a, b| match (a["id"].as_str() == Some(DEFAULT), b["id"].as_str() == Some(DEFAULT)) {
        (true, _) => std::cmp::Ordering::Less,
        (_, true) => std::cmp::Ordering::Greater,
        _ => collator.compare(a["label"].as_str().unwrap_or(""), b["label"].as_str().unwrap_or("")),
    });
    Ok(out)
}

/// `JSON.stringify({ label, root, platform, builtFrom? }, null, 2)`.
pub fn serialize_file(f: &File) -> String {
    use super::json::{stringify, J};
    let mut pairs = vec![("label".to_owned(), J::Str(f.label.clone())), ("root".to_owned(), J::Str(f.root.clone())), ("platform".to_owned(), J::Str(f.platform.into()))];
    if let Some((commit, at)) = &f.built_from {
        pairs.push(("builtFrom".into(), J::Obj(vec![("commit".into(), J::Str(commit.clone())), ("at".into(), J::Str(at.clone()))])));
    }
    format!("{}\n", stringify(&J::Obj(pairs)))
}
