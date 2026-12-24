//! The sherpa-onnx C API, just enough to run one Supertonic model (TS `sherpa-onnx-ffi.ts`): load the library, create
//! the model once, read one text, free each result. Only the speech process ([`super::synth`]) loads it: a reply takes
//! seconds of CPU, and a library that crashes takes that process down, never the server.
//!
//! Why not the `sherpa-onnx-offline-tts` CLI: on Windows it reads its arguments in the ANSI code page, so "Dạ anh"
//! reaches the model as "D? anh". The C API takes UTF-8 `char*`.
use super::layout::{self, GeneratedAudio, GenerationConfig, ProgressCallback, TtsConfig};
use std::ffi::CString;
use std::os::raw::{c_char, c_float, c_void};
use std::path::Path;

type CreateFn = unsafe extern "C" fn(*const TtsConfig) -> *const c_void;
type DestroyFn = unsafe extern "C" fn(*const c_void);
type IntOfFn = unsafe extern "C" fn(*const c_void) -> i32;
type GenerateFn =
    unsafe extern "C" fn(*const c_void, *const c_char, *const GenerationConfig, Option<ProgressCallback>, *mut c_void) -> *const GeneratedAudio;
type DestroyAudioFn = unsafe extern "C" fn(*const GeneratedAudio);

/// A shared library kept loaded for the life of the process (the speech process exits after one reply).
struct Library(*mut c_void);

impl Library {
    fn open(path: &Path) -> Result<Self, String> {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let c = CString::new(path.as_os_str().as_bytes()).map_err(|_| "the library path holds a NUL byte".to_string())?;
            // SAFETY: `c` is a valid NUL-terminated path for the duration of the call.
            let handle = unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if handle.is_null() {
                // SAFETY: dlerror returns a thread-local string or null.
                let why = unsafe { libc::dlerror() };
                let why = if why.is_null() { "unknown error".into() } else { unsafe { std::ffi::CStr::from_ptr(why) }.to_string_lossy().into_owned() };
                return Err(format!("could not load {}: {why}", path.display()));
            }
            Ok(Self(handle))
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            #[link(name = "kernel32")]
            extern "system" {
                fn LoadLibraryW(name: *const u16) -> *mut c_void;
                fn GetLastError() -> u32;
            }
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            // SAFETY: `wide` is a NUL-terminated UTF-16 path for the duration of the call.
            let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
            if handle.is_null() {
                return Err(format!("could not load {}: error {}", path.display(), unsafe { GetLastError() }));
            }
            Ok(Self(handle))
        }
    }

    fn symbol(&self, name: &str) -> Result<*mut c_void, String> {
        let c = CString::new(name).unwrap();
        #[cfg(unix)]
        // SAFETY: the handle came from dlopen and is never closed.
        let p = unsafe { libc::dlsym(self.0, c.as_ptr()) };
        #[cfg(windows)]
        let p = {
            #[link(name = "kernel32")]
            extern "system" {
                fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
            }
            // SAFETY: the handle came from LoadLibraryW and is never freed.
            unsafe { GetProcAddress(self.0, c.as_ptr()) }
        };
        if p.is_null() {
            return Err(format!("the sherpa-onnx library has no {name}"));
        }
        Ok(p)
    }
}

/// One loaded Supertonic model.
pub(crate) struct Supertonic {
    _lib: Library,
    destroy: DestroyFn,
    generate: GenerateFn,
    destroy_audio: DestroyAudioFn,
    tts: *const c_void,
    pub sample_rate: u32,
    pub num_speakers: i32,
}

/// How one text is read.
pub(crate) struct Generation<'a> {
    pub sid: i32,
    pub speed: f32,
    pub num_steps: i32,
    /// Model-specific JSON; Supertonic reads the language (and `max_len`) from it.
    pub extra: &'a str,
    pub silence_scale: f32,
}

fn c_string(s: &str) -> Result<CString, String> {
    CString::new(s).map_err(|_| "a string handed to sherpa-onnx holds a NUL byte".to_string())
}

/// The closure a progress callback reaches through its `arg` pointer.
type OnPiece<'a> = &'a mut dyn FnMut(&[f32]) -> bool;

unsafe extern "C" fn on_progress(samples: *const c_float, n: i32, _p: c_float, arg: *mut c_void) -> i32 {
    if samples.is_null() || n <= 0 || arg.is_null() {
        return 1;
    }
    // Nothing may unwind through the library's frame: a panic stops the reading instead.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `arg` is the `&mut OnPiece` `generate` passed, alive for the whole call; `samples` holds `n` floats
        // that are valid only inside this callback, so they are copied by the closure if kept.
        let f = unsafe { &mut *(arg as *mut OnPiece) };
        let piece = unsafe { std::slice::from_raw_parts(samples, n as usize) };
        i32::from(f(piece))
    }))
    .unwrap_or(0)
}

impl Supertonic {
    /// Loads `lib_dir`'s C API library and creates a Supertonic TTS from `model_dir`'s seven `files`, named in
    /// [`SUPERTONIC_FILES`](super::catalog::SUPERTONIC_FILES) order. Errs when the library cannot be loaded or the model
    /// cannot be created (a wrong path, a struct the library read differently).
    pub(crate) fn open(lib_dir: &Path, model_dir: &Path, files: &[&str], num_threads: i32, silence_scale: f32) -> Result<Self, String> {
        if files.len() != super::catalog::SUPERTONIC_FILES.len() {
            return Err(format!("a Supertonic model has 7 files, not {}", files.len()));
        }
        let lib = Library::open(&lib_dir.join(super::catalog::library_name(crate::speech::catalog::current_platform())))?;
        // SAFETY: each symbol is the C API function of that name, whose signature is the one in c-api.h v2.0.3.
        let (create, destroy, sample_rate, num_speakers, generate, destroy_audio) = unsafe {
            (
                std::mem::transmute::<*mut c_void, CreateFn>(lib.symbol("SherpaOnnxCreateOfflineTts")?),
                std::mem::transmute::<*mut c_void, DestroyFn>(lib.symbol("SherpaOnnxDestroyOfflineTts")?),
                std::mem::transmute::<*mut c_void, IntOfFn>(lib.symbol("SherpaOnnxOfflineTtsSampleRate")?),
                std::mem::transmute::<*mut c_void, IntOfFn>(lib.symbol("SherpaOnnxOfflineTtsNumSpeakers")?),
                std::mem::transmute::<*mut c_void, GenerateFn>(lib.symbol("SherpaOnnxOfflineTtsGenerateWithConfig")?),
                std::mem::transmute::<*mut c_void, DestroyAudioFn>(lib.symbol("SherpaOnnxDestroyOfflineTtsGeneratedAudio")?),
            )
        };
        let paths: Vec<CString> = files
            .iter()
            .map(|f| c_string(&model_dir.join(f).to_string_lossy()))
            .collect::<Result<_, _>>()?;
        let provider = c_string("cpu")?;
        let mut cfg: TtsConfig = layout::zeroed();
        cfg.model.num_threads = num_threads;
        cfg.model.debug = 0;
        cfg.model.provider = provider.as_ptr();
        let st = &mut cfg.model.supertonic;
        st.duration_predictor = paths[0].as_ptr();
        st.text_encoder = paths[1].as_ptr();
        st.vector_estimator = paths[2].as_ptr();
        st.vocoder = paths[3].as_ptr();
        st.tts_json = paths[4].as_ptr();
        st.unicode_indexer = paths[5].as_ptr();
        st.voice_style = paths[6].as_ptr();
        // One sentence a pass (the CLI's default): reading a whole answer in one pass garbled it.
        cfg.max_num_sentences = 1;
        cfg.silence_scale = silence_scale;
        // SAFETY: `cfg` and every string it points at outlive the call; the library copies what it keeps.
        let tts = unsafe { create(&cfg) };
        if tts.is_null() {
            return Err("sherpa-onnx could not create the Supertonic model (see its log for the reason)".into());
        }
        // SAFETY: `tts` is a live engine.
        let (rate, speakers) = unsafe { (sample_rate(tts), num_speakers(tts)) };
        Ok(Self { _lib: lib, destroy, generate, destroy_audio, tts, sample_rate: rate.max(0) as u32, num_speakers: speakers })
    }

    /// Reads `text`. With `on_piece`, each piece the model makes (Supertonic reads up to `max_len` characters at a time)
    /// is handed over during the call; answering false stops the reading. Returns the whole result and its rate.
    pub(crate) fn generate(&self, text: &str, g: &Generation, on_piece: Option<OnPiece>) -> Result<(Vec<f32>, u32), String> {
        let text = c_string(text)?;
        let extra = c_string(g.extra)?;
        let mut cfg: GenerationConfig = layout::zeroed();
        cfg.silence_scale = g.silence_scale;
        cfg.speed = g.speed;
        cfg.sid = g.sid;
        cfg.num_steps = g.num_steps;
        cfg.extra = extra.as_ptr();
        let mut holder: Option<OnPiece> = on_piece;
        let (callback, arg): (Option<ProgressCallback>, *mut c_void) = match holder.as_mut() {
            Some(f) => (Some(on_progress), f as *mut OnPiece as *mut c_void),
            None => (None, std::ptr::null_mut()),
        };
        // SAFETY: the engine is live, every pointer outlives the call, and `arg` points at `holder`, which outlives it.
        let audio = unsafe { (self.generate)(self.tts, text.as_ptr(), &cfg, callback, arg) };
        if audio.is_null() {
            return Err("sherpa-onnx generated no audio for this text".into());
        }
        // SAFETY: `audio` is the library's result until it is destroyed below; its samples are copied first.
        let out = unsafe {
            let a = &*audio;
            let samples = if a.samples.is_null() || a.n <= 0 { Vec::new() } else { std::slice::from_raw_parts(a.samples, a.n as usize).to_vec() };
            (samples, a.sample_rate.max(0) as u32)
        };
        // SAFETY: freed once, after the copy.
        unsafe { (self.destroy_audio)(audio) };
        Ok(out)
    }
}

impl Drop for Supertonic {
    fn drop(&mut self) {
        // SAFETY: the engine is destroyed once, before the library it came from (kept loaded for the process).
        unsafe { (self.destroy)(self.tts) };
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_folder_with_no_library_is_an_error_naming_it() {
        let dir = tempfile::tempdir().unwrap();
        let err = super::Supertonic::open(dir.path(), dir.path(), &super::super::catalog::SUPERTONIC_FILES, 1, 0.2).err().unwrap();
        assert!(err.starts_with("could not load ") && err.contains("sherpa-onnx-c-api"), "{err}");
    }
}
