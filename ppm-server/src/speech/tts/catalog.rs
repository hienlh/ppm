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

/// How a model's license is shown before its download (Apache 2.0 and MIT come with the models that use them).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum LicenseKind {
    OpenRail,
    Apache2,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct License {
    pub id: &'static str,
    pub name: &'static str,
    pub url: &'static str,
    pub kind: LicenseKind,
    /// The use restrictions shown before the download (OpenRAIL-M only).
    #[serde(skip)]
    pub restrictions: &'static [&'static str],
    /// The NOTICE an Apache-2.0 work asks to be kept with it, shown before the download (empty for none).
    pub notice: &'static str,
    /// What to know before agreeing, beyond the license's own terms (Apache/MIT models).
    pub caveats: &'static [&'static str],
}

/// Which code reads a model: sherpa-onnx's Supertonic (Supertonic 3, and KorvaTTS later) or ppm-rs's own VieNeu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Engine {
    Supertonic,
    Vieneu,
}

/// One voice model a user can install (ppm/177: several can sit side by side). Supertonic 3 is first and is what an
/// install that names no model gets, as every install did before.
#[derive(Debug)]
pub(crate) struct ModelSpec {
    pub id: &'static str,
    pub engine: Engine,
    pub name: &'static str,
    pub langs: &'static [&'static str],
    pub voices: &'static [Voice],
    /// The voice a reply falls back to when this model reads in place of the chosen one.
    pub default_voice: u32,
    pub sample_rate: u32,
    pub license: License,
    /// The parts it needs, shared parts included ([`component_dir`]).
    pub components: &'static [&'static str],
    /// Free memory one reading needs.
    pub needs_mb: i64,
    /// How many times [`crate::speech::voice_reply::audio::synth_timeout`] a piece may take.
    pub timeout_factor: u32,
    /// Reads only on a CPU with AVX-VNNI or AVX-512 VNNI ([`vnni_supported`]): VieNeu's int8 graphs, measured only
    /// there. Elsewhere it is neither installed nor read with ([`for_cpu`]).
    pub needs_vnni: bool,
    /// One line for Settings on what the model asks of the computer.
    pub cpu_note: &'static str,
}

impl ModelSpec {
    pub(crate) fn speaks(&self, lang: &str) -> bool {
        self.langs.contains(&lang)
    }
    pub(crate) fn voice_count(&self) -> i64 {
        self.voices.len() as i64
    }
}

pub(crate) const SUPERTONIC: ModelSpec = ModelSpec {
    id: MODEL_ID,
    engine: Engine::Supertonic,
    name: "Supertonic 3",
    langs: &SUPERTONIC_LANGS,
    voices: &VOICES,
    default_voice: 0,
    sample_rate: 44_100,
    license: License { id: LICENSE_ID, name: LICENSE_NAME, url: LICENSE_URL, kind: LicenseKind::OpenRail, restrictions: &RESTRICTIONS, notice: "", caveats: &[] },
    components: &[SHERPA_LIB, MODEL_ID],
    needs_mb: 600,
    timeout_factor: 1,
    needs_vnni: false,
    cpu_note: "Runs on any CPU; needs about 0.6 GB of free memory while reading.",
};

/// VieNeu-TTS v3 Turbo's preset voices, in the order of `voices_v3_turbo.json` (v3.8.7): a voice's sid is its place there,
/// and the engine is handed its name.
pub(crate) const VIENEU_VOICES: [Voice; 25] = [
    Voice { sid: 0, name: "Adam bựa", gender: "male" },
    Voice { sid: 1, name: "Trúc Ly", gender: "female" },
    Voice { sid: 2, name: "Thiện Minh", gender: "male" },
    Voice { sid: 3, name: "Mai Anh", gender: "female" },
    Voice { sid: 4, name: "Hải Đăng", gender: "male" },
    Voice { sid: 5, name: "Thùy Dung", gender: "female" },
    Voice { sid: 6, name: "Thiền Tâm Đức", gender: "male" },
    Voice { sid: 7, name: "Ngọc Huyền", gender: "female" },
    Voice { sid: 8, name: "Quang Sơn", gender: "male" },
    Voice { sid: 9, name: "Ngọc Trân", gender: "female" },
    Voice { sid: 10, name: "Minh Đức", gender: "male" },
    Voice { sid: 11, name: "Phạm Tuyên", gender: "male" },
    Voice { sid: 12, name: "Thái Sơn", gender: "male" },
    Voice { sid: 13, name: "Xuân Vĩnh", gender: "male" },
    Voice { sid: 14, name: "Thanh Bình", gender: "male" },
    Voice { sid: 15, name: "Ngọc Linh", gender: "female" },
    Voice { sid: 16, name: "Đoan Trang", gender: "female" },
    Voice { sid: 17, name: "Thục Đoan", gender: "female" },
    Voice { sid: 18, name: "Minh Triết", gender: "male" },
    Voice { sid: 19, name: "Mỹ Duyên", gender: "female" },
    Voice { sid: 20, name: "Quỳnh Anh", gender: "female" },
    Voice { sid: 21, name: "Đức Trí", gender: "male" },
    Voice { sid: 22, name: "Kim Thanh", gender: "female" },
    Voice { sid: 23, name: "Adam", gender: "male" },
    Voice { sid: 24, name: "Quốc Tuấn", gender: "male" },
];

const APACHE2: License = License { id: "apache-2.0", name: "Apache License 2.0", url: "https://huggingface.co/pnnbao-ump/VieNeu-TTS-v3-Turbo/blob/b5daee790bf7f94da74232259b4d8388dd2b80a7/LICENSE", kind: LicenseKind::Apache2, restrictions: &[], notice: VIENEU_NOTICE, caveats: &VIENEU_CAVEATS };

/// `NOTICE` of the pinned VieNeu-TTS revision, word for word (the file `vieneu-common` installs).
const VIENEU_NOTICE: &str = "VieNeu-TTS\nCopyright 2025-2026 Pham Nguyen Ngoc Bao\n\nThis product includes software and models developed by\nPham Nguyen Ngoc Bao (https://github.com/pnnbao97/VieNeu-TTS).\n";

const VIENEU_CAVEATS: [&str; 2] = [
    "Reads Vietnamese and English only; an answer in another language is read by Supertonic 3 when it is installed.",
    "English words, acronyms and code names inside a Vietnamese sentence may be mispronounced.",
];

pub(crate) const VIENEU_ID: &str = "vieneu-v3-turbo";
pub(crate) const VIENEU_INT8_MODEL_ID: &str = "vieneu-v3-turbo-int8";

pub(crate) const VIENEU_TURBO: ModelSpec = ModelSpec {
    id: VIENEU_ID,
    engine: Engine::Vieneu,
    name: "VieNeu-TTS v3 Turbo",
    langs: &["vi", "en"],
    voices: &VIENEU_VOICES,
    // The voices file's `default_voice`, "Hải Đăng".
    default_voice: 4,
    sample_rate: 48_000,
    license: APACHE2,
    components: &[SHERPA_LIB, VIENEU_COMMON_ID, VIENEU_FP32_ID, MOSS_CODEC_ID, SEA_G2P_DICT_ID],
    needs_mb: 1_700,
    timeout_factor: 3,
    needs_vnni: false,
    cpu_note: "Runs on any 64-bit CPU; needs about 1.7 GB of free memory while reading.",
};

pub(crate) const VIENEU_TURBO_INT8: ModelSpec = ModelSpec {
    id: VIENEU_INT8_MODEL_ID,
    name: "VieNeu-TTS v3 Turbo (int8)",
    components: &[SHERPA_LIB, VIENEU_COMMON_ID, VIENEU_INT8_ID, MOSS_CODEC_ID, SEA_G2P_DICT_ID],
    needs_mb: 1_100,
    needs_vnni: true,
    cpu_note: "Faster and lighter, but needs a CPU with AVX-VNNI or AVX-512 VNNI; about 1.1 GB of free memory while reading.",
    ..VIENEU_TURBO
};

/// Whether this CPU runs VieNeu's int8 graphs ([`ModelSpec::needs_vnni`]): AVX-512 VNNI or AVX-VNNI on x86-64; never
/// elsewhere until measured there.
pub(crate) fn vnni_supported() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("avx512vnni") || std::arch::is_x86_feature_detected!("avxvnni")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

/// The model that reads in place of `model` on a CPU with or without VNNI: VieNeu int8 becomes VieNeu fp32 (same
/// voices, so the chosen voice stays) where it cannot run; every other model is itself.
pub(crate) fn for_cpu(model: &'static ModelSpec, vnni: bool) -> &'static ModelSpec {
    if model.needs_vnni && !vnni { &VIENEU_TURBO } else { model }
}

/// Every model, Supertonic 3 first.
pub(crate) const MODELS: &[&ModelSpec] = &[&SUPERTONIC, &VIENEU_TURBO, &VIENEU_TURBO_INT8];

pub(crate) fn model(id: &str) -> Option<&'static ModelSpec> {
    MODELS.iter().copied().find(|m| m.id == id)
}

/// The sherpa-onnx library (and the ONNX Runtime beside it), which every model loads.
pub(crate) const SHERPA_LIB: &str = "sherpa-lib";

/// Where a component lives. The library and Supertonic keep the folders they had before ppm/177, so an install made
/// then still reads; any later component goes under `tts/components/<id>`.
pub(crate) fn component_dir(home: &Path, id: &str) -> PathBuf {
    match id {
        SHERPA_LIB => lib_dir(home),
        MODEL_ID => model_dir(home),
        other => tts_dir(home).join("components").join(other),
    }
}

/// Whether `dir` holds a whole copy of component `id`.
pub(crate) fn component_complete(id: &str, dir: &Path) -> bool {
    match id {
        SHERPA_LIB => library_installed(dir),
        MODEL_ID => supertonic_installed(dir),
        VIENEU_COMMON_ID | VIENEU_FP32_ID | VIENEU_INT8_ID | MOSS_CODEC_ID | SEA_G2P_DICT_ID => component_files(id).is_some_and(|f| files_complete(&f, dir)),
        // Components of the models the tests make up: complete once they hold `ok`.
        #[cfg(test)]
        other if other.starts_with("test-") => dir.join("ok").exists(),
        _ => false,
    }
}

/// One file of a component that downloads file by file (ppm/177): a URL pinned to a commit, its SHA-256 and size, and
/// its name inside the component's folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileAsset {
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub bytes: u64,
}

const VIENEU_REPO: &str = "https://huggingface.co/pnnbao-ump/VieNeu-TTS-v3-Turbo/resolve/b5daee790bf7f94da74232259b4d8388dd2b80a7";
const VIENEU_GITHUB: &str = "https://raw.githubusercontent.com/pnnbao97/VieNeu-TTS/e5013a1cadc2c754e292edc89bc7da0abfb42c96";
const SEA_G2P_REPO: &str = "https://raw.githubusercontent.com/pnnbao97/sea-g2p/b98ca19a1365662d70b06bf4e85dd97256629f65";
const MOSS_REPO: &str = "https://huggingface.co/OpenMOSS-Team/MOSS-Audio-Tokenizer-Nano-ONNX/resolve/ceff0d0749bfb3fa2d61149794ec6feef0d1e1ae";

/// `(base, path in the repository, sha256, bytes)`; the file keeps the path's last part as its name.
type Pinned = (&'static str, &'static str, &'static str, u64);

/// VieNeu-TTS v3 Turbo's license files, tokenizer and voices (tag v3.8.7). The fp32 and int8 graphs differ only in
/// `config.json`'s `max_position_embeddings` (2048 and 1024), so each variant keeps its own `config.json`.
const VIENEU_COMMON: &[Pinned] = &[
    (VIENEU_REPO, "LICENSE", "c71d239df91726fc519c6eb72d318ec65820627232b2f796219e87dcf35d0ab4", 11_357),
    (VIENEU_REPO, "NOTICE", "4c0d69be0767f7b813293d99c429798086fee427eb9bc90cba70bbb65d1e02d3", 171),
    (VIENEU_REPO, "onnx_update/tokenizer.json", "6cc6bcbe380b8c37bd9f2514e37c5dfa3e00e122c6e3125dae5c4afe48e39158", 22_320),
    (VIENEU_GITHUB, "src/vieneu/assets/voices_v3_turbo.json", "16c4fb501f6ce07a3a39f6a85cc745c76879c163f1470b7ef579ffac2cef8832", 180_331),
];

const VIENEU_FP32: &[Pinned] = &[
    (VIENEU_REPO, "onnx_update/config.json", "17d89d414ee302a82db7b330bf57b4cdf8541569392119c81f552178cafcb79b", 2_152),
    (VIENEU_REPO, "onnx_update/vieneu_prefill.onnx", "27f8b064f6b57b5448e95d095f1959588c005d614678045c2b97ecccf3b7a0f7", 324_499),
    (VIENEU_REPO, "onnx_update/vieneu_decode_step.onnx", "bedc379cea61ea5d616312750d95ad3924e055856662d19187a889a5edc24ceb", 306_134),
    (VIENEU_REPO, "onnx_update/vieneu_acoustic_cached.onnx", "f631e3387c788c3d8b9a5ac5df94952af5bc4c4d1049ff8a751e76a246fff2d4", 7_207_223),
    (VIENEU_REPO, "onnx_update/vieneu_backbone_shared.data", "c7c072193db33d0542457e2612c7272c44c4279d1cafaf0aa4c379964911db2f", 415_319_040),
    (VIENEU_REPO, "onnx_update/vieneu_v3_heads.npz", "fb22484baa424bbb775133a6e5f0d00d6299b2b256fbe3312a864b85b9aed01e", 52_219_622),
];

const VIENEU_INT8: &[Pinned] = &[
    (VIENEU_REPO, "onnx_int8/config.json", "a9f8d9c4b4736448ab355d1a98cfe48f5e39aecf2916c37b0806c228612e9a2d", 2_152),
    (VIENEU_REPO, "onnx_int8/vieneu_prefill.onnx", "c6a80dabf67c820de798f8deb7d4e0f37d81b5d76e33fbe20ab5a67f2d371f4e", 1_090_823),
    (VIENEU_REPO, "onnx_int8/vieneu_decode_step.onnx", "2c5b30bd8ccb751c58d651f44c074df10c4113efd08719adaa8e3dec6a6ce2ca", 1_062_040),
    (VIENEU_REPO, "onnx_int8/vieneu_acoustic_cached.onnx", "f631e3387c788c3d8b9a5ac5df94952af5bc4c4d1049ff8a751e76a246fff2d4", 7_207_223),
    (VIENEU_REPO, "onnx_int8/vieneu_backbone_shared.data", "bb683925f7c8d826fadca4f8a0252ae4d5fc5b7837c14f6857e18f4c6666588d", 103_891_968),
    (VIENEU_REPO, "onnx_int8/vieneu_v3_heads.npz", "fb22484baa424bbb775133a6e5f0d00d6299b2b256fbe3312a864b85b9aed01e", 52_219_622),
];

/// The MOSS codec's streaming decoder only: production never encodes or decodes whole.
const MOSS_CODEC: &[Pinned] = &[
    (MOSS_REPO, "moss_audio_tokenizer_decode_step.onnx", "9527c86a29e1837edec1f74db57d5eeaadb3a715af3382703566460afed25855", 351_400),
    (MOSS_REPO, "moss_audio_tokenizer_decode_shared.data", "e69d52e0f4e84ca27850557ee54face46632d3a5a16c89bd246c7c408466dcad", 44_198_912),
    (MOSS_REPO, "codec_browser_onnx_meta.json", "3e291c883bb7d11ff2fe8e964e3e495519760358859f35c951254c7741592731", 17_036),
];

/// sea-g2p's phoneme dictionary (tag v0.11.0, the commit `vendor/sea-g2p` is): the normaliser and the G2P of VieNeu's
/// text read it. The same bytes as the v0.11.0 release asset `sea_g2p.bin`.
const SEA_G2P_DICT: &[Pinned] = &[(SEA_G2P_REPO, "python/sea_g2p/sea_g2p.bin", "4346e690d0711ebc5231e7a42c5c88aaf6e40377e894b4617c018fd81c6f4096", 62_829_820)];

pub(crate) const VIENEU_COMMON_ID: &str = "vieneu-common";
pub(crate) const VIENEU_FP32_ID: &str = "vieneu-fp32";
pub(crate) const VIENEU_INT8_ID: &str = "vieneu-int8";
pub(crate) const MOSS_CODEC_ID: &str = "moss-codec";
pub(crate) const SEA_G2P_DICT_ID: &str = "sea-g2p-dict";

/// Every component the catalog knows, whether or not a model uses it yet: what an install transaction may touch.
pub(crate) const COMPONENT_IDS: &[&str] = &[SHERPA_LIB, MODEL_ID, VIENEU_COMMON_ID, VIENEU_FP32_ID, VIENEU_INT8_ID, MOSS_CODEC_ID, SEA_G2P_DICT_ID];

fn pinned_files(id: &str) -> Option<&'static [Pinned]> {
    match id {
        VIENEU_COMMON_ID => Some(VIENEU_COMMON),
        VIENEU_FP32_ID => Some(VIENEU_FP32),
        VIENEU_INT8_ID => Some(VIENEU_INT8),
        MOSS_CODEC_ID => Some(MOSS_CODEC),
        SEA_G2P_DICT_ID => Some(SEA_G2P_DICT),
        _ => None,
    }
}

/// What a component that downloads file by file fetches (`None` for an archive component).
pub(crate) fn component_files(id: &str) -> Option<Vec<FileAsset>> {
    pinned_files(id).map(|files| {
        files
            .iter()
            .map(|(base, path, sha256, bytes)| FileAsset {
                name: path.rsplit('/').next().unwrap_or(path).to_owned(),
                url: format!("{base}/{path}"),
                sha256: (*sha256).to_owned(),
                bytes: *bytes,
            })
            .collect()
    })
}

/// Whether `dir` holds every file of a file-by-file component at its pinned size.
fn files_complete(files: &[FileAsset], dir: &Path) -> bool {
    files.iter().all(|f| std::fs::metadata(dir.join(&f.name)).is_ok_and(|m| m.is_file() && m.len() == f.bytes))
}

/// What a component downloads on this platform.
pub(crate) fn component_asset(id: &str, platform: &str, arch: &str) -> Option<Asset> {
    match id {
        SHERPA_LIB => lib_asset_for(platform, arch),
        MODEL_ID => Some(model_asset()),
        _ => None,
    }
}

/// The folder of a component's archive root that is kept (`None`: the root itself). The library archive's `lib/` holds
/// the libraries; nothing else in it is kept.
pub(crate) fn component_keep(id: &str) -> Option<&'static str> {
    (id == SHERPA_LIB).then_some("lib")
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
/// The models the user installed, by id (ppm/177). Absent on an install made before it: then a model counts as
/// installed when its files are all there.
pub(crate) fn manifest_file(home: &Path) -> PathBuf {
    tts_dir(home).join("installed.json")
}
/// The journal of an install being swapped in, so a crash part-way is finished or undone at the next start.
pub(crate) fn txn_file(home: &Path) -> PathBuf {
    tts_dir(home).join("install-txn.json")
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
    fn every_file_component_is_pinned_to_a_commit_with_a_hash_and_a_size() {
        let commit = |url: &str| url.split('/').any(|part| part.len() == 40 && part.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        for id in [VIENEU_COMMON_ID, VIENEU_FP32_ID, VIENEU_INT8_ID, MOSS_CODEC_ID, SEA_G2P_DICT_ID] {
            let files = component_files(id).unwrap();
            assert!(!files.is_empty(), "{id}");
            let mut names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
            names.sort();
            names.dedup();
            assert_eq!(names.len(), files.len(), "{id}: two files with one name");
            for f in &files {
                assert!(f.url.starts_with("https://"), "{}", f.url);
                assert!(commit(&f.url), "not pinned to a commit: {}", f.url);
                assert!(!f.url.split('/').any(|p| p == "main" || p == "master" || p == "latest"), "a moving ref: {}", f.url);
                assert!(f.sha256.len() == 64 && f.sha256.bytes().all(|b| b.is_ascii_hexdigit()), "{}", f.url);
                assert!(f.bytes > 0, "{}", f.url);
                assert!(!f.name.is_empty() && !f.name.contains(['/', '\\']) && f.name != "." && f.name != "..", "{}", f.name);
            }
        }
        // Production never encodes or decodes whole, and does not clone voices.
        let every: Vec<String> = [VIENEU_COMMON_ID, VIENEU_FP32_ID, VIENEU_INT8_ID, MOSS_CODEC_ID, SEA_G2P_DICT_ID].iter().flat_map(|id| component_files(id).unwrap()).map(|f| f.name).collect();
        assert!(every.iter().all(|n| !n.contains("encode") && !n.contains("decode_full") && !n.contains("speaker_encoder") && !n.contains("denoiser")), "{every:?}");
        assert!(component_files(SHERPA_LIB).is_none() && component_files(MODEL_ID).is_none());
    }

    #[test]
    fn every_component_a_model_uses_is_one_the_catalog_knows() {
        for m in MODELS {
            for c in m.components {
                assert!(COMPONENT_IDS.contains(c), "{}: {c}", m.id);
            }
        }
    }

    #[test]
    fn a_file_component_is_complete_only_with_every_file_at_its_size() {
        let dir = tempfile::tempdir().unwrap();
        let files = component_files(MOSS_CODEC_ID).unwrap();
        assert!(!component_complete(MOSS_CODEC_ID, dir.path()));
        for f in &files {
            let file = std::fs::File::create(dir.path().join(&f.name)).unwrap();
            file.set_len(f.bytes).unwrap();
        }
        assert!(component_complete(MOSS_CODEC_ID, dir.path()));
        std::fs::File::options().write(true).open(dir.path().join(&files[2].name)).unwrap().set_len(files[2].bytes - 1).unwrap();
        assert!(!component_complete(MOSS_CODEC_ID, dir.path()), "a cut file");
        assert_eq!(component_dir(Path::new("/h"), MOSS_CODEC_ID), Path::new("/h/tts/components/moss-codec"));
    }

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
    fn supertonic_is_the_first_model_and_its_components_have_their_old_folders() {
        assert_eq!(MODELS[0].id, "supertonic-3");
        assert_eq!(model("supertonic-3").unwrap().voice_count(), 10);
        assert!(model("nope").is_none());
        assert!(SUPERTONIC.speaks("vi") && SUPERTONIC.speaks("ja") && !SUPERTONIC.speaks("zh"));
        let home = Path::new("/h");
        assert_eq!(component_dir(home, SHERPA_LIB), Path::new("/h/tts/lib"));
        assert_eq!(component_dir(home, MODEL_ID), Path::new("/h/tts/models/supertonic-3"));
        assert_eq!(component_dir(home, "moss-codec"), Path::new("/h/tts/components/moss-codec"));
        for m in MODELS {
            assert!(m.components.iter().all(|c| component_asset(c, "linux", "x64").is_some() || component_files(c).is_some()), "{}", m.id);
        }
        assert_eq!((component_keep(SHERPA_LIB), component_keep(MODEL_ID)), (Some("lib"), None));
        assert_eq!(component_asset(MODEL_ID, "linux", "x64").unwrap(), model_asset());
        assert!(component_asset(SHERPA_LIB, "freebsd", "x64").is_none());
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

    #[test]
    fn vieneus_notice_is_the_pinned_file_word_for_word() {
        use sha2::Digest;
        let pinned = VIENEU_COMMON.iter().find(|f| f.1 == "NOTICE").unwrap();
        assert_eq!(VIENEU_NOTICE.len() as u64, pinned.3);
        let sha: String = sha2::Sha256::digest(VIENEU_NOTICE.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(sha, pinned.2);
    }

    #[test]
    fn only_int8_needs_vnni_and_it_reads_as_fp32_without() {
        assert_eq!(MODELS.iter().filter(|m| m.needs_vnni).map(|m| m.id).collect::<Vec<_>>(), [VIENEU_INT8_MODEL_ID]);
        assert_eq!(for_cpu(&VIENEU_TURBO_INT8, false).id, VIENEU_ID);
        assert_eq!(for_cpu(&VIENEU_TURBO_INT8, true).id, VIENEU_INT8_MODEL_ID);
        assert_eq!(for_cpu(&SUPERTONIC, false).id, MODEL_ID);
        assert_eq!(VIENEU_TURBO_INT8.voices, VIENEU_TURBO.voices, "fp32 keeps the chosen voice");
    }

}
