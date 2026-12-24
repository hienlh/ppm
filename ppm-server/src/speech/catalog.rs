//! Whisper binary, model, and VAD catalog + host paths (`whisper-catalog.ts`, `whisper-paths.ts`).
use serde::Serialize;
use std::path::{Path, PathBuf};

pub const WHISPER_BUILD: &str = "b5130";
pub const WHISPER_VERSION: &str = "1.9.4";
pub const MODEL_REPO_REV: &str = "5359861c739e955e79d9a303bcbc70fb988958b1";
pub const VAD_REPO_REV: &str = "9ffd54a1e1ee413ddf265af9913beaf518d1639b";
pub const MACOS_INSTALL_HINT: &str = "brew install whisper.cpp";
pub const MIN_CUDA_VERSION: (u32, u32) = (12, 4);
pub const DEFAULT_MODEL_ID: &str = "large-v3-turbo-q5_0";

#[derive(Clone, Copy, Debug)]
pub struct WhisperAsset {
    pub file: &'static str,
    pub sha256: &'static str,
    pub ext: &'static str,
    pub bytes: u64,
    pub unpacked_bytes: Option<u64>,
}

impl WhisperAsset {
    pub fn url(&self) -> String {
        format!(
            "https://github.com/ggml-org/whisper.cpp/releases/download/{WHISPER_BUILD}/{}",
            self.file
        )
    }
}

#[derive(Clone, Copy, Debug)]
pub struct WhisperModel {
    pub id: &'static str,
    pub file: &'static str,
    pub label: &'static str,
    pub note: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct WhisperStatusModel {
    pub id: &'static str,
    pub label: &'static str,
    pub note: &'static str,
    pub bytes: u64,
}

impl WhisperModel {
    pub fn to_public(self) -> WhisperStatusModel {
        WhisperStatusModel {
            id: self.id,
            label: self.label,
            note: self.note,
            bytes: self.bytes,
        }
    }

    pub fn url(&self) -> String {
        format!(
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/{MODEL_REPO_REV}/{}",
            self.file
        )
    }
}

pub const WHISPER_MODELS: &[WhisperModel] = &[
    WhisperModel {
        id: "base-q5_1",
        file: "ggml-base-q5_1.bin",
        label: "Base",
        note: "Fastest, weakest — usable for English, rough in Vietnamese",
        bytes: 59_707_625,
        sha256: "422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898",
    },
    WhisperModel {
        id: "small-q5_1",
        file: "ggml-small-q5_1.bin",
        label: "Small",
        note: "Middle ground — readable Vietnamese, garbles English words",
        bytes: 190_085_487,
        sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
    },
    WhisperModel {
        id: "large-v3-turbo-q5_0",
        file: "ggml-large-v3-turbo-q5_0.bin",
        label: "Large v3 Turbo",
        note: "Best Vietnamese, keeps English terms — a few seconds per sentence",
        bytes: 574_041_195,
        sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
    },
];

pub const VAD_FILE: &str = "ggml-silero-v5.1.2.bin";
pub const VAD_BYTES: u64 = 885_098;
pub const VAD_SHA256: &str = "29940d98d42b91fbd05ce489f3ecf7c72f0a42f027e4875919a28fb4c04ea2cf";

pub fn vad_model_url() -> String {
    format!("https://huggingface.co/ggml-org/whisper-vad/resolve/{VAD_REPO_REV}/{VAD_FILE}")
}

pub fn model_by_id(id: &str) -> Option<WhisperModel> {
    WHISPER_MODELS.iter().copied().find(|m| m.id == id)
}

pub fn current_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "windows") {
        "win32"
    } else {
        "linux"
    }
}

pub fn current_arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    }
}

pub fn whisper_asset_for(platform: &str, arch: &str) -> Option<WhisperAsset> {
    match (platform, arch) {
        ("linux", "x64") => Some(WhisperAsset {
            file: "whisper-bin-ubuntu-x64.tar.gz",
            sha256: "53e7fd8b5764edad916b8848dd0af6abb1ff1d3b86c899e79c78652412536c32",
            ext: "tar.gz",
            bytes: 9_793_438,
            unpacked_bytes: None,
        }),
        ("linux", "arm64") => Some(WhisperAsset {
            file: "whisper-bin-ubuntu-arm64.tar.gz",
            sha256: "93532a0e3777f26f041ffa358ee77dd88b1a33a86847c1990745327ff335a5d6",
            ext: "tar.gz",
            bytes: 4_605_905,
            unpacked_bytes: None,
        }),
        ("win32", "x64") => Some(WhisperAsset {
            file: "whisper-bin-x64.zip",
            sha256: "f9ec6c52a2e949b62ab51fa21d0d497958f9e41c3010c157c4e42932d5316f3c",
            ext: "zip",
            bytes: 8_573_270,
            unpacked_bytes: None,
        }),
        ("win32", "arm64") => Some(WhisperAsset {
            file: "whisper-bin-win-cpu-arm64.zip",
            sha256: "799543b926ab5b6c2d60cab269a2092e0ae8d27820e9e15429e59de3699546fc",
            ext: "zip",
            bytes: 4_361_895,
            unpacked_bytes: None,
        }),
        _ => None,
    }
}

pub fn whisper_gpu_asset_for(platform: &str, arch: &str) -> Option<WhisperAsset> {
    match (platform, arch) {
        ("win32", "x64") => Some(WhisperAsset {
            file: "whisper-cublas-12.4.0-bin-x64.zip",
            sha256: "af520ddd034d985b55dfeea3e465ed93653ba2aee1a55e865033edc548c272a7",
            ext: "zip",
            bytes: 674_539_285,
            unpacked_bytes: Some(1_191_220_736),
        }),
        _ => None,
    }
}

pub fn whisper_build_asset(kind: &str, platform: &str, arch: &str) -> Option<WhisperAsset> {
    if kind == "cuda" {
        whisper_gpu_asset_for(platform, arch)
    } else {
        whisper_asset_for(platform, arch)
    }
}

pub fn whisper_dir(home: &Path) -> PathBuf {
    home.join("whisper")
}
pub fn whisper_bin_dir(home: &Path) -> PathBuf {
    whisper_dir(home).join("bin")
}
pub fn whisper_model_dir(home: &Path) -> PathBuf {
    whisper_dir(home).join("models")
}
pub fn whisper_tmp_dir(home: &Path) -> PathBuf {
    whisper_dir(home).join("tmp")
}
pub fn vad_model_path(home: &Path) -> PathBuf {
    whisper_model_dir(home).join(VAD_FILE)
}

pub fn cli_name(platform: &str) -> &'static str {
    if platform == "win32" {
        "whisper-cli.exe"
    } else {
        "whisper-cli"
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct WhisperBinary {
    pub path: String,
    pub source: &'static str,
}

pub fn find_bundled_binary(platform: &str, root: &Path) -> Option<PathBuf> {
    if !root.exists() {
        return None;
    }
    let name = cli_name(platform);
    let direct = root.join(name);
    if direct.is_file() {
        return Some(direct);
    }
    let entries = std::fs::read_dir(root).ok()?;
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect();
    dirs.sort();
    for dir in dirs {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

pub fn find_system_binary() -> Option<PathBuf> {
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join("whisper-cli");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    for p in [
        "/opt/homebrew/bin/whisper-cli",
        "/usr/local/bin/whisper-cli",
        "/usr/bin/whisper-cli",
    ] {
        let path = PathBuf::from(p);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

/// Re-creates the shared-library links a copy of an install lost. `whisper-cli` finds its libraries through
/// `RUNPATH $ORIGIN` by their soname (`libwhisper.so.1`), but the first import from the TS app copied only the
/// versioned files (`libwhisper.so.1.9.4`), so the CLI died with "cannot open shared object file". For each
/// `libX.so.N.M[.P…]` in `dir` this adds the soname link `libX.so.N` and the development link `libX.so`, only where
/// the name is free. Best effort and Unix only; an install that already has its links is left byte for byte as it is.
#[cfg(unix)]
pub fn repair_soname_links(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    // Names sort as text, so of two builds of one library the one listed first (not the newest) gets a free link;
    // a bundle ships a single build, and a link that is already there is never moved.
    names.sort();
    for name in names {
        let Some(at) = name.find(".so.").filter(|_| name.starts_with("lib")) else {
            continue;
        };
        let base = &name[..at + 3];
        let version: Vec<&str> = name[at + 4..].split('.').collect();
        if version.len() < 2 || version.iter().any(|v| v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit())) {
            continue;
        }
        let soname = format!("{base}.{}", version[0]);
        for (link, target) in [(&soname, name.as_str()), (&base.to_string(), soname.as_str())] {
            let path = dir.join(link);
            if std::fs::symlink_metadata(&path).is_err() {
                let _ = std::os::unix::fs::symlink(target, &path);
            }
        }
    }
}

#[cfg(not(unix))]
pub fn repair_soname_links(_dir: &Path) {}

pub fn find_whisper_binary(home: &Path, platform: &str) -> Option<WhisperBinary> {
    if let Some(p) = find_bundled_binary(platform, &whisper_bin_dir(home)) {
        if let Some(dir) = p.parent() {
            repair_soname_links(dir);
        }
        return Some(WhisperBinary {
            path: p.to_string_lossy().into_owned(),
            source: "bundled",
        });
    }
    find_system_binary().map(|p| WhisperBinary {
        path: p.to_string_lossy().into_owned(),
        source: "system",
    })
}

pub fn installed_model(home: &Path) -> Option<WhisperModel> {
    let dir = whisper_model_dir(home);
    WHISPER_MODELS
        .iter()
        .copied()
        .find(|m| dir.join(m.file).exists())
}

#[cfg(all(test, unix))]
mod soname_tests {
    use super::*;
    use std::fs;

    fn link_target(p: &Path) -> Option<PathBuf> {
        fs::read_link(p).ok()
    }

    #[test]
    fn an_imported_install_without_links_gets_its_soname_links_back() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let dir = whisper_bin_dir(home).join("whisper-bin-ubuntu-x64");
        fs::create_dir_all(&dir).unwrap();
        for f in [
            "whisper-cli",
            "libwhisper.so.1.9.4",
            "libggml.so.0.23.0",
            "libggml-base.so.0.23.0",
            "libparakeet.so.1.9.4",
            "libggml-cpu-haswell.so",
        ] {
            fs::write(dir.join(f), b"x").unwrap();
        }
        let found = find_whisper_binary(home, "linux").unwrap();
        assert_eq!(found.source, "bundled");
        for (link, target) in [
            ("libwhisper.so.1", "libwhisper.so.1.9.4"),
            ("libwhisper.so", "libwhisper.so.1"),
            ("libggml.so.0", "libggml.so.0.23.0"),
            ("libggml.so", "libggml.so.0"),
            ("libggml-base.so.0", "libggml-base.so.0.23.0"),
            ("libggml-base.so", "libggml-base.so.0"),
            ("libparakeet.so.1", "libparakeet.so.1.9.4"),
            ("libparakeet.so", "libparakeet.so.1"),
        ] {
            assert_eq!(link_target(&dir.join(link)).as_deref(), Some(Path::new(target)), "{link}");
            assert!(dir.join(link).exists(), "{link} resolves");
        }
        // nothing else appeared: the CPU backend and the CLI have no version suffix
        assert!(link_target(&dir.join("libggml-cpu-haswell.so")).is_none());
        assert!(link_target(&dir.join("whisper-cli")).is_none());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 6 + 8);
    }

    #[test]
    fn existing_links_and_files_are_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(dir.join("libwhisper.so.1.9.4"), b"real").unwrap();
        fs::write(dir.join("libwhisper.so.1"), b"mine").unwrap();
        std::os::unix::fs::symlink("elsewhere", dir.join("libwhisper.so")).unwrap();
        repair_soname_links(dir);
        repair_soname_links(dir);
        assert_eq!(fs::read(dir.join("libwhisper.so.1")).unwrap(), b"mine");
        assert_eq!(link_target(&dir.join("libwhisper.so")).as_deref(), Some(Path::new("elsewhere")));
        assert_eq!(fs::read_dir(dir).unwrap().count(), 3);
    }

    #[test]
    fn names_that_are_not_versioned_libraries_are_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        for f in ["libx.so.1", "libx.so.1.beta", "notlib.so.1.2", "libx.so.", "libx.so.1..2", "README.so.1.2"] {
            fs::write(dir.join(f), b"x").unwrap();
        }
        repair_soname_links(dir);
        assert_eq!(fs::read_dir(dir).unwrap().count(), 6);
    }

    #[test]
    fn a_missing_directory_is_not_an_error() {
        repair_soname_links(Path::new("/nonexistent/ppm130"));
    }
}
