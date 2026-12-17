//! Checks and copies files attached to a manager report (`report_to_assistant { files }`), matching
//! TS `shared/card-files.ts`, `card-file-path-check.ts`, `card-files-store.ts`, and `card-file-staging.ts`.
use super::{open::SourceRules, valid_id};
use crate::assistant::{
    private_paths::{self, Places},
    telegram::card_format::format_file_size,
};
use crate::vault::scrubber::TurnSecretScrubber;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub const REPORT_FILES_MAX: usize = 6;
pub const CARD_FILE_MAX_BYTES: u64 = 500 * 1024 * 1024;
pub const REPORT_FILE_PATH_MAX: usize = 1024;
pub const TELEGRAM_UPLOAD_MAX_BYTES: u64 = 50 * 1024 * 1024;
const VAULT_SCAN_BYTES: usize = 8 * 1024 * 1024;
const CARD_FILE_TTL_MS: i64 = 30 * 24 * 60 * 60_000;
const CARD_FILES_MAX_BYTES: u64 = 5 * 1024 * 1024 * 1024;

const SECRET_NAMES: &[&str] = &[
    ".netrc",
    "_netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    ".pgpass",
    ".my.cnf",
    ".vault-token",
    ".envrc",
    "credentials",
    "credentials.json",
    "credentials.yml",
    "credentials.yaml",
    "client_secret.json",
    "service-account.json",
    "secrets.json",
    "secrets.yml",
    "secrets.yaml",
    "auth.json",
    ".credentials.json",
    "id_rsa",
    "id_dsa",
    "id_ecdsa",
    "id_ed25519",
    "id_ecdsa_sk",
    "id_ed25519_sk",
    "authorized_keys",
    "known_hosts",
    "ppm.db",
    "ppm.dev.db",
];

const SECRET_EXTENSIONS: &[&str] = &[
    ".pem", ".key", ".p12", ".pfx", ".jks", ".keystore", ".kdbx", ".ppk", ".gpg", ".pgp", ".asc",
    ".ovpn", ".tfstate", ".tfvars", ".age",
];

const SECRET_SEGMENTS: &[&str] = &[
    ".git",
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".password-store",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardFile {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub kind: String,
    pub mime: String,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredCardFile {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub kind: String,
    pub mime: String,
    pub sha256: String,
    #[serde(rename = "projectPath")]
    pub project_path: String,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    /// Where the manager's file was when the card took it, so Read can open the file itself
    /// (`open.rs`). Recorded only for a path the editor's rules allowed then; never sent to a client.
    #[serde(rename = "sourcePath", default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
}

impl StoredCardFile {
    pub fn public(&self) -> CardFile {
        CardFile {
            id: self.id.clone(),
            name: self.name.clone(),
            size: self.size,
            kind: self.kind.clone(),
            mime: self.mime.clone(),
            sha256: self.sha256.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckedFile {
    pub real_path: PathBuf,
    pub name: String,
    pub size: u64,
}

pub struct StagedFiles {
    pub by_path: HashMap<String, Result<CardFile, String>>,
    pub copied: Vec<String>,
}

/// Where an Ogg stream's first packet starts: after the 27-byte page header and its segment table.
fn ogg_first_packet(head: &[u8]) -> &[u8] {
    if !head.starts_with(b"OggS") || head.len() < 27 {
        return &[];
    }
    head.get(27 + usize::from(head[26])..).unwrap_or(&[])
}

/// An Ogg file whose first stream is Opus: what Telegram's `sendVoice` takes as a voice note.
pub fn is_ogg_opus(head: &[u8]) -> bool {
    ogg_first_packet(head).starts_with(b"OpusHead")
}

/// The audio a card plays in an `<audio>` player, read from the first bytes: WAV, MP3, FLAC, Ogg
/// (Opus, Vorbis or FLAC inside) and M4A/M4B, as the MIME type it is served as. None for anything else.
pub fn sniff_audio(head: &[u8]) -> Option<&'static str> {
    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WAVE" {
        return Some("audio/wav");
    }
    if head.starts_with(b"ID3") {
        return Some("audio/mpeg");
    }
    // An MPEG audio frame: 11 sync bits, then layer III (MP3). A bare AAC (ADTS) stream is left out.
    if head.len() >= 2 && head[0] == 0xff && (head[1] & 0xe0) == 0xe0 && (head[1] & 0x06) == 0x02 {
        return Some("audio/mpeg");
    }
    if head.starts_with(b"fLaC") {
        return Some("audio/flac");
    }
    let packet = ogg_first_packet(head);
    if packet.starts_with(b"OpusHead") || packet.starts_with(b"\x01vorbis") || packet.starts_with(b"\x7fFLAC") {
        return Some("audio/ogg");
    }
    if head.len() >= 12 && &head[4..8] == b"ftyp" && matches!(&head[8..12], b"M4A " | b"M4B ") {
        return Some("audio/mp4");
    }
    None
}

/// Sniffs `(kind, mime)` from the first bytes of a file. HTML and SVG are deliberately `other`.
pub fn sniff_card_file(head: &[u8]) -> (&'static str, &'static str) {
    if head.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]) {
        return ("image", "image/png");
    }
    if head.starts_with(&[0xff, 0xd8, 0xff]) {
        return ("image", "image/jpeg");
    }
    if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        return ("image", "image/gif");
    }
    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        return ("image", "image/webp");
    }
    if head.starts_with(b"%PDF-") {
        return ("pdf", "application/pdf");
    }
    if let Some(mime) = sniff_audio(head) {
        return ("audio", mime);
    }
    if head.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        return ("video", "video/webm");
    }
    if head.len() >= 12 && &head[4..8] == b"ftyp" {
        let brand = &head[8..12];
        if brand == b"qt  " {
            return ("video", "video/quicktime");
        }
        if matches!(
            brand,
            b"heic" | b"heix" | b"hevc" | b"mif1" | b"msf1" | b"avif" | b"avis"
        ) {
            return ("other", "application/octet-stream");
        }
        return ("video", "video/mp4");
    }
    ("other", "application/octet-stream")
}

fn is_ssh_key_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("id_") else {
        return false;
    };
    let stem = rest.strip_suffix(".pub").unwrap_or(rest);
    !stem.is_empty()
        && stem
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

pub fn secret_file_name_reason(path: &str) -> Option<String> {
    let segments: Vec<String> = path
        .split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let name = segments.last().map(String::as_str).unwrap_or("");
    for seg in segments.iter().take(segments.len().saturating_sub(1)) {
        if SECRET_SEGMENTS.contains(&seg.as_str()) {
            return Some(format!("it is inside a {seg} folder"));
        }
    }
    if name == ".env" || name.starts_with(".env.") || name.ends_with(".env") {
        return Some("it is an environment file (.env), which holds secrets".into());
    }
    if SECRET_NAMES.contains(&name) {
        return Some("its name is that of a credential or key file".into());
    }
    if is_ssh_key_name(name) {
        return Some("it is an SSH key".into());
    }
    if SECRET_EXTENSIONS.iter().any(|ext| name.ends_with(ext)) {
        return Some("it is a key or key-store file".into());
    }
    None
}

fn expand_home(raw: &str, home: &Path) -> PathBuf {
    if raw == "~" {
        return home.to_owned();
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        return home.join(rest);
    }
    PathBuf::from(raw)
}

fn root_spellings(roots: &[PathBuf], home: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for root in roots {
        let s = root.to_string_lossy();
        if s.is_empty() || s.starts_with("\\\\") || s.starts_with("//") {
            continue;
        }
        let abs = private_paths::resolve(&expand_home(&s, home));
        if !out.contains(&abs) {
            out.push(abs.clone());
        }
        if let Ok(real) = fs::canonicalize(&abs) {
            if !out.contains(&real) {
                out.push(real);
            }
        }
    }
    out
}

fn inside_any(path: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| private_paths::is_inside(path, root))
}

fn looks_like_text(head: &[u8]) -> bool {
    let n = head.len().min(8192);
    !head[..n].contains(&0)
}

fn shown_path(text: &str) -> String {
    let units = text.encode_utf16().count();
    if units <= 80 {
        return text.to_owned();
    }
    let mut kept = String::new();
    let mut count = 0usize;
    for ch in text.chars().rev() {
        let len = ch.len_utf16();
        if count + len > 79 {
            break;
        }
        count += len;
        kept.push(ch);
    }
    let tail: String = kept.chars().rev().collect();
    format!("…{tail}")
}

/// Checks whether `raw` names a file a manager may attach to a card.
pub fn check_report_file_path(
    raw: &str,
    project_path: &Path,
    allowed_dirs: &[String],
    places: &Places,
) -> Result<CheckedFile, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Err("Each of `files` is a path to a file.".into());
    }
    if text.encode_utf16().count() > REPORT_FILE_PATH_MAX {
        return Err(format!("A path is at most {REPORT_FILE_PATH_MAX} characters."));
    }
    let shown = shown_path(text);
    let refuse = |why: &str| Err(format!("\"{shown}\" cannot be attached: {why}."));
    if text.bytes().any(|b| matches!(b, b'\0' | b'\r' | b'\n')) {
        return refuse("the path has a control character in it");
    }
    let expanded = expand_home(text, &places.home);
    let written = if expanded.is_absolute() {
        private_paths::resolve(&expanded)
    } else {
        private_paths::resolve(&project_path.join(&expanded))
    };
    let written_str = written.to_string_lossy();
    if written_str.starts_with("\\\\") || written_str.starts_with("//") {
        return refuse("it is a network or device path");
    }

    let mut raw_roots = vec![project_path.to_owned()];
    raw_roots.extend(allowed_dirs.iter().map(|d| expand_home(d, &places.home)));
    let allowed = root_spellings(&raw_roots, &places.home);
    if !inside_any(&written, &allowed) {
        return refuse(
            "it is outside this project's folder and the folders allowed in Settings → PPM Assistant → Files on cards",
        );
    }
    if let Some(reason) = secret_file_name_reason(&written_str) {
        return refuse(&reason);
    }

    let Ok(real) = fs::canonicalize(&written) else {
        return refuse("there is no such file");
    };
    if !inside_any(&real, &allowed) {
        return refuse("it is a link to a file outside the allowed folders");
    }
    let real_str = real.to_string_lossy();
    if let Some(reason) = secret_file_name_reason(&real_str) {
        return refuse(&reason);
    }

    let mut check_paths = vec![written.clone()];
    if real != written {
        check_paths.push(real.clone());
    }
    for p in &check_paths {
        if private_paths::is_private_path(p, places, &raw_roots) {
            return refuse("it is in a private folder (PPM's own folder or a credential store)");
        }
    }

    let (link, st) = match (fs::symlink_metadata(&real), fs::metadata(&real)) {
        (Ok(l), Ok(s)) => (l, s),
        _ => return refuse("it could not be read"),
    };
    if link.file_type().is_symlink() || !st.is_file() {
        return refuse("it is not an ordinary file");
    }
    let size = st.len();
    if size == 0 {
        return refuse("it is empty");
    }
    if size > CARD_FILE_MAX_BYTES {
        return refuse(&format!(
            "it is {}, over the {} a card holds",
            format_file_size(size),
            format_file_size(CARD_FILE_MAX_BYTES)
        ));
    }
    let name = real
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(CheckedFile {
        real_path: real,
        name,
        size,
    })
}

pub fn store_card_file(
    home: &Path,
    real_path: &Path,
    name: &str,
    project_path: &Path,
    source_path: Option<String>,
    scrubber: &TurnSecretScrubber,
) -> Result<StoredCardFile, String> {
    let dir = home.join("card-files");
    fs::create_dir_all(&dir).map_err(|e| format!("\"{name}\" could not be copied ({e})"))?;
    let id = uuid::Uuid::new_v4().simple().to_string();
    let part = dir.join(format!("{id}.part"));

    let before_id = crate::platform::path_identity_nofollow(real_path)
        .map_err(|_| format!("\"{name}\" changed before it could be copied"))?;

    let mut src = crate::platform::open_regular_nofollow(real_path)
        .map_err(|_| format!("\"{name}\" changed before it could be copied"))?;

    let st = src
        .metadata()
        .map_err(|e| format!("\"{name}\" could not be copied ({e})"))?;
    let after_id = crate::platform::file_identity(&src)
        .map_err(|e| format!("\"{name}\" could not be copied ({e})"))?;
    if !st.is_file() || (before_id.1 != 0 && after_id.1 != 0 && before_id != after_id) {
        return Err(format!("\"{name}\" changed before it could be copied"));
    }

    let mut hasher = Sha256::new();
    let mut head = Vec::with_capacity(8192);
    let mut size = 0u64;
    let copy_res = (|| -> std::io::Result<()> {
        let mut out = File::create(&part)?;
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            let chunk = &buf[..n];
            if head.len() < 8192 {
                let take = (8192 - head.len()).min(n);
                head.extend_from_slice(&chunk[..take]);
            }
            hasher.update(chunk);
            out.write_all(chunk)?;
            size += n as u64;
            if size > CARD_FILE_MAX_BYTES {
                return Err(std::io::Error::other(format!(
                    "\"{name}\" grew past the {} limit while copying",
                    format_file_size(CARD_FILE_MAX_BYTES)
                )));
            }
        }
        out.flush()
    })();
    if let Err(e) = copy_res {
        let _ = fs::remove_file(&part);
        return Err(format!("\"{name}\" could not be copied ({e})"));
    }

    let (kind, mime) = sniff_card_file(&head);
    if kind == "other" && looks_like_text(&head) && scrubber.any() {
        let scan_res = (|| -> std::io::Result<Option<String>> {
            let mut f = File::open(&part)?;
            let take = (size as usize).min(VAULT_SCAN_BYTES);
            let mut buf = vec![0u8; take];
            let read = f.read(&mut buf)?;
            buf.truncate(read);
            let text = String::from_utf8_lossy(&buf);
            Ok(scrubber.find(&text, None))
        })();
        match scan_res {
            Ok(Some(leaked)) => {
                let _ = fs::remove_file(&part);
                return Err(format!(
                    "\"{name}\" contains the value of the vault item \"{leaked}\"; vault values never leave PPM"
                ));
            }
            Ok(None) => {}
            Err(e) => {
                let _ = fs::remove_file(&part);
                return Err(format!("\"{name}\" could not be copied ({e})"));
            }
        }
    }

    let stored = StoredCardFile {
        id: id.clone(),
        name: name.to_owned(),
        size,
        kind: kind.to_owned(),
        mime: mime.to_owned(),
        sha256: format!("{:x}", hasher.finalize()),
        project_path: project_path.to_string_lossy().into_owned(),
        created_at: jiff::Timestamp::now()
            .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string(),
        source_path,
    };
    let bin_path = dir.join(format!("{id}.bin"));
    let meta_path = dir.join(format!("{id}.json"));
    if let Err(e) = fs::rename(&part, &bin_path) {
        let _ = fs::remove_file(&part);
        return Err(format!("\"{name}\" could not be copied ({e})"));
    }
    if let Err(e) = fs::write(
        &meta_path,
        serde_json::to_string(&stored).unwrap_or_default(),
    ) {
        let _ = fs::remove_file(&bin_path);
        return Err(format!("\"{name}\" could not be copied ({e})"));
    }
    Ok(stored)
}

/// A card file's record as stored, `sourcePath` included (`/info` answers the public part only).
pub(crate) fn read_stored(home: &Path, id: &str) -> Option<StoredCardFile> {
    let dir = home.join("card-files");
    let (_, _) = super::stored(&dir, id)?;
    let meta = super::regular(dir.join(format!("{id}.json")))?;
    let stored: StoredCardFile = serde_json::from_reader(meta.take(1024 * 1024)).ok()?;
    (stored.id == id).then_some(stored)
}

pub fn remove_card_file(home: &Path, id: &str) {
    if !valid_id(id) {
        return;
    }
    let dir = home.join("card-files");
    // `smooth.*`: the Smooth copies older builds made (TS b008b2d23 dropped them), swept with their file.
    for suffix in ["bin", "json", "telegram.mp4", "smooth.mp4", "smooth.json"] {
        let _ = fs::remove_file(dir.join(format!("{id}.{suffix}")));
    }
    crate::files::card_view::remove_view_copy(home, id);
}

pub fn prune_card_files(home: &Path, now_ms: i64) {
    let dir = home.join("card-files");
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    let mut kept: Vec<(String, i64, u64)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".part") {
            if let Ok(st) = entry.metadata() {
                if let Ok(mtime) = st.modified() {
                    let ms = mtime
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(now_ms);
                    if now_ms - ms > 60 * 60_000 {
                        let _ = fs::remove_file(entry.path());
                    }
                }
            }
            continue;
        }
        let Some(id) = name.strip_suffix(".bin") else {
            continue;
        };
        if !valid_id(id) {
            continue;
        }
        if let Ok(st) = entry.metadata() {
            let ms = st
                .modified()
                .ok()
                .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(now_ms);
            kept.push((id.to_owned(), ms, st.len()));
        }
    }
    kept.sort_by(|a, b| b.1.cmp(&a.1));
    let mut total = 0u64;
    for (id, at, size) in kept {
        total = total.saturating_add(size);
        if now_ms - at <= CARD_FILE_TTL_MS && total <= CARD_FILES_MAX_BYTES {
            continue;
        }
        remove_card_file(home, &id);
    }
}

pub fn stage_report_files(
    home: &Path,
    paths: &[String],
    project_path: &Path,
    allowed_dirs: &[String],
    places: &Places,
    sources: Option<&SourceRules>,
    scrubber: &TurnSecretScrubber,
) -> StagedFiles {
    prune_card_files(home, jiff::Timestamp::now().as_millisecond());
    let mut by_path: HashMap<String, Result<CardFile, String>> = HashMap::new();
    let mut copied = Vec::new();
    let mut real_seen: HashMap<PathBuf, CardFile> = HashMap::new();
    for path in paths {
        if by_path.contains_key(path) {
            continue;
        }
        let checked = match check_report_file_path(path, project_path, allowed_dirs, places) {
            Ok(c) => c,
            Err(err) => {
                by_path.insert(path.clone(), Err(err));
                break;
            }
        };
        if let Some(existing) = real_seen.get(&checked.real_path) {
            by_path.insert(path.clone(), Ok(existing.clone()));
            continue;
        }
        // Kept only when the editor's rules would open it now; Read checks again when it is pressed.
        let source = sources
            .filter(|rules| rules.target(&checked.real_path).is_some())
            .map(|_| checked.real_path.to_string_lossy().into_owned());
        match store_card_file(home, &checked.real_path, &checked.name, project_path, source, scrubber) {
            Ok(stored) => {
                copied.push(stored.id.clone());
                let file = stored.public();
                real_seen.insert(checked.real_path, file.clone());
                by_path.insert(path.clone(), Ok(file));
            }
            Err(err) => {
                by_path.insert(path.clone(), Err(err));
                break;
            }
        }
    }
    StagedFiles { by_path, copied }
}

pub fn discard_staged_files(home: &Path, ids: &[String]) {
    let mut seen = HashSet::new();
    for id in ids {
        if seen.insert(id) {
            remove_card_file(home, id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn test_places(home: &Path, ppm_dir: &Path) -> Places {
        Places {
            home: home.to_owned(),
            ppm_dir: ppm_dir.to_owned(),
            backups: vec![home.join(".ppm-backups")],
            env: HashMap::new(),
        }
    }

    #[test]
    fn sniffs_known_headers_and_forces_html_and_svg_to_other() {
        assert_eq!(
            sniff_card_file(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0]),
            ("image", "image/png")
        );
        assert_eq!(sniff_card_file(b"\xff\xd8\xff\xe0"), ("image", "image/jpeg"));
        assert_eq!(sniff_card_file(b"GIF89a..."), ("image", "image/gif"));
        assert_eq!(sniff_card_file(b"RIFF\x00\x00\x00\x00WEBP"), ("image", "image/webp"));
        assert_eq!(sniff_card_file(b"%PDF-1.7\n"), ("pdf", "application/pdf"));
        assert_eq!(sniff_card_file(b"\x1a\x45\xdf\xa3..."), ("video", "video/webm"));
        assert_eq!(sniff_card_file(b"\x00\x00\x00\x18ftypmp42"), ("video", "video/mp4"));
        assert_eq!(sniff_card_file(b"\x00\x00\x00\x14ftypqt  "), ("video", "video/quicktime"));
        assert_eq!(
            sniff_card_file(b"\x00\x00\x00\x18ftypheic"),
            ("other", "application/octet-stream")
        );
        assert_eq!(sniff_card_file(b"\x00\x00\x00\x18ftypM4A "), ("audio", "audio/mp4"));
        assert_eq!(
            sniff_card_file(b"<html><script>alert(1)</script></html>"),
            ("other", "application/octet-stream")
        );
        assert_eq!(
            sniff_card_file(b"<svg xmlns='http://www.w3.org/2000/svg'/>"),
            ("other", "application/octet-stream")
        );
    }

    /// An Ogg page with one segment, its first packet starting with `packet`.
    fn ogg_head(packet: &[u8]) -> Vec<u8> {
        let mut b = b"OggS\0\x02".to_vec();
        b.resize(26, 0);
        b.extend([1, 19]);
        b.extend(packet);
        b
    }

    #[test]
    fn sniffs_wav_mp3_ogg_m4a_and_flac_as_audio() {
        assert_eq!(sniff_card_file(b"RIFF\x24\0\0\0WAVEfmt "), ("audio", "audio/wav"));
        assert_eq!(sniff_card_file(b"ID3\x04\0\0\0\0\0\0"), ("audio", "audio/mpeg"));
        assert_eq!(sniff_card_file(&[0xff, 0xfb, 0x90, 0x64]), ("audio", "audio/mpeg"));
        assert_eq!(sniff_card_file(&ogg_head(b"OpusHead\x01\x01")), ("audio", "audio/ogg"));
        assert_eq!(sniff_card_file(&ogg_head(b"\x01vorbis\0\0")), ("audio", "audio/ogg"));
        assert_eq!(sniff_card_file(b"\x00\x00\x00\x20ftypM4B \0\0\0\0"), ("audio", "audio/mp4"));
        assert_eq!(sniff_card_file(b"fLaC\0\0\0\x22"), ("audio", "audio/flac"));
        assert!(is_ogg_opus(&ogg_head(b"OpusHead\x01\x01")));
        assert!(!is_ogg_opus(&ogg_head(b"\x01vorbis\0\0")));
        // Ogg that is not one of those (Theora video), a RIFF that is not WAVE, a bare AAC stream: not played.
        assert_eq!(sniff_card_file(&ogg_head(b"\x80theora\0")), ("other", "application/octet-stream"));
        assert_eq!(sniff_card_file(b"RIFF\0\0\0\0AVI LIST"), ("other", "application/octet-stream"));
        assert_eq!(sniff_card_file(&[0xff, 0xf1, 0x50, 0x80]), ("other", "application/octet-stream"));
    }

    #[test]
    fn refuses_escape_symlinks_secrets_private_dirs_and_empty_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let home = root.join("home");
        let ppm_dir = home.join(".ppm");
        let project = root.join("project");
        let outside = root.join("outside");
        fs::create_dir_all(project.join(".git")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&ppm_dir).unwrap();
        fs::write(project.join("report.txt"), "hello").unwrap();
        fs::write(project.join("empty.txt"), "").unwrap();
        fs::write(project.join(".env"), "SECRET=1").unwrap();
        fs::write(project.join("prod.env"), "SECRET=1").unwrap();
        fs::write(project.join("tls.pem"), "key").unwrap();
        fs::write(project.join(".git/config"), "[core]").unwrap();
        fs::write(outside.join("secret.txt"), "nope").unwrap();
        fs::write(ppm_dir.join("notes.txt"), "private").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.join("secret.txt"), project.join("escape-link.txt"))
            .unwrap();

        let places = test_places(&home, &ppm_dir);
        assert!(check_report_file_path("report.txt", &project, &[], &places).is_ok());
        assert!(check_report_file_path("../outside/secret.txt", &project, &[], &places)
            .unwrap_err()
            .contains("outside this project's folder"));
        #[cfg(unix)]
        assert!(check_report_file_path("escape-link.txt", &project, &[], &places)
            .unwrap_err()
            .contains("link to a file outside"));
        assert!(check_report_file_path(".env", &project, &[], &places)
            .unwrap_err()
            .contains(".env"));
        assert!(check_report_file_path("prod.env", &project, &[], &places)
            .unwrap_err()
            .contains(".env"));
        assert!(check_report_file_path("tls.pem", &project, &[], &places)
            .unwrap_err()
            .contains("key or key-store"));
        assert!(check_report_file_path(".git/config", &project, &[], &places)
            .unwrap_err()
            .contains(".git"));
        assert!(check_report_file_path("empty.txt", &project, &[], &places)
            .unwrap_err()
            .contains("empty"));
        // Even if the user listed PPM's own folder in allowed_dirs, private path guard still refuses it.
        assert!(check_report_file_path(
            ppm_dir.join("notes.txt").to_str().unwrap(),
            &project,
            &[ppm_dir.to_string_lossy().into_owned()],
            &places
        )
        .unwrap_err()
        .contains("private folder"));
    }

    #[test]
    fn stages_deduplicates_scans_vault_and_discards_copies() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let home = root.join("home");
        let ppm_home = root.join("ppm-home");
        let project = root.join("project");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&ppm_home).unwrap();
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("plain.txt"), "release notes").unwrap();
        fs::write(project.join("leak.txt"), "token is super-secret-vault-value-12345").unwrap();
        let places = test_places(&home, &ppm_home);
        let scrubber = TurnSecretScrubber::default();
        scrubber.hold(
            "s1",
            &[("API Key".into(), "super-secret-vault-value-12345".into())],
        );

        let staged = stage_report_files(
            &ppm_home,
            &["plain.txt".into(), "./plain.txt".into()],
            &project,
            &[],
            &places,
            None,
            &scrubber,
        );
        assert_eq!(staged.copied.len(), 1);
        let f1 = staged.by_path["plain.txt"].as_ref().unwrap();
        let f2 = staged.by_path["./plain.txt"].as_ref().unwrap();
        assert_eq!(f1.id, f2.id);
        assert!(ppm_home.join(format!("card-files/{}.bin", f1.id)).exists());
        discard_staged_files(&ppm_home, &staged.copied);
        assert!(!ppm_home.join(format!("card-files/{}.bin", f1.id)).exists());

        let leaked = stage_report_files(
            &ppm_home,
            &["leak.txt".into()],
            &project,
            &[],
            &places,
            None,
            &scrubber,
        );
        assert!(leaked.copied.is_empty());
        assert!(leaked.by_path["leak.txt"]
            .as_ref()
            .unwrap_err()
            .contains("vault item \"API Key\""));
    }
}
