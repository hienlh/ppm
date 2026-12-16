//! One reply's speech as a process of its own: `<bin> __tts_synth__` (TS `tts-synth-process.ts` and
//! `tts-synth-protocol.ts`), spawned once per reply by [`super::runner`]. It reads one [`Request`] as JSON from stdin,
//! loads the model, writes a WAV, prints one [`Response`] line and exits. A streaming request also prints each piece as
//! soon as the model has read it ([`ChunkLine`]), before that last line.
//!
//! A process per reply rather than one kept warm, because a kept one is slower: measured on an i7-14700KF, the first
//! generation in a process took 8.5 s for 37.6 s of speech and every later one 12.7 s, while loading the model costs
//! 0.5-0.8 s. Exiting also hands back the ~450 MB the model and ONNX Runtime hold.
//!
//! The pieces come from one `generate` call (Supertonic reads up to `max_len` characters at a time and reports each
//! piece through the progress callback). Each piece has its long silences cut and its edges trimmed to
//! [`CHUNK_EDGE_SEC`], so pieces played back to back meet at a natural pause; the WAV is those same pieces.
//!
//! Nothing here may reach the config store or the database: the request arrives resolved.
use super::catalog::{self, ModelSpec};
use super::pauses::{pcm16, tighten_pauses, wav16, DEFAULT_PAUSES};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::PathBuf;
use std::time::Instant;

pub(crate) const SENTINEL: &str = "__tts_synth__";
/// Supertonic's own pause between sentences, the CLI's default.
const SILENCE_SCALE: f32 = 0.2;
/// Piece length for a streamed reply: about one sentence, so the first is ready in well under a second.
pub(crate) const STREAM_MAX_CHUNK_CHARS: u32 = 120;
/// Silence kept at each edge of a piece: two edges make the pause between sentences.
pub(crate) const CHUNK_EDGE_SEC: f32 = 0.15;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Request {
    /// Folder holding the sherpa-onnx C API library and onnxruntime.
    pub lib_dir: PathBuf,
    /// Folder holding the seven Supertonic files.
    pub model_dir: PathBuf,
    /// Their names in `model_dir`, in [`catalog::SUPERTONIC_FILES`] order, for a model that names them otherwise
    /// (KorvaTTS); left out for Supertonic 3, so its request is what it always was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_files: Option<Vec<String>>,
    pub text: String,
    /// A Supertonic language code.
    pub lang: String,
    pub sid: i32,
    pub speed: f32,
    pub steps: i32,
    pub num_threads: i32,
    /// Where the WAV is written.
    pub out_path: PathBuf,
    /// Also print each piece as soon as it is read, so the first sentence can play while the rest is still made.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stream: bool,
    /// Longest piece Supertonic reads in one pass (its `max_len`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_chunk_chars: Option<u32>,
    /// Which code reads (ppm/177); left out for Supertonic, so its request is what it always was.
    #[serde(default, skip_serializing_if = "Engine::is_supertonic")]
    pub engine: Engine,
    /// The VieNeu engine's files and voice ([`Engine::Vieneu`] only). Each component is named on its own, so the install
    /// probe can point at staged folders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vieneu: Option<VieneuFiles>,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Engine {
    #[default]
    Supertonic,
    Vieneu,
}

impl Engine {
    fn is_supertonic(&self) -> bool {
        *self == Engine::Supertonic
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VieneuFiles {
    /// Tokenizer and voices (`vieneu-common`).
    pub common_dir: PathBuf,
    /// The fp32 or int8 graphs, config and heads.
    pub graphs_dir: PathBuf,
    pub codec_dir: PathBuf,
    /// `sea_g2p.bin`.
    pub dict_path: PathBuf,
    /// A preset name in `voices_v3_turbo.json`.
    pub voice: String,
    /// Same seed, same random draws, not always the same speech: one seed gave different WAVs across runs of one ONNX
    /// Runtime build for int8 (V5: every text in one run) and for fp32 too (one text of 7), as the sums split across
    /// threads differ, and builds differ further. None draws one from the system.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
}

/// What a reading says beyond its model, folders aside.
pub(crate) struct Reading<'a> {
    pub text: &'a str,
    pub lang: &'a str,
    pub sid: u32,
    pub speed: f32,
    pub steps: i32,
    pub out_path: PathBuf,
    pub stream: bool,
}

impl Request {
    /// The request that reads with `model`, its components' folders from `dir_of` (installed, or staged for the probe).
    pub(crate) fn for_model(model: &ModelSpec, dir_of: &dyn Fn(&str) -> PathBuf, r: Reading<'_>) -> Request {
        let own = |skip: &[&str]| model.components.iter().find(|c| !skip.contains(c)).copied();
        let mut req = Request {
            lib_dir: dir_of(catalog::SHERPA_LIB),
            model_dir: dir_of(own(&[catalog::SHERPA_LIB]).unwrap_or(catalog::MODEL_ID)),
            model_files: (model.files != &catalog::SUPERTONIC_FILES).then(|| model.files.iter().map(|f| (*f).to_owned()).collect()),
            text: r.text.to_owned(),
            lang: r.lang.to_owned(),
            sid: r.sid as i32,
            speed: r.speed,
            steps: r.steps,
            num_threads: 4,
            out_path: r.out_path,
            stream: r.stream,
            max_chunk_chars: None,
            engine: Engine::Supertonic,
            vieneu: None,
        };
        if model.engine == catalog::Engine::Vieneu {
            req.model_files = None;
            let graphs = own(&[catalog::SHERPA_LIB, catalog::VIENEU_COMMON_ID]).unwrap_or(catalog::VIENEU_FP32_ID);
            req.engine = Engine::Vieneu;
            req.model_dir = dir_of(graphs);
            req.num_threads = super::vieneu::runtime::default_threads() as i32;
            req.vieneu = Some(VieneuFiles {
                common_dir: dir_of(catalog::VIENEU_COMMON_ID),
                graphs_dir: dir_of(graphs),
                codec_dir: dir_of(catalog::MOSS_CODEC_ID),
                dict_path: dir_of(catalog::SEA_G2P_DICT_ID).join("sea_g2p.bin"),
                voice: model.voices.get(r.sid as usize).unwrap_or(&model.voices[model.default_voice as usize]).name.to_owned(),
                seed: None,
            });
        }
        req
    }
}

/// One piece of speech: 16-bit little-endian mono PCM in base64, at `sr` Hz, silences already trimmed.
#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ChunkLine {
    pub chunk: String,
    pub sr: u32,
    /// Milliseconds since the process started reading the text.
    pub at_ms: u64,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub(crate) enum Response {
    Done {
        ok: monostate::True,
        #[serde(rename = "durationSec")]
        duration_sec: f64,
        #[serde(rename = "sampleRate")]
        sample_rate: u32,
        #[serde(rename = "loadMs")]
        load_ms: u64,
        #[serde(rename = "synthMs")]
        synth_ms: u64,
        #[serde(rename = "firstChunkMs", default, skip_serializing_if = "Option::is_none")]
        first_chunk_ms: Option<u64>,
    },
    Failed {
        ok: monostate::False,
        error: String,
    },
}

impl Response {
    pub(crate) fn failed(error: impl Into<String>) -> Self {
        Self::Failed { ok: monostate::False, error: error.into() }
    }
    pub(crate) fn error(&self) -> Option<&str> {
        match self {
            Self::Failed { error, .. } => Some(error),
            Self::Done { .. } => None,
        }
    }
}

/// The `true`/`false` literals of the protocol's `ok` field, so the two answers deserialize apart.
pub(crate) mod monostate {
    use serde::{de::Error, Deserialize, Deserializer, Serialize, Serializer};
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct True;
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct False;
    impl Serialize for True {
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            s.serialize_bool(true)
        }
    }
    impl Serialize for False {
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            s.serialize_bool(false)
        }
    }
    impl<'de> Deserialize<'de> for True {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            if bool::deserialize(d)? { Ok(True) } else { Err(D::Error::custom("expected true")) }
        }
    }
    impl<'de> Deserialize<'de> for False {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            if bool::deserialize(d)? { Err(D::Error::custom("expected false")) } else { Ok(False) }
        }
    }
}

/// Writes one line to stdout now (no buffering: during the native call nothing else would flush it).
fn print_line(line: &str) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    out.write_all(line.as_bytes())?;
    out.write_all(b"\n")?;
    out.flush()
}

/// Reads `req` aloud with the library, writing the WAV and printing pieces through `print`.
pub(crate) fn run(req: &Request, print: &mut dyn FnMut(&str) -> Result<(), String>) -> Response {
    if req.engine == Engine::Vieneu {
        return match &req.vieneu {
            Some(files) => super::vieneu::engine::run(req, files, print),
            None => Response::failed("a VieNeu request names no files"),
        };
    }
    let t0 = Instant::now();
    let files: Vec<&str> = match &req.model_files {
        Some(names) => names.iter().map(String::as_str).collect(),
        None => catalog::SUPERTONIC_FILES.to_vec(),
    };
    let tts = match super::ffi::Supertonic::open(&req.lib_dir, &req.model_dir, &files, req.num_threads, SILENCE_SCALE) {
        Ok(t) => t,
        Err(e) => return Response::failed(e),
    };
    if req.sid < 0 || req.sid >= tts.num_speakers {
        return Response::failed(format!("voice {} is not one of the model's {}", req.sid, tts.num_speakers));
    }
    let t1 = Instant::now();
    // Short pieces only where they buy something: a streamed reply's first sentence.
    let max_len = req.max_chunk_chars.or(req.stream.then_some(STREAM_MAX_CHUNK_CHARS));
    let mut extra = serde_json::json!({ "lang": req.lang });
    if let Some(n) = max_len {
        extra["max_len"] = n.into();
    }
    let extra = extra.to_string();
    let rate = tts.sample_rate;
    let mut pieces: Vec<Vec<f32>> = Vec::new();
    let mut first_chunk_ms: Option<u64> = None;
    // A failure inside the callback stops the reading (it answers false) and is reported once the call is back, so a
    // cut-off reply is never stored as a whole one.
    let mut piece_error: Option<String> = None;
    let mut on_piece = |samples: &[f32]| -> bool {
        if piece_error.is_some() {
            return false;
        }
        let piece = tighten_pauses(samples, rate, super::pauses::PauseOptions { edge_sec: CHUNK_EDGE_SEC, ..DEFAULT_PAUSES });
        if piece.is_empty() {
            return true;
        }
        let at_ms = t1.elapsed().as_millis() as u64;
        first_chunk_ms.get_or_insert(at_ms);
        if req.stream {
            let line = ChunkLine { chunk: base64::engine::general_purpose::STANDARD.encode(pcm16(&piece)), sr: rate, at_ms };
            if let Err(e) = print(&serde_json::to_string(&line).unwrap()) {
                piece_error = Some(e);
                return false;
            }
        }
        pieces.push(piece);
        true
    };
    let generation = super::ffi::Generation { sid: req.sid, speed: req.speed, num_steps: req.steps, extra: &extra, silence_scale: SILENCE_SCALE };
    let generated = tts.generate(&req.text, &generation, Some(&mut on_piece));
    if let Some(e) = piece_error {
        return Response::failed(e);
    }
    let (whole, whole_rate) = match generated {
        Ok(g) => g,
        Err(e) => return Response::failed(e),
    };
    let t2 = Instant::now();
    let rate = if whole_rate > 0 { whole_rate } else { rate };
    // No piece reported (a sherpa-onnx that does not call back): the whole result, cut as before.
    if pieces.is_empty() && !whole.is_empty() {
        pieces.push(tighten_pauses(&whole, rate, DEFAULT_PAUSES));
    }
    let all: Vec<f32> = pieces.concat();
    if all.is_empty() || rate == 0 {
        return Response::failed("the model produced no audio");
    }
    if let Err(e) = std::fs::write(&req.out_path, wav16(&all, rate)) {
        return Response::failed(format!("could not write {}: {e}", req.out_path.display()));
    }
    Response::Done {
        ok: monostate::True,
        duration_sec: all.len() as f64 / rate as f64,
        sample_rate: rate,
        load_ms: (t1 - t0).as_millis() as u64,
        synth_ms: (t2 - t1).as_millis() as u64,
        first_chunk_ms,
    }
}

/// `<bin> __tts_synth__`: one request on stdin, one answer line on stdout, exit 0 on success.
pub(crate) fn main() -> ! {
    let mut input = String::new();
    let res = match std::io::Read::read_to_string(&mut std::io::stdin(), &mut input) {
        Err(e) => Response::failed(format!("could not read the request: {e}")),
        Ok(_) => match serde_json::from_str::<Request>(&input) {
            Err(e) => Response::failed(format!("not a speech request: {e}")),
            Ok(req) => run(&req, &mut |line| print_line(line).map_err(|e| format!("stdout: {e}"))),
        },
    };
    let ok = res.error().is_none();
    let _ = print_line(&serde_json::to_string(&res).unwrap());
    std::process::exit(if ok { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_read_as_ts_writes_them() {
        let done: Response = serde_json::from_str(r#"{"ok":true,"durationSec":1.5,"sampleRate":44100,"loadMs":600,"synthMs":900}"#).unwrap();
        assert_eq!(done.error(), None);
        let failed: Response = serde_json::from_str(r#"{"ok":false,"error":"no"}"#).unwrap();
        assert_eq!(failed.error(), Some("no"));
        assert_eq!(serde_json::to_value(Response::failed("x")).unwrap(), serde_json::json!({"ok": false, "error": "x"}));
        let req = Request {
            lib_dir: "/l".into(),
            model_dir: "/m".into(),
            model_files: None,
            text: "Dạ anh".into(),
            lang: "vi".into(),
            sid: 0,
            speed: 1.0,
            steps: 8,
            num_threads: 4,
            out_path: "/o.wav".into(),
            stream: false,
            max_chunk_chars: None,
            engine: Engine::Supertonic,
            vieneu: None,
        };
        assert_eq!(
            serde_json::to_value(&req).unwrap(),
            serde_json::json!({"libDir":"/l","modelDir":"/m","text":"Dạ anh","lang":"vi","sid":0,"speed":1.0,"steps":8,"numThreads":4,"outPath":"/o.wav"})
        );
    }

    #[test]
    fn korva_is_read_from_its_own_component_under_its_own_file_names_and_supertonic_3_asks_as_before() {
        let dir_of = |id: &str| PathBuf::from(format!("/c/{id}"));
        let reading = || Reading { text: "Dạ anh", lang: "vi", sid: 4, speed: 1.0, steps: 8, out_path: "/o.wav".into(), stream: false };
        let korva = Request::for_model(&catalog::KORVA, &dir_of, reading());
        assert_eq!((korva.engine, korva.lib_dir.as_path(), korva.model_dir.as_path()), (Engine::Supertonic, std::path::Path::new("/c/sherpa-lib"), std::path::Path::new("/c/korva-onnx")));
        assert_eq!(korva.model_files.as_deref(), Some(&catalog::KORVA_FILES.map(String::from)[..]));
        let wire = serde_json::to_value(&korva).unwrap();
        assert_eq!(wire["modelFiles"][0], "duration_predictor.onnx");
        assert_eq!(serde_json::from_value::<Request>(wire).unwrap(), korva, "the child reads back what was sent");
        let supertonic = serde_json::to_value(Request::for_model(&catalog::SUPERTONIC, &dir_of, reading())).unwrap();
        assert!(supertonic.get("modelFiles").is_none(), "{supertonic}");
        assert_eq!(supertonic["modelDir"], "/c/supertonic-3");
        assert!(Request::for_model(&catalog::VIENEU_TURBO, &dir_of, reading()).model_files.is_none());
    }

    #[test]
    fn a_library_that_will_not_load_is_a_failed_answer() {
        let dir = tempfile::tempdir().unwrap();
        let req = Request {
            lib_dir: dir.path().into(),
            model_dir: dir.path().into(),
            model_files: None,
            text: "OK.".into(),
            lang: "en".into(),
            sid: 0,
            speed: 1.0,
            steps: 2,
            num_threads: 1,
            out_path: dir.path().join("o.wav"),
            stream: false,
            max_chunk_chars: None,
            engine: Engine::Supertonic,
            vieneu: None,
        };
        let res = run(&req, &mut |_| Ok(()));
        assert!(res.error().unwrap().starts_with("could not load "), "{res:?}");
    }
}
