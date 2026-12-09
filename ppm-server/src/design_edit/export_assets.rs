//! What an export may read from a design folder, and the zip it builds (TS `design-safe-walk.ts`,
//! `design-export-asset-reader.ts` and `design-zip-export.ts`).
use super::{
    source::{self, io_refusal},
    style_sources::{systems_alias_tail, valid_system_id},
};
use crate::{
    design_comments::{model::{refuse, Refusal}, store::private},
    design_crud::store::designs_root,
    Server,
};
use axum::body::{Body, Bytes};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub(super) const MAX_ZIP_FILES: usize = 5000;
pub(super) const MAX_ZIP_BYTES: u64 = 512 * 1024 * 1024;
const SHARED_FILES: [&str; 2] = ["tokens.css", "DESIGN.md"];
const SYSTEMS_REF_SCAN_BYTES: u64 = 512 * 1024;

pub(super) struct WalkEntry {
    pub rel: String,
    pub abs: PathBuf,
    pub size: u64,
}

fn walk_refusal(status: u16, code: &'static str, message: impl Into<String>) -> Refusal {
    refuse(status, code, message)
}

fn lstat_or_none(path: &Path) -> Result<Option<fs::Metadata>, Refusal> {
    match fs::symlink_metadata(path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(20) => Ok(None),
        Err(e) => Err(io_refusal(&e, "lstat", path)),
    }
}

fn assert_contained(s: &Server, abs: &Path, real_root: &Path) -> Result<(), Refusal> {
    let real = fs::canonicalize(abs).map_err(|e| io_refusal(&e, "realpath", abs))?;
    if !real.starts_with(real_root) {
        return Err(walk_refusal(403, "EOUTSIDE", format!("Entry resolves outside the design: {}", abs.display())));
    }
    if private(s, abs) || private(s, &real) {
        return Err(walk_refusal(403, "ECREDENTIAL", "Refusing to read a credential path"));
    }
    Ok(())
}

/// Every regular file under `root` in a stable (sorted) order, as the safe walker yields them.
pub(super) fn walk_tree(s: &Server, root: &Path, skip_dot_design: bool) -> Result<Vec<WalkEntry>, Refusal> {
    let meta = fs::symlink_metadata(root).map_err(|e| io_refusal(&e, "lstat", root))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(walk_refusal(403, "EROOT", "Walk root must be a real directory"));
    }
    let real_root = fs::canonicalize(root).map_err(|e| io_refusal(&e, "realpath", root))?;
    if private(s, root) || private(s, &real_root) {
        return Err(walk_refusal(403, "ECREDENTIAL", "Refusing to walk a credential path"));
    }
    let mut out = Vec::new();
    walk(s, &real_root, &real_root, "", 0, skip_dot_design, &mut out)?;
    Ok(out)
}

fn walk(s: &Server, real_root: &Path, dir: &Path, rel_dir: &str, depth: usize, skip: bool, out: &mut Vec<WalkEntry>) -> Result<(), Refusal> {
    if depth > 32 {
        return Err(walk_refusal(403, "EDEPTH", "Design tree nests deeper than 32 levels"));
    }
    let mut names: Vec<String> = fs::read_dir(dir)
        .map_err(|e| io_refusal(&e, "scandir", dir))?
        .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect::<Result<_, _>>()
        .map_err(|e| io_refusal(&e, "scandir", dir))?;
    names.sort_by_cached_key(|n| n.encode_utf16().collect::<Vec<_>>());
    for name in names {
        if depth == 0 && skip && name == ".design" {
            continue;
        }
        let abs = dir.join(&name);
        let rel = if rel_dir.is_empty() { name.clone() } else { format!("{rel_dir}/{name}") };
        let Some(entry) = lstat_or_none(&abs)? else { continue };
        if entry.file_type().is_symlink() {
            continue;
        }
        if entry.is_dir() {
            assert_contained(s, &abs, real_root)?;
            walk(s, real_root, &abs, &rel, depth + 1, skip, out)?;
        } else if entry.is_file() {
            assert_contained(s, &abs, real_root)?;
            out.push(WalkEntry { rel, abs, size: entry.len() });
        }
    }
    Ok(())
}

pub(super) enum Asset {
    Bytes(Vec<u8>),
    Missing,
    Refused,
    TooLarge,
}

/// How the standalone export reads the files a page links: by path relative to the design folder,
/// through the same guards as everything else that reads a design tree.
pub(super) struct Reader<'a> {
    pub s: &'a Server,
    pub dir: &'a Path,
    pub designs: &'a Path,
}

fn hidden_or_parent(seg: &str) -> bool {
    seg == ".." || seg.starts_with('.')
}

impl Reader<'_> {
    /// `rel` is `/`-separated and relative to the design folder; `../tokens.css` and
    /// `../systems/…` are the way out.
    pub fn read(&self, rel: &str, max: u64) -> Result<Asset, Refusal> {
        let tokens = rel == "../tokens.css";
        let sys = if tokens {
            None
        } else if rel == "../systems" || rel.starts_with("../systems/") {
            systems_alias_tail(rel.get("../systems/".len()..).unwrap_or("")).map(|(id, rest)| (id.to_owned(), rest.to_owned()))
        } else {
            None
        };
        let root: PathBuf = if tokens {
            self.designs.to_path_buf()
        } else if let Some((id, _)) = &sys {
            if id == "default" { self.designs.to_path_buf() } else { self.designs.join("systems").join(id) }
        } else {
            self.dir.to_path_buf()
        };
        if !tokens && sys.is_none() && (rel.is_empty() || rel.contains(['\0', '\\']) || rel.split('/').any(hidden_or_parent)) {
            return Ok(Asset::Refused);
        }
        if let Some((_, rest)) = &sys {
            if rest.is_empty() || rest.split('/').any(|seg| seg.is_empty() || hidden_or_parent(seg)) {
                return Ok(Asset::Refused);
            }
        }
        let target = if tokens {
            self.designs.join("tokens.css")
        } else if let Some((_, rest)) = &sys {
            let mut t = root.clone();
            t.extend(rest.split('/'));
            t
        } else {
            let mut t = self.dir.to_path_buf();
            t.extend(rel.split('/').filter(|seg| !seg.is_empty() && *seg != "."));
            t
        };
        let Ok(inside) = target.strip_prefix(&root) else { return Ok(Asset::Refused) };
        if inside.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.')) || !source::web_asset(&target) {
            return Ok(Asset::Refused);
        }
        let Some(st) = lstat_or_none(&target)? else { return Ok(Asset::Missing) };
        if st.file_type().is_symlink() || !st.is_file() {
            return Ok(Asset::Refused);
        }
        let real = match fs::canonicalize(&target) {
            Ok(r) => r,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(20) => return Ok(Asset::Missing),
            Err(e) if matches!(e.raw_os_error(), Some(40 | 13 | 1)) => return Ok(Asset::Refused),
            Err(e) => return Err(io_refusal(&e, "realpath", &target)),
        };
        if !real.starts_with(&root) || private(self.s, &target) || private(self.s, &real) {
            return Ok(Asset::Refused);
        }
        if st.len() > max {
            return Ok(Asset::TooLarge);
        }
        match source::read_bytes(&target, Some(max)) {
            Ok(bytes) => Ok(Asset::Bytes(bytes)),
            Err(r) if r.code == "ETOOBIG" => Ok(Asset::TooLarge),
            Err(r) if r.code == "ENOENT" || r.code == "ENOTDIR" => Ok(Asset::Missing),
            Err(r) if r.status == 403 => Ok(Asset::Refused),
            Err(r) => Err(r),
        }
    }
}

pub(super) struct ZipEntry {
    pub name: String,
    pub abs: PathBuf,
}

fn too_large() -> Refusal {
    refuse(413, "ETOOBIG", "Design is too large to export as a zip")
}

/// Every app id the design's own text files reference via `../systems/<id>/`, in first-seen order.
fn referenced_system_ids(s: &Server, design: &Path) -> Result<Vec<String>, Refusal> {
    let mut ids: Vec<String> = Vec::new();
    for entry in walk_tree(s, design, true)? {
        if entry.rel.split('/').any(|part| part.starts_with('.')) {
            continue;
        }
        let ext = Path::new(&entry.rel).extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase())).unwrap_or_default();
        if !matches!(ext.as_str(), ".html" | ".htm" | ".css" | ".js" | ".mjs") || entry.size > SYSTEMS_REF_SCAN_BYTES {
            continue;
        }
        let bytes = source::read_bytes(&entry.abs, Some(SYSTEMS_REF_SCAN_BYTES))?;
        let text = String::from_utf8_lossy(&bytes);
        let mut rest: &str = &text;
        while let Some(at) = rest.find("../systems/") {
            rest = &rest[at + "../systems/".len()..];
            // [a-z0-9][a-z0-9-]{0,62} followed by `/`
            let id: String = rest.chars().take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-').collect();
            if (1..=63).contains(&id.len()) && !id.starts_with('-') && rest[id.len()..].starts_with('/') && valid_system_id(&id) && !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    Ok(ids)
}

/// The files of the zip, in order: `<slug>/**`, the shared files, then each referenced app.
pub(super) fn list_zip_entries(s: &Server, project: &str, slug: &str) -> Result<Vec<ZipEntry>, Refusal> {
    let design = crate::design_comments::resolve_design_dir(s, project, slug)?;
    let root = designs_root(s, project, false)?;
    let mut entries: Vec<ZipEntry> = Vec::new();
    let mut bytes = 0u64;
    let mut add = |name: String, abs: PathBuf, size: u64| -> Result<(), Refusal> {
        bytes += size;
        if entries.len() >= MAX_ZIP_FILES || bytes > MAX_ZIP_BYTES {
            return Err(too_large());
        }
        entries.push(ZipEntry { name, abs });
        Ok(())
    };
    for entry in walk_tree(s, &design, true)? {
        if entry.rel.split('/').any(|part| part.starts_with('.')) {
            continue;
        }
        add(format!("{slug}/{}", entry.rel), entry.abs, entry.size)?;
    }
    let shared = |name: &str, root: &Path| -> Result<Option<(PathBuf, u64)>, Refusal> {
        let abs = root.join(name);
        let Some(st) = lstat_or_none(&abs)? else { return Ok(None) };
        // The same rule as the walker: a regular file or nothing, never a link followed out.
        if st.file_type().is_symlink() || !st.is_file() || private(s, &abs) {
            return Ok(None);
        }
        Ok(Some((abs, st.len())))
    };
    if let Some(root) = &root {
        for name in SHARED_FILES {
            if let Some((abs, size)) = shared(name, root)? {
                add(name.to_owned(), abs, size)?;
            }
        }
        for id in referenced_system_ids(s, &design)? {
            if id == "default" {
                for name in SHARED_FILES {
                    if let Some((abs, size)) = shared(name, root)? {
                        add(format!("systems/{id}/{name}"), abs, size)?;
                    }
                }
                let kit = root.join("kit");
                if lstat_or_none(&kit)?.is_some_and(|m| m.is_dir()) {
                    for entry in walk_tree(s, &kit, true)? {
                        if entry.rel.split('/').any(|p| p.starts_with('.')) {
                            continue;
                        }
                        add(format!("systems/{id}/kit/{}", entry.rel), entry.abs, entry.size)?;
                    }
                }
                continue;
            }
            let dir = root.join("systems").join(&id);
            if !lstat_or_none(&dir)?.is_some_and(|m| m.is_dir()) {
                continue;
            }
            for entry in walk_tree(s, &dir, true)? {
                if entry.rel == "system.json" || entry.rel.split('/').any(|p| p.starts_with('.')) {
                    continue;
                }
                add(format!("systems/{id}/{}", entry.rel), entry.abs, entry.size)?;
            }
        }
    }
    Ok(entries)
}

/// Sends what the zip writer produces down a bounded channel, so memory holds about one file.
struct ChannelWriter {
    tx: tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>,
    buf: Vec<u8>,
}
impl ChannelWriter {
    fn send(&mut self) -> std::io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let chunk = Bytes::from(std::mem::take(&mut self.buf));
        self.tx.blocking_send(Ok(chunk)).map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "the download was closed"))
    }
}
impl Write for ChannelWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(data);
        if self.buf.len() >= 64 * 1024 {
            self.send()?;
        }
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.send()
    }
}

/// The zip as a byte stream; a file that cannot be read part way aborts the stream.
pub(super) fn zip_body(entries: Vec<ZipEntry>, slug: String) -> Body {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(8);
    tokio::task::spawn_blocking(move || {
        let fail = |tx: &tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>, message: String| {
            log_warn!("design-export", "zip {slug}: {message}");
            let _ = tx.blocking_send(Err(std::io::Error::other(message)));
        };
        let mut zip = zip::ZipWriter::new_stream(ChannelWriter { tx: tx.clone(), buf: Vec::new() });
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .compression_level(Some(5))
            .unix_permissions(0o644);
        for entry in entries {
            let bytes = match source::read_bytes(&entry.abs, Some(MAX_ZIP_BYTES)) {
                Ok(b) => b,
                Err(r) => return fail(&tx, r.message),
            };
            if let Err(e) = zip.start_file(entry.name, options).map_err(std::io::Error::other).and_then(|_| zip.write_all(&bytes)) {
                return fail(&tx, e.to_string());
            }
        }
        match zip.finish() {
            Ok(mut writer) => {
                let _ = writer.flush();
            }
            Err(e) => fail(&tx, e.to_string()),
        }
    });
    Body::from_stream(futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|item| (item, rx)) }))
}
