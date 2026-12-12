//! Where voice replies keep their engine and models (TS `text-to-speech/tts-paths.ts`): `<ppm dir>/tts/`. `lib/` holds
//! the sherpa-onnx C API library and ONNX Runtime, `models/<id>/` one folder per installed model, `tmp/` the WAVs and
//! archives that exist only for the length of one job.
use super::catalog::{sherpa_library_name, MODEL_DIR, SUPERTONIC_MODEL_FILES};
use std::path::{Path, PathBuf};

pub fn tts_dir(home: &Path) -> PathBuf {
    home.join("tts")
}
pub fn lib_dir(home: &Path) -> PathBuf {
    tts_dir(home).join("lib")
}
pub fn models_dir(home: &Path) -> PathBuf {
    tts_dir(home).join("models")
}
pub fn model_dir(home: &Path) -> PathBuf {
    models_dir(home).join(MODEL_DIR)
}
pub fn tmp_dir(home: &Path) -> PathBuf {
    tts_dir(home).join("tmp")
}
/// The license the user agreed to before the model was downloaded (OpenRAIL-M 4(a)).
pub fn license_file(home: &Path) -> PathBuf {
    tts_dir(home).join("license-accepted.json")
}

pub fn library_installed(lib: &Path) -> bool {
    lib.join(sherpa_library_name()).is_file()
}

pub fn supertonic_installed(model: &Path) -> bool {
    SUPERTONIC_MODEL_FILES.iter().all(|f| model.join(f).is_file())
}

/// Everything needed to read a reply aloud is on disk.
pub fn installed(home: &Path) -> bool {
    library_installed(&lib_dir(home)) && supertonic_installed(&model_dir(home))
}
