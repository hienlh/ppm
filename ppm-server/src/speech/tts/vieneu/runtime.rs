//! ONNX Runtime for VieNeu, loaded at run time from the `libonnxruntime` the sherpa-onnx library component ships
//! (`ort`'s `load-dynamic`): nothing is linked at build time and nothing is downloaded by `ort` itself.
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use std::path::{Path, PathBuf};

/// The ONNX Runtime library's file name in the sherpa-onnx library folder on this platform.
pub(crate) fn library_name() -> &'static str {
    if cfg!(windows) {
        "onnxruntime.dll"
    } else if cfg!(target_os = "macos") {
        "libonnxruntime.dylib"
    } else {
        "libonnxruntime.so"
    }
}

/// Where the library is inside the installed sherpa-onnx library component (`<lib>/lib/…`, or `<lib>/…` when the
/// archive kept only its `lib` folder).
pub(crate) fn library_path(lib_dir: &Path) -> Option<PathBuf> {
    [lib_dir.join("lib").join(library_name()), lib_dir.join(library_name())].into_iter().find(|p| p.is_file())
}

static ENV: std::sync::OnceLock<Result<ort::environment::Environment, String>> = std::sync::OnceLock::new();

/// The process's one ONNX Runtime environment, loaded from `library` the first time (later calls get that one,
/// whatever they pass: a process reads with one library).
pub(crate) fn environment(library: &Path) -> Result<&'static ort::environment::Environment, String> {
    ENV.get_or_init(|| {
        ort::init_from(library)
            .map_err(|e| format!("could not load ONNX Runtime from {}: {e}", library.display()))?
            .with_name("ppm-vieneu")
            .build()
            .map_err(|e| e.to_string())
    })
    .as_ref()
    .map_err(Clone::clone)
}

/// A CPU session with the reference's options (`onnx_runtime_lite.py`): every graph optimization, one inter-op
/// thread, `intra` intra-op threads that do not spin between operators.
pub(crate) fn session(env: &ort::environment::Environment, model: &Path, intra: usize) -> Result<Session, String> {
    let named = |e: ort::Error<ort::session::builder::SessionBuilder>| format!("{}: {e}", model.display());
    Session::builder(env)
        .map_err(|e| e.to_string())?
        .with_optimization_level(GraphOptimizationLevel::All)
        .map_err(named)?
        .with_inter_threads(1)
        .map_err(named)?
        .with_intra_threads(intra)
        .map_err(named)?
        .with_config_entry("session.intra_op.allow_spinning", "0")
        .map_err(named)?
        .commit_from_file(model)
        .map_err(|e| format!("{}: {e}", model.display()))
}

/// The reference's default: half the cores, between 1 and 8.
pub(crate) fn default_threads() -> usize {
    (std::thread::available_parallelism().map_or(8, |n| n.get()) / 2).clamp(1, 8)
}
