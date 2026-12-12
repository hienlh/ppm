//! What "install voice replies" downloads (TS `text-to-speech/tts-catalog.ts`): the sherpa-onnx C API library for this
//! platform, with the ONNX Runtime it links against, and one speech model. Every file is pinned by release and by
//! SHA-256, because this downloads native libraries onto the user's machine. The library archives are the `-lib` builds:
//! only the shared libraries. `scripts/tts-synth/sherpa-onnx-struct-layout.ts` is written for [`SHERPA_VERSION`].

/// sherpa-onnx release the libraries come from.
pub const SHERPA_VERSION: &str = "2.0.3";
const LIB_BASE: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.3";
const MODEL_BASE: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TtsAsset {
    pub file: String,
    pub url: String,
    pub sha256: &'static str,
    pub bytes: u64,
    /// The folder the archive unpacks into.
    pub root: String,
}

fn lib_asset(name: &str, sha256: &'static str, bytes: u64) -> TtsAsset {
    let root = format!("sherpa-onnx-v{SHERPA_VERSION}-{name}");
    TtsAsset { file: format!("{root}.tar.bz2"), url: format!("{LIB_BASE}/{root}.tar.bz2"), sha256, bytes, root }
}

/// The library archive for `<os>-<arch>` in npm's names (`win32-x64`, `darwin-arm64`…), or `None` where sherpa-onnx
/// publishes none.
pub fn lib_asset_for(platform: &str) -> Option<TtsAsset> {
    Some(match platform {
        "win32-x64" => lib_asset("win-x64-shared-MD-Release-lib", "4c5f21e6c72ae45cb66138bfe953f573413461a2d45553baf7843f3bec1db288", 7_853_340),
        "win32-arm64" => lib_asset("win-arm64-shared-MD-Release-lib", "c26d96b6a6e2f35bafb169ededc61a97529ba1e6bec6e0ba0a148ec36d64cf89", 7_505_799),
        "darwin-arm64" | "darwin-x64" => {
            lib_asset("osx-universal2-shared-lib", "852bacb8f69598e9fd8fa8d3ea9a0423c018e6b58940a88a940b8ca4ab0f2505", 19_337_885)
        }
        "linux-x64" => lib_asset("linux-x64-shared-lib", "898e710a00ae0ed64e82d8696f65e40969e18c65e664b41fa80c52c4d865bd33", 10_072_252),
        "linux-arm64" => lib_asset("linux-aarch64-shared-cpu-lib", "e67c22b1d06a20cd5e1577d14be2d80d9be7cf555dc0732b9af3dbc37843a5dc", 12_796_603),
        _ => return None,
    })
}

/// This build's platform in npm's names.
pub fn this_platform() -> String {
    let os = match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    format!("{os}-{arch}")
}

pub const MODEL_ID: &str = "supertonic-3";
/// Under `<ppm dir>/tts/models/`.
pub const MODEL_DIR: &str = "supertonic-3";
pub const MODEL_LABEL: &str = "Supertonic 3";

pub fn model_asset() -> TtsAsset {
    let root = "sherpa-onnx-supertonic-3-tts-int8-2026-05-11".to_owned();
    TtsAsset {
        file: format!("{root}.tar.bz2"),
        url: format!("{MODEL_BASE}/{root}.tar.bz2"),
        sha256: "82fa96f91c4ef8abaae3a14a3f4153facf88bed821d1f7331cec2700f432c427",
        bytes: 128_774_318,
        root,
    }
}

/// The seven files of a Supertonic model as sherpa-onnx packages it (`SUPERTONIC_MODEL_FILES`).
pub const SUPERTONIC_MODEL_FILES: [&str; 7] = [
    "duration_predictor.int8.onnx",
    "text_encoder.int8.onnx",
    "vector_estimator.int8.onnx",
    "vocoder.int8.onnx",
    "tts.json",
    "unicode_indexer.bin",
    "voice.bin",
];

pub fn license() -> serde_json::Value {
    serde_json::json!({
        "id": "openrail-m-2022-08-18",
        "name": "BigScience OpenRAIL-M",
        "url": "https://huggingface.co/Supertone/supertonic-3/blob/main/LICENSE",
    })
}

/// Supertonic 3's ten preset styles: F1-F5 are sid 0-4, M1-M5 sid 5-9 (told apart by pitch, as TS measured).
pub fn voices() -> serde_json::Value {
    let mut out = Vec::new();
    for n in 1..=5 {
        out.push(serde_json::json!({"sid": n - 1, "name": format!("F{n}"), "gender": "female"}));
    }
    for n in 1..=5 {
        out.push(serde_json::json!({"sid": n + 4, "name": format!("M{n}"), "gender": "male"}));
    }
    serde_json::Value::Array(out)
}

/// The model's use restrictions (OpenRAIL-M Attachment A), shown before the download.
pub const OPENRAIL_M_RESTRICTIONS: [&str; 12] = [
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

/// The sherpa-onnx C API library's file name on this platform (`sherpaLibraryName`).
pub fn sherpa_library_name() -> &'static str {
    if cfg!(windows) {
        "sherpa-onnx-c-api.dll"
    } else if cfg!(target_os = "macos") {
        "libsherpa-onnx-c-api.dylib"
    } else {
        "libsherpa-onnx-c-api.so"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_platform_ts_pins_has_its_archive_and_nothing_else_does() {
        for p in ["win32-x64", "win32-arm64", "darwin-arm64", "darwin-x64", "linux-x64", "linux-arm64"] {
            let a = lib_asset_for(p).unwrap();
            assert!(a.url.ends_with(&a.file) && a.file.starts_with(&a.root) && a.sha256.len() == 64, "{p}");
        }
        assert_eq!(lib_asset_for("win32-x64").unwrap().file, "sherpa-onnx-v2.0.3-win-x64-shared-MD-Release-lib.tar.bz2");
        assert_eq!(lib_asset_for("freebsd-x64"), None);
        assert_eq!(voices().as_array().unwrap().len(), 10);
        assert_eq!(voices()[5]["name"], "M1");
    }
}
