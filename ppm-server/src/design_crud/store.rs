//! The design store (TS `design-store.service.ts`): list, read, create, rename and delete the
//! folders under `<project>/designs/`.
use super::{
    jsdate,
    manifest::{self, Manifest, DEFAULT_ENTRY, FILE},
    starter,
    systems::{self, DEFAULT},
};
use crate::{
    design_comments::{
        model::{refuse, Refusal},
        store::{design_path_refusal, lstat, private},
    },
    design_preview::slug_ok,
    Server,
};
use icu_normalizer::DecomposingNormalizer;
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub const MAX_LISTED: usize = 200;
const MAX_MANIFEST: u64 = 256 * 1024;
const MAX_SUFFIX: usize = 999;

fn regular(path: &Path) -> Result<Option<fs::Metadata>, Refusal> {
    Ok(lstat(path)?
        .filter(|m| m.is_file() && !crate::storage::platform_win::is_symlink_or_reparse(m)))
}
fn mtime_ms(m: &fs::Metadata) -> i64 {
    crate::storage::platform_win::mtime_ms_i64(m)
}

/// `designs/` as a real path, `None` when it does not exist (TS `resolveDesignsRoot`). A symlinked
/// `designs/` is refused, not followed: every design path hangs off it.
pub fn designs_root(s: &Server, project: &str, create: bool) -> Result<Option<PathBuf>, Refusal> {
    let project = PathBuf::from(project);
    let denied = || refuse(403, "EDENIED", "Access denied");
    if !project.is_absolute() || private(s, &project) {
        return Err(denied());
    }
    let root = project.join("designs");
    if private(s, &root) {
        return Err(denied());
    }
    let mut st = lstat(&root)?;
    if st.is_none() && create {
        match fs::create_dir(&root) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        st = lstat(&root)?;
    }
    let Some(st) = st else { return Ok(None) };
    if crate::storage::platform_win::is_symlink_or_reparse(&st) || !st.is_dir() {
        return Err(design_path_refusal("designs/ must be a real directory"));
    }
    let (real_project, real_root) = (fs::canonicalize(&project)?, fs::canonicalize(&root)?);
    if !crate::storage::platform_win::path_starts_with(&real_root, &real_project) {
        return Err(design_path_refusal("designs/ resolves outside the project"));
    }
    if private(s, &real_root) {
        return Err(denied());
    }
    Ok(Some(real_root))
}

/// The manifest, whether it was valid, and the raw text (`None` when absent, oversized or not a file).
pub fn load(dir: &Path, slug: &str) -> Result<(Manifest, bool, Option<String>), Refusal> {
    let birth = lstat(dir)?.map_or(0, |m| m.created().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64).max(0));
    let birth = if birth > 0 { birth } else { lstat(dir)?.map_or(0, |m| mtime_ms(&m)) };
    let now = if birth > 0 { jsdate::iso(birth) } else { jsdate::now_iso() };
    let path = dir.join(FILE);
    let raw = match regular(&path)? {
        Some(m) if m.len() <= MAX_MANIFEST => Some(String::from_utf8_lossy(&fs::read(&path)?).into_owned()),
        _ => None,
    };
    let (m, valid) = manifest::parse(raw.as_deref(), slug, &now);
    Ok((m, valid, raw))
}

/// The summary a design is listed by, plus its `updatedAt` in milliseconds.
pub fn summarize(dir: &Path, slug: &str, m: &Manifest) -> Result<(i64, Value), Refusal> {
    let entry = regular(&dir.join(&m.entry))?;
    let updated = jsdate::parse_ms(&m.updated_at).unwrap_or(0).max(entry.as_ref().map_or(0, mtime_ms));
    let (parsed, mut warnings) = manifest::parse_variants(m.extra.iter().find(|(k, _)| k == "variants").map(|(_, v)| v), &m.entry);
    let mut variants = vec![parsed[0].clone()];
    for v in &parsed[1..] {
        if regular(&dir.join(&v.0))?.is_some() {
            variants.push(v.clone());
        } else {
            warnings.push(format!("{} is listed in design.json but is not a file in the design folder yet.", v.0));
        }
    }
    let mut out = json!({
        "slug": slug, "title": m.title, "kind": m.kind, "entry": m.entry,
        "variants": variants.iter().map(|(file, label)| json!({"file": file, "label": label})).collect::<Vec<_>>(),
        "createdAt": m.created_at, "updatedAt": jsdate::iso(updated), "system": manifest::system_id(m),
    });
    if !warnings.is_empty() {
        out["variantWarnings"] = json!(warnings);
    }
    if let Some(app) = manifest::showcase_for(m) {
        out["showcaseFor"] = json!(app);
    }
    Ok((updated, out))
}

/// The variants design.json lists past the canvas's cap, in order, that exist as files: the canvas
/// does not show them, but `design_screenshot` and `design_check` can still name them.
pub fn hidden_variants(dir: &Path, slug: &str) -> Result<Vec<(String, String)>, Refusal> {
    let (m, _, _) = load(dir, slug)?;
    let (all, _) = manifest::parse_variants_uncapped(m.extra.iter().find(|(k, _)| k == "variants").map(|(_, v)| v), &m.entry);
    let mut out = Vec::new();
    for v in all.into_iter().skip(manifest::MAX_VARIANTS) {
        if regular(&dir.join(&v.0))?.is_some() {
            out.push(v);
        }
    }
    Ok(out)
}

pub fn get(dir: &Path, slug: &str) -> Result<Value, Refusal> {
    Ok(summarize(dir, slug, &load(dir, slug)?.0)?.1)
}

/// Every design folder, newest first, at most 200. A folder counts when its name is a valid slug
/// and it holds a manifest or an `index.html`; a symlinked folder never does.
pub fn list(s: &Server, project: &str) -> Result<Vec<Value>, Refusal> {
    let Some(root) = designs_root(s, project, false)? else { return Ok(Vec::new()) };
    let mut out: Vec<(i64, Value)> = Vec::new();
    for entry in fs::read_dir(&root)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if !slug_ok(&name) {
            continue;
        }
        let dir = root.join(&name);
        if !lstat(&dir)?
            .is_some_and(|m| m.is_dir() && !crate::storage::platform_win::is_symlink_or_reparse(&m))
        {
            continue;
        }
        if regular(&dir.join(FILE))?.is_none() && regular(&dir.join(DEFAULT_ENTRY))?.is_none() {
            continue;
        }
        match load(&dir, &name).and_then(|(m, _, _)| summarize(&dir, &name, &m)) {
            Ok(v) => out.push(v),
            Err(e) => log_warn!("design", "skipping {}: {}", dir.display(), e.message),
        }
    }
    out.sort_by(|a, b| b.0.cmp(&a.0));
    Ok(out.into_iter().take(MAX_LISTED).map(|(_, v)| v).collect())
}
pub fn systems(s: &Server, project: &str) -> Result<Vec<Value>, Refusal> {
    systems::list(designs_root(s, project, false)?.as_deref())
}

/// `slugFromTitle`: accents folded to ASCII, `đ` as `d`, anything else a hyphen; `""` when nothing usable remains.
pub fn slug_from_title(title: &str) -> String {
    let folded = DecomposingNormalizer::new_nfkd().normalize(title);
    let lowered: String = folded.chars().filter(|c| !('\u{300}'..='\u{36f}').contains(c)).map(|c| if matches!(c, 'đ' | 'Đ') { 'd' } else { c }).collect::<String>().to_lowercase();
    // The cut and the trailing-hyphen trim happen on the hyphenated string, as in the TS regexes.
    let mut hyphenated = String::new();
    let mut pending = false;
    for c in lowered.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if pending && !hyphenated.is_empty() {
                hyphenated.push('-');
            }
            pending = false;
            hyphenated.push(c);
        } else {
            pending = true;
        }
    }
    let slug = hyphenated.trim_end_matches('-');
    let slug = if slug.len() > 63 { slug[..63].trim_end_matches('-') } else { slug };
    if slug_ok(slug) {
        slug.to_owned()
    } else {
        String::new()
    }
}
fn candidate(base: &str, n: usize) -> String {
    if n == 1 {
        return base.to_owned();
    }
    let suffix = format!("-{n}");
    let keep = 63 - suffix.len();
    let head = if base.len() > keep { &base[..keep] } else { base };
    format!("{}{suffix}", head.trim_end_matches('-'))
}

/// Writes a file so a reader sees the old or the new text, never half (TS `writeFileAtomic`).
pub fn write_atomic(path: &Path, text: &str) -> Result<(), Refusal> {
    let tmp = path.with_file_name(format!(".tmp-{}-{}", &uuid::Uuid::new_v4().simple().to_string()[..8], jsdate::parse_ms(&jsdate::now_iso()).unwrap_or(0)));
    let write = || -> std::io::Result<()> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o666);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(text.as_bytes())?;
        fs::rename(&tmp, path)
    };
    write().map_err(|e| {
        let _ = fs::remove_file(&tmp);
        e.into()
    })
}

/// Creates `designs/<slug>/` with a starter page, the manifest and `.design/.gitignore`. The folder is
/// claimed with a plain `mkdir`, so two creates for one title end in two folders, never one overwriting the other.
pub fn create(s: &Server, project: &str, body: &serde_json::Map<String, Value>) -> Result<Value, Refusal> {
    let title = body.get("title").and_then(Value::as_str).and_then(|t| manifest::normalize_title(&super::json::J::Str(t.to_owned())));
    let Some(title) = title else { return Err(refuse(400, "EBADTITLE", "A design needs a title")) };
    let kind = match body.get("kind") {
        None => "page",
        Some(Value::String(k)) if k == "page" => "page",
        Some(Value::String(k)) if k == "slides" => "slides",
        Some(_) => return Err(refuse(400, "EBADKIND", "Unknown design kind")),
    };
    let mut system = DEFAULT.to_owned();
    if let Some(v) = body.get("system") {
        if v.as_str() != Some(DEFAULT) {
            let id = v.as_str().filter(|id| slug_ok(id)).ok_or_else(|| refuse(400, "EBADSYSTEM", "Invalid app id"))?;
            systems::get(designs_root(s, project, false)?.as_deref(), id)?;
            system = id.to_owned();
        }
    }
    let root = designs_root(s, project, true)?.ok_or_else(|| refuse(500, "EDESIGNROOT", "Could not create designs/"))?;
    let base = match slug_from_title(&title) {
        b if b.is_empty() => "design".to_owned(),
        b => b,
    };
    for n in 1..=MAX_SUFFIX {
        let slug = candidate(&base, n);
        let dir = root.join(&slug);
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
        let made = (|| -> Result<Value, Refusal> {
            let now = jsdate::now_iso();
            let mut extra = vec![("tweaks".to_owned(), super::json::J::Arr(Vec::new()))];
            if system != DEFAULT {
                extra.push(("system".to_owned(), super::json::J::Str(system.clone())));
            }
            let m = Manifest { title: title.clone(), kind, entry: DEFAULT_ENTRY.into(), created_at: now.clone(), updated_at: now, extra };
            let has_tokens = systems::is_regular(&systems::files_dir(&root, &system).join("tokens.css"));
            let dot = dir.join(".design");
            if !lstat(&dot)?.is_some() {
                fs::create_dir(&dot)?;
            }
            if lstat(&dot)?.is_some_and(|m| {
                crate::storage::platform_win::is_symlink_or_reparse(&m) || !m.is_dir()
            }) {
                return Err(design_path_refusal(".design must be a real directory"));
            }
            if lstat(&dot.join(".gitignore"))?.is_none() {
                fs::write(dot.join(".gitignore"), "*\n")?;
            }
            fs::write(dir.join(DEFAULT_ENTRY), starter::html(kind, &title, has_tokens, &system))?;
            fs::write(dir.join(FILE), manifest::serialize(&m))?;
            Ok(summarize(&dir, &slug, &m)?.1)
        })();
        return made.inspect_err(|_| {
            let _ = fs::remove_dir_all(&dir);
        });
    }
    Err(refuse(409, "EEXIST", "Too many designs share this title"))
}

/// A `design.json` that exists but cannot be read as a manifest: a symlink, a folder or a file over 256 KiB.
fn unreadable_manifest(dir: &Path) -> Result<bool, Refusal> {
    Ok(lstat(&dir.join(FILE))?.is_some_and(|m| {
        crate::storage::platform_win::is_symlink_or_reparse(&m)
            || !m.is_file()
            || m.len() > MAX_MANIFEST
    }))
}

/// Changes the title only: the slug is fixed because design sessions carry it in their instructions.
pub fn rename(dir: &Path, slug: &str, title: String) -> Result<Value, Refusal> {
    // Deviation from TS, which reads such a file as "no manifest" and replaces it with defaults.
    if unreadable_manifest(dir)? {
        return Err(refuse(409, "EBADMANIFEST", format!("{FILE} is a symlink, a folder or larger than 256 KiB, so it cannot be rewritten")));
    }
    let (m, valid, raw) = load(dir, slug)?;
    // Rewriting an unreadable manifest would replace whatever the agent put there with defaults.
    if raw.is_some() && !valid {
        return Err(refuse(409, "EBADMANIFEST", format!("{FILE} is not a valid JSON object")));
    }
    let next = Manifest { title, updated_at: jsdate::now_iso(), ..m };
    write_atomic(&dir.join(FILE), &manifest::serialize(&next))?;
    Ok(summarize(dir, slug, &next)?.1)
}
