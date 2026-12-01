//! A design source file as text plus its `gen` (TS `design-source-file.ts`, `design-safe-walk.ts`'s
//! `readDesignFileSafe`, `design-fs.ts`'s `writeFileAtomic`, and the file rules of
//! `design-preview-scope.ts` for a path of the design's own).
use crate::design_comments::model::{refuse, Refusal};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

pub(super) const BOM: char = '\u{feff}';
/// Largest source file read as text at all.
pub(super) const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
/// Largest HTML file the canvas can address (TS `INSTRUMENT_MAX_BYTES`).
pub(super) const INSTRUMENT_MAX_BYTES: u64 = 5 * 1024 * 1024;

pub(super) struct Source {
    pub text: String,
    pub bom: bool,
    pub gen: String,
}

/// 16 hex chars of SHA-256 over the BOM-less text.
pub(super) fn compute_gen(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))[..16].to_owned()
}

pub(super) fn io_refusal(e: &std::io::Error, call: &str, path: &Path) -> Refusal {
    io_error(e, call, path)
}
fn io_error(e: &std::io::Error, call: &str, path: &Path) -> Refusal {
    let shown = path.display();
    match e.kind() {
        std::io::ErrorKind::NotFound => refuse(404, "ENOENT", format!("ENOENT: no such file or directory, {call} '{shown}'")),
        _ if e.raw_os_error() == Some(20) => refuse(400, "ENOTDIR", format!("ENOTDIR: not a directory, {call} '{shown}'")),
        std::io::ErrorKind::PermissionDenied => refuse(403, "EACCES", format!("EACCES: permission denied, {call} '{shown}'")),
        // Bun names the stat that failed `statx`.
        _ if e.raw_os_error() == Some(36) => refuse(500, "ENAMETOOLONG", format!("ENAMETOOLONG: name too long, {} '{shown}'", if call == "lstat" { "statx" } else { call })),
        _ => refuse(500, "EFAIL", e.to_string()),
    }
}

pub(super) fn denied() -> Refusal {
    // A refusal the preview guard decided: a plain error with a status and no code.
    crate::design_comments::model::refuse_plain(403, "EFAIL", "Preview path is not allowed")
}

/// `<slug>/<rel>` inside the design folder `dir` (already a real path), as the preview scope
/// resolves it: no hidden segment, real path still inside the folder. `rel` is a safe entry or a
/// stylesheet path the caller built from one.
pub(super) fn scoped_file(dir: &Path, rel: &str) -> Result<PathBuf, Refusal> {
    if rel.is_empty() || rel.contains(['\\', '\0', ':']) {
        return Err(denied());
    }
    let mut candidate = dir.to_path_buf();
    for part in rel.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                candidate.pop();
            }
            p => candidate.push(p),
        }
    }
    if !candidate.starts_with(dir) || candidate == dir {
        return Err(denied());
    }
    contained_file(dir, &candidate)
}

/// `candidate` as its real path, refused unless both spellings stay inside `root` and pass the
/// asset guard (TS `containedFile`): no hidden segment, a web-asset extension.
pub(super) fn contained_file(root: &Path, candidate: &Path) -> Result<PathBuf, Refusal> {
    let guard = |path: &Path| -> Result<(), Refusal> {
        let inside = path.strip_prefix(root).map_err(|_| denied())?;
        if inside.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.')) {
            return Err(denied());
        }
        let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy().to_ascii_lowercase())).unwrap_or_default();
        if !PREVIEW_EXTENSIONS.contains(&ext.as_str()) {
            return Err(denied());
        }
        Ok(())
    };
    guard(candidate)?;
    let inside = candidate.strip_prefix(root).map_err(|_| denied())?;
    let real = fs::canonicalize(candidate).map_err(|e| {
        // Bun's realpath walks the path with lstat and names the component that failed.
        let mut at = root.to_path_buf();
        for part in inside.components() {
            at.push(part);
            if let Err(walk) = fs::symlink_metadata(&at) {
                return io_error(&walk, "lstat", candidate);
            }
        }
        io_error(&e, "realpath", candidate)
    })?;
    guard(&real)?;
    Ok(real)
}

/// Web assets a preview may load (TS `PREVIEW_ASSET_EXTENSIONS`).
const PREVIEW_EXTENSIONS: [&str; 26] = [
    ".html", ".htm", ".css", ".js", ".mjs", ".json", ".png", ".jpg", ".jpeg", ".gif", ".webp", ".avif", ".svg", ".ico", ".mp4", ".webm",
    ".mov", ".mp3", ".wav", ".ogg", ".m4a", ".woff", ".woff2", ".ttf", ".otf", ".vtt",
];

/// Whether the file's extension is one a preview may load.
pub(super) fn web_asset(path: &Path) -> bool {
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy().to_ascii_lowercase())).unwrap_or_default();
    PREVIEW_EXTENSIONS.contains(&ext.as_str())
}

/// Read one regular file without following a link swapped in, up to `max` bytes.
pub(super) fn read_bytes(abs: &Path, max: Option<u64>) -> Result<Vec<u8>, Refusal> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc_flags())
        .open(abs)
        .map_err(|e| io_error(&e, "open", abs))?;
    let meta = file.metadata().map_err(|e| io_error(&e, "fstat", abs))?;
    if !meta.is_file() {
        return Err(refuse(403, "ENOTREG", format!("Not a regular file: {}", abs.display())));
    }
    if let Some(max) = max.filter(|m| meta.len() > *m) {
        return Err(refuse(413, "ETOOBIG", format!("File exceeds {max} bytes: {}", abs.display())));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.read_to_end(&mut bytes).map_err(|e| io_error(&e, "read", abs))?;
    Ok(bytes)
}

/// `O_NOFOLLOW | O_NONBLOCK`: a link or FIFO swapped in after the walk is refused, not followed or waited on.
fn libc_flags() -> i32 {
    (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32
}

/// The file as BOM-less text and its gen; not UTF-8 is a 422.
pub(super) fn read_source(abs: &Path, max: Option<u64>) -> Result<Source, Refusal> {
    let bytes = read_bytes(abs, Some(max.unwrap_or(MAX_SOURCE_BYTES)))?;
    let raw = String::from_utf8(bytes).map_err(|_| refuse(422, "ENOTUTF8", "Design file is not valid UTF-8"))?;
    let bom = raw.starts_with(BOM);
    let text = if bom { raw[BOM.len_utf8()..].to_owned() } else { raw };
    let gen = compute_gen(&text);
    Ok(Source { text, bom, gen })
}

/// Write so a reader sees the old or the new file, never half of one; the BOM it was read with
/// comes back. Returns the new gen.
pub(super) fn write_source(abs: &Path, text: &str, bom: bool) -> Result<String, Refusal> {
    if text.starts_with(BOM) {
        return Err(refuse(400, "EBOM", "Source text must not start with a BOM"));
    }
    let dir = abs.parent().ok_or_else(|| refuse(500, "EFAIL", "no parent directory"))?;
    let tmp = dir.join(format!(".tmp-{}-{}", &uuid::Uuid::new_v4().simple().to_string()[..8], jiff::Timestamp::now().as_millisecond()));
    let data = if bom { format!("{BOM}{text}") } else { text.to_owned() };
    fs::write(&tmp, data).map_err(|e| io_error(&e, "open", &tmp))?;
    if let Err(e) = fs::rename(&tmp, abs) {
        let _ = fs::remove_file(&tmp);
        return Err(io_error(&e, "rename", abs));
    }
    Ok(compute_gen(text))
}
