//! What "install voice replies" downloads, and where it goes (TS `tts-catalog.ts`, `tts-paths.ts`): the sherpa-onnx C
//! API library for this platform (with the ONNX Runtime it links against) and one speech model under `<home>/tts/`.
//! Every file is pinned by release and by SHA-256, because this code downloads native libraries onto the user's machine.
//!
//! The library archives are the `-lib` builds: only the shared libraries, none of the release's executables (the CLI
//! reads its text in the ANSI code page on Windows and is never used). Pure, so the matrix is testable offline.
use serde::Serialize;
use std::path::{Path, PathBuf};

/// sherpa-onnx release the libraries come from; [`super::layout`] is written for it.
pub(crate) const SHERPA_VERSION: &str = "2.0.3";
const LIB_BASE: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.3";
const MODEL_BASE: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Asset {
    pub file: String,
    pub url: String,
    pub sha256: String,
    pub bytes: u64,
    /// The folder the archive unpacks into.
    pub root: String,
}

fn lib_asset(name: &str, sha256: &str, bytes: u64) -> Asset {
    let root = format!("sherpa-onnx-v{SHERPA_VERSION}-{name}");
    Asset { file: format!("{root}.tar.bz2"), url: format!("{LIB_BASE}/{root}.tar.bz2"), sha256: sha256.into(), bytes, root }
}

/// The library archive for a platform (`process.platform`/`process.arch` names), or None where sherpa-onnx publishes
/// none.
pub(crate) fn lib_asset_for(platform: &str, arch: &str) -> Option<Asset> {
    Some(match (platform, arch) {
        ("win32", "x64") => lib_asset("win-x64-shared-MD-Release-lib", "4c5f21e6c72ae45cb66138bfe953f573413461a2d45553baf7843f3bec1db288", 7_853_340),
        ("win32", "arm64") => lib_asset("win-arm64-shared-MD-Release-lib", "c26d96b6a6e2f35bafb169ededc61a97529ba1e6bec6e0ba0a148ec36d64cf89", 7_505_799),
        ("darwin", "arm64" | "x64") => lib_asset("osx-universal2-shared-lib", "852bacb8f69598e9fd8fa8d3ea9a0423c018e6b58940a88a940b8ca4ab0f2505", 19_337_885),
        ("linux", "x64") => lib_asset("linux-x64-shared-lib", "898e710a00ae0ed64e82d8696f65e40969e18c65e664b41fa80c52c4d865bd33", 10_072_252),
        ("linux", "arm64") => lib_asset("linux-aarch64-shared-cpu-lib", "e67c22b1d06a20cd5e1577d14be2d80d9be7cf555dc0732b9af3dbc37843a5dc", 12_796_603),
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub(crate) struct Voice {
    pub sid: u32,
    /// As Supertone names its preset styles.
    pub name: &'static str,
    pub gender: &'static str,
}

/// Supertonic 3's ten preset styles: sid 0-4 are F1-F5, 5-9 M1-M5 (told apart by pitch, measured 02/12/2026).
pub(crate) const VOICES: [Voice; 10] = [
    Voice { sid: 0, name: "F1", gender: "female" },
    Voice { sid: 1, name: "F2", gender: "female" },
    Voice { sid: 2, name: "F3", gender: "female" },
    Voice { sid: 3, name: "F4", gender: "female" },
    Voice { sid: 4, name: "F5", gender: "female" },
    Voice { sid: 5, name: "M1", gender: "male" },
    Voice { sid: 6, name: "M2", gender: "male" },
    Voice { sid: 7, name: "M3", gender: "male" },
    Voice { sid: 8, name: "M4", gender: "male" },
    Voice { sid: 9, name: "M5", gender: "male" },
];

pub(crate) const MODEL_ID: &str = "supertonic-3";
/// Where the model lives under `<home>/tts/models/`.
pub(crate) const MODEL_DIR: &str = "supertonic-3";

pub(crate) fn model_asset() -> Asset {
    let root = "sherpa-onnx-supertonic-3-tts-int8-2026-05-11";
    Asset {
        file: format!("{root}.tar.bz2"),
        url: format!("{MODEL_BASE}/{root}.tar.bz2"),
        sha256: "82fa96f91c4ef8abaae3a14a3f4153facf88bed821d1f7331cec2700f432c427".into(),
        bytes: 128_774_318,
        root: root.into(),
    }
}

pub(crate) const LICENSE_ID: &str = "openrail-m-2022-08-18";
pub(crate) const LICENSE_NAME: &str = "BigScience OpenRAIL-M";
pub(crate) const LICENSE_URL: &str = "https://huggingface.co/Supertone/supertonic-3/blob/main/LICENSE";

/// The model's use restrictions (OpenRAIL-M Attachment A), shown before the download. Section 4(a) asks that they bind
/// whoever uses the model, so the install requires an explicit agreement.
pub(crate) const RESTRICTIONS: [&str; 12] = [
    "Break any law or regulation",
    "Exploit or harm minors",
    "Create or spread false information meant to harm others",
    "Create or spread personal information that could harm someone",
    "Publish machine-generated content without saying it is machine-generated",
    "Defame, disparage or harass others",
    "Impersonate someone without their consent (deepfakes)",
    "Make fully automated decisions that affect people's legal rights",
    "Discriminate against people or groups",
    "Exploit the vulnerabilities of a group to change their behaviour harmfully",
    "Give medical advice or interpret medical results",
    "Generate information for law enforcement, the justice system, immigration or asylum",
];

/// The seven files of a Supertonic model as sherpa-onnx packages it, in the order of
/// [`SupertonicModelConfig`](super::layout::SupertonicModelConfig)'s fields.
pub(crate) const SUPERTONIC_FILES: [&str; 7] = [
    "duration_predictor.int8.onnx",
    "text_encoder.int8.onnx",
    "vector_estimator.int8.onnx",
    "vocoder.int8.onnx",
    "tts.json",
    "unicode_indexer.bin",
    "voice.bin",
];

/// The 31 language codes Supertonic 3 reads (sherpa-onnx's `--lang` list); it has no Chinese.
pub(crate) const SUPERTONIC_LANGS: [&str; 31] = [
    "en", "ko", "ja", "ar", "bg", "cs", "da", "de", "el", "es", "et", "fi", "fr", "hi", "hr", "hu", "id", "it", "lt", "lv",
    "nl", "pl", "pt", "ro", "ru", "sk", "sl", "sv", "tr", "uk", "vi",
];

pub(crate) fn is_spoken_language(lang: &str) -> bool {
    SUPERTONIC_LANGS.contains(&lang)
}

/// The C API library's file name on this platform.
pub(crate) fn library_name(platform: &str) -> &'static str {
    match platform {
        "win32" => "sherpa-onnx-c-api.dll",
        "darwin" => "libsherpa-onnx-c-api.dylib",
        _ => "libsherpa-onnx-c-api.so",
    }
}

pub(crate) fn tts_dir(home: &Path) -> PathBuf {
    home.join("tts")
}
pub(crate) fn lib_dir(home: &Path) -> PathBuf {
    tts_dir(home).join("lib")
}
pub(crate) fn models_dir(home: &Path) -> PathBuf {
    tts_dir(home).join("models")
}
pub(crate) fn model_dir(home: &Path) -> PathBuf {
    models_dir(home).join(MODEL_DIR)
}
/// WAVs and archives that exist only for the length of one job.
pub(crate) fn tmp_dir(home: &Path) -> PathBuf {
    tts_dir(home).join("tmp")
}
/// The license the user agreed to before the model was downloaded (OpenRAIL-M 4(a)).
pub(crate) fn license_file(home: &Path) -> PathBuf {
    tts_dir(home).join("license-accepted.json")
}

pub(crate) fn library_installed(lib_dir: &Path) -> bool {
    lib_dir.join(library_name(crate::speech::catalog::current_platform())).exists()
}

pub(crate) fn supertonic_installed(model_dir: &Path) -> bool {
    SUPERTONIC_FILES.iter().all(|f| model_dir.join(f).exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_published_platform_has_its_pinned_archive_and_others_none() {
        let linux = lib_asset_for("linux", "x64").unwrap();
        assert_eq!(linux.url, "https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.3/sherpa-onnx-v2.0.3-linux-x64-shared-lib.tar.bz2");
        assert_eq!(linux.root, "sherpa-onnx-v2.0.3-linux-x64-shared-lib");
        assert_eq!(linux.bytes, 10_072_252);
        assert_eq!(lib_asset_for("darwin", "x64"), lib_asset_for("darwin", "arm64"));
        for (p, a) in [("win32", "x64"), ("win32", "arm64"), ("linux", "arm64")] {
            let asset = lib_asset_for(p, a).unwrap();
            assert_eq!(asset.sha256.len(), 64, "{p}-{a}");
            assert!(asset.url.starts_with("https://github.com/k2-fsa/sherpa-onnx/releases/download/"), "{p}-{a}");
        }
        assert_eq!(lib_asset_for("freebsd", "x64"), None);
        assert_eq!(lib_asset_for("linux", "ia32"), None);
        assert!(model_asset().url.starts_with("https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/"));
    }

    #[test]
    fn voices_are_five_female_then_five_male() {
        assert!(VOICES.iter().enumerate().all(|(i, v)| v.sid as usize == i));
        assert_eq!(VOICES.iter().filter(|v| v.gender == "female").map(|v| v.sid).collect::<Vec<_>>(), vec![0, 1, 2, 3, 4]);
        assert_eq!(serde_json::to_value(VOICES[5]).unwrap(), serde_json::json!({"sid": 5, "name": "M1", "gender": "male"}));
    }

    #[test]
    fn a_model_is_installed_only_with_all_seven_files() {
        let dir = tempfile::tempdir().unwrap();
        for f in &SUPERTONIC_FILES[..6] {
            std::fs::write(dir.path().join(f), b"x").unwrap();
        }
        assert!(!supertonic_installed(dir.path()));
        std::fs::write(dir.path().join("voice.bin"), b"x").unwrap();
        assert!(supertonic_installed(dir.path()));
    }
}
