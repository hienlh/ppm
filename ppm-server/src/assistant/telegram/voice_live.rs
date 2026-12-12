//! The production voice pipeline behind the bridge's `VoiceDeps` (`voice-message.service.ts`, `voice-audio.ts`,
//! `whisper-transcribe.service.ts`, `whisper-paths.ts`): `Speech` handles audio conversion (ffmpeg to 16 kHz mono WAV)
//! and standalone `whisper-cli` invocation for unit tests, while `LiveVoice` delegates readiness and transcription
//! (including Haiku cleanup, auto vocabulary, edit learning, and GPU/CPU fallback) to `crate::speech::voice`.
//! The audio and the transcript go nowhere else.
use super::{
    voice::{ProcessInput, ProcessResult, VoiceDeps},
    voice_card::VoiceError,
};
use crate::{assistant::telegram::ports::BoxFut, notifications, Server};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::LazyLock,
    time::Duration,
};
#[cfg(all(unix, test))]
use std::time::Instant;
use tokio::{io::AsyncReadExt, process::Command, sync::Mutex};

pub const VOICE_MAX_SECONDS: f64 = 120.0;
/// A recorder stops a little after its limit; a few seconds over it is the same recording.
#[cfg(all(unix, test))]
const DURATION_SLACK_SEC: f64 = 5.0;
/// 16 kHz mono 16-bit is 32 KB/s, so a two-minute WAV is under 4 MB; this leaves room for other formats.
pub const MAX_VOICE_AUDIO_BYTES: usize = 25 * 1024 * 1024;
/// Seconds ffmpeg reads before it stops: past the longest length accepted, so an over-long file still comes out over that
/// length and is refused as too long rather than silently cut to two minutes.
const DECODE_LIMIT_SEC: f64 = VOICE_MAX_SECONDS + 10.0;
const CONVERT_TIMEOUT: Duration = Duration::from_secs(60);
#[cfg(all(unix, test))]
const WHISPER_TIMEOUT: Duration = Duration::from_secs(180);
/// Longest vocabulary hint passed on: whisper keeps at most half its text context for it anyway.
#[cfg(test)]
const MAX_PROMPT_CHARS: usize = 1_000;
#[cfg(test)]
const PROMPT_MAX_CHARS: usize = 600;
#[cfg(test)]
const PROMPT_MAX_TOKENS: usize = 200;
#[cfg(test)]
const FADE_MS: i64 = 30 * 24 * 60 * 60 * 1000;
#[cfg(test)]
const ASSISTANT_PROJECT: &str = "__assistant__";

/// The model files PPM installs, best last-resort first as the catalog lists them (`whisper-catalog.ts`).
#[cfg(test)]
pub const MODEL_FILES: [&str; 3] = ["ggml-base-q5_1.bin", "ggml-small-q5_1.bin", "ggml-large-v3-turbo-q5_0.bin"];
#[cfg(test)]
pub const VAD_FILE: &str = "ggml-silero-v5.1.2.bin";

fn err(code: &str, message: impl Into<String>) -> VoiceError {
    VoiceError { code: Some(code.into()), message: message.into() }
}

// ---- audio ---------------------------------------------------------------------------------------------------------

/// A RIFF/WAVE file, by its first twelve bytes.
pub fn is_wav(b: &[u8]) -> bool {
    b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WAVE"
}

/// Seconds of audio in a PCM WAV, from its `fmt ` byte rate and its `data` chunk size (capped at what the file really
/// holds, for a header written before the recording ended); `None` when the chunks are not there.
pub fn wav_duration_sec(b: &[u8]) -> Option<f64> {
    if !is_wav(b) {
        return None;
    }
    let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as usize;
    let (mut byte_rate, mut offset) = (0usize, 12usize);
    while offset + 8 <= b.len() {
        let id = &b[offset..offset + 4];
        let size = u32_at(offset + 4);
        let body = offset + 8;
        if id == b"fmt " && body + 12 <= b.len() {
            byte_rate = u32_at(body + 8);
        }
        if id == b"data" {
            if byte_rate == 0 {
                return None;
            }
            return Some(size.min(b.len() - body) as f64 / byte_rate as f64);
        }
        offset = body + size + (size % 2); // chunks are word-aligned
    }
    None
}

/// ffmpeg's arguments: read at most [`DECODE_LIMIT_SEC`] of `input`, write 16 kHz mono PCM WAV.
pub fn ffmpeg_args(input: &Path, output: &Path) -> Vec<String> {
    let s = |p: &Path| p.to_string_lossy().into_owned();
    ["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-t"]
        .iter()
        .map(|a| a.to_string())
        .chain([DECODE_LIMIT_SEC.to_string(), "-i".into(), s(input), "-vn".into(), "-ac".into(), "1".into(), "-ar".into(), "16000".into(), "-c:a".into(), "pcm_s16le".into(), "-f".into(), "wav".into(), s(output)])
        .collect()
}

// ---- whisper -------------------------------------------------------------------------------------------------------

/// whisper.cpp defaults to 4 threads; measured, 16 is where the curve flattens.
pub fn thread_count(cpus: usize) -> usize {
    cpus.clamp(1, 16)
}

fn normalize(line: &str) -> String {
    let dropped: String = line.to_lowercase().chars().map(|c| if ".,!?;:\"'`*-_()[]…".contains(c) { ' ' } else { c }).collect();
    dropped.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A whole segment the model made up from audio with no speech in it (`whisper-hallucinations.ts`): the sign-off of the
/// channel it was trained on. Whole lines only.
pub fn is_invented_line(line: &str) -> bool {
    let n = normalize(line);
    if n.is_empty() {
        return false;
    }
    n == normalize("Hãy subscribe cho kênh Ghiền Mì Gõ Để không bỏ lỡ những video hấp dẫn") || n == normalize("Cảm ơn các bạn đã theo dõi và hẹn gặp lại.") || n.contains(&normalize("Ghiền Mì Gõ"))
}

/// A non-speech annotation on a line of its own: "[BLANK_AUDIO]", "(nhạc)", "*gunshot*".
fn is_annotation(line: &str) -> bool {
    let mut chars = line.chars();
    let (Some(first), Some(last)) = (chars.next(), line.chars().last()) else { return false };
    line.chars().count() >= 2 && "[(*".contains(first) && "])*".contains(last) && !line[first.len_utf8()..line.len() - last.len_utf8()].contains([')', ']', '*'])
}

/// `-nt` prints text without timestamps, one line per segment. Three kinds of line are not something anyone dictated: an
/// annotation, a line with no letter or digit in it at all, and a sentence invented out of non-speech.
pub fn parse_whisper_text(stdout: &str) -> String {
    stdout
        .split('\n')
        .map(str::trim)
        .filter(|l| !l.is_empty() && !is_annotation(l) && l.chars().any(char::is_alphanumeric) && !is_invented_line(l))
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// `--prompt` is passed as its own argv element, so nothing in it can reach a shell. `carry_prompt` adds
/// `--carry-initial-prompt`, so a two-minute message keeps its word list past the first half minute.
#[cfg(test)]
pub fn whisper_args(wav: &Path, model: &Path, vad_model: &Path, language: &str, prompt: &str, carry_prompt: bool, cpus: usize) -> Vec<String> {
    let hint: String = prompt.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(MAX_PROMPT_CHARS).collect();
    let mut a: Vec<String> = ["-m", &model.to_string_lossy(), "-f", &wav.to_string_lossy(), "-l", language, "-t", &thread_count(cpus).to_string(), "-nt", "-np", "--vad", "--vad-model", &vad_model.to_string_lossy()]
        .iter()
        .map(|s| s.to_string())
        .collect();
    if !hint.is_empty() {
        a.extend(["--prompt".into(), hint]);
        if carry_prompt {
            a.push("--carry-initial-prompt".into());
        }
    }
    a
}

#[cfg(test)]
fn estimate_tokens(word: &str) -> usize {
    let (ascii, other) = word.chars().fold((0usize, 0usize), |(a, o), c| if (c as u32) < 128 { (a + 1, o) } else { (a, o + 1) });
    ascii.div_ceil(3) + other * 2 + 1
}

/// The words in order, each once (compared without case), cut at a whole word within the characters and tokens Whisper's
/// prompt can hold (`whisperPromptWords`).
#[cfg(test)]
pub fn prompt_words(words: &[String]) -> Vec<String> {
    let (mut seen, mut kept) = (std::collections::HashSet::new(), vec![]);
    let (mut length, mut tokens) = (0usize, 0usize);
    for raw in words {
        let word = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        if word.is_empty() || !seen.insert(word.to_lowercase()) {
            continue;
        }
        let added = if kept.is_empty() { 0 } else { 2 } + word.encode_utf16().count();
        let added_tokens = estimate_tokens(&word);
        if length + added > PROMPT_MAX_CHARS || tokens + added_tokens > PROMPT_MAX_TOKENS {
            break;
        }
        length += added;
        tokens += added_tokens;
        kept.push(word);
    }
    kept
}

/// Whether Whisper wrote its own prompt back instead of speech: a comma list made mostly of the prompt's words, in order.
pub fn looks_like_prompt_echo(transcript: &str, prompt: &[String]) -> bool {
    let pieces: Vec<String> = transcript.split(',').map(|p| p.trim_end_matches(|c: char| c == '.' || c.is_whitespace()).trim().to_lowercase()).filter(|p| !p.is_empty()).collect();
    if pieces.len() < 5 {
        return false;
    }
    let order: std::collections::HashMap<String, usize> = prompt.iter().enumerate().map(|(i, w)| (w.to_lowercase(), i)).collect();
    let mut last: i64 = -1;
    for piece in pieces {
        match order.get(&piece) {
            Some(&at) if at as i64 > last => last = at as i64,
            _ => return false,
        }
    }
    true
}

// ---- the word lists --------------------------------------------------------------------------------------------------

#[cfg(test)]
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
#[cfg(test)]
fn is_self_taught(l: &Value) -> bool {
    matches!(l["source"].as_str(), Some("cleanup" | "chat"))
}
#[cfg(test)]
fn is_faded(l: &Value, now_ms: i64) -> bool {
    if !is_self_taught(l) {
        return false;
    }
    let last = l["lastUsedAt"].as_str().unwrap_or_else(|| text(&l["at"]));
    last.parse::<jiff::Timestamp>().is_ok_and(|t| now_ms - t.as_millisecond() > FADE_MS)
}
#[cfg(test)]
fn by_use(a: &Value, b: &Value) -> std::cmp::Ordering {
    let hits = |v: &Value| v["hits"].as_i64().unwrap_or(1);
    hits(b).cmp(&hits(a)).then_with(|| text(&b["at"]).cmp(text(&a["at"])))
}
#[cfg(test)]
fn strings(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(|w| w.as_str().map(str::to_owned)).collect()).unwrap_or_default()
}
#[cfg(test)]
fn dedupe(words: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    words.into_iter().filter(|w| seen.insert(w.to_lowercase())).collect()
}

/// The list handed to Whisper's prompt (`composeVoiceWords().whisper`): the project's own words, what it learned (terms,
/// not phrases; what PPM taught itself only while self-learning is on), the user's global words, and — for the Assistant,
/// which is spoken to about every project — what each project learned. Words picked up from a project's own text are not
/// read here.
#[cfg(test)]
pub fn whisper_words(config: &Value, project: &str, now_ms: i64) -> Vec<String> {
    let self_learning = config["enabled"] == true && config["self_learning"] == true;
    let own = if project != "__proto__" { config["projects"].get(project).cloned().unwrap_or(Value::Null) } else { Value::Null };
    let mut learned: Vec<Value> = own["learned"].as_array().cloned().unwrap_or_default().into_iter().filter(|l| !is_faded(l, now_ms) && (self_learning || !is_self_taught(l))).collect();
    learned.sort_by(by_use);
    let terms: Vec<String> = learned.iter().filter(|l| l["kind"] != "phrase").map(|l| text(&l["word"]).to_owned()).collect();
    let others: Vec<String> = if self_learning && project == ASSISTANT_PROJECT {
        let mut all: Vec<Value> = config["projects"]
            .as_object()
            .map(|m| m.iter().filter(|(name, _)| name.as_str() != project).flat_map(|(_, p)| p["learned"].as_array().cloned().unwrap_or_default()).collect())
            .unwrap_or_default();
        all.retain(|l| !is_faded(l, now_ms));
        all.sort_by(by_use);
        all.iter().filter(|l| l["kind"] != "phrase").map(|l| text(&l["word"]).to_owned()).collect()
    } else {
        vec![]
    };
    dedupe([strings(&own["words"]), terms, strings(&config["words"]), others].concat())
}

// ---- tools on the host -------------------------------------------------------------------------------------------------

/// Where a whisper install lives and how the audio tools are found. `ffmpeg: None` looks on `PATH` at each use.
#[derive(Clone)]
pub struct Speech {
    pub home: PathBuf,
    pub ffmpeg: Option<PathBuf>,
    /// A `whisper-cli` outside the install (PPM's own wins), asked first by tests.
    #[cfg(all(unix, test))]
    pub system_whisper: Option<PathBuf>,
}

/// One whisper-cli at a time: two at once would each load the model and fight for the same cores.
pub(crate) static WHISPER_LOCK: LazyLock<Mutex<()>> = LazyLock::new(Mutex::default);

/// A program on `PATH`, as a shell finds it: on Windows that is `ffmpeg.exe` for `ffmpeg` (`PATHEXT`). Joining the
/// bare name found nothing there, so every Telegram voice note was refused as "needs ffmpeg" on a host that had it.
fn which(name: &str) -> Option<PathBuf> {
    crate::media_h264::which_in_path(name, None).map(PathBuf::from)
}

impl Speech {
    pub fn new(home: &Path) -> Self {
        Self {
            home: home.to_path_buf(),
            ffmpeg: None,
            #[cfg(all(unix, test))]
            system_whisper: None,
        }
    }
    fn dir(&self) -> PathBuf {
        self.home.join("whisper")
    }
    #[cfg(all(unix, test))]
    fn model_dir(&self) -> PathBuf {
        self.dir().join("models")
    }
    fn tmp_dir(&self) -> PathBuf {
        self.dir().join("tmp")
    }
    #[cfg(all(unix, test))]
    pub fn vad_model(&self) -> PathBuf {
        self.model_dir().join(VAD_FILE)
    }

    /// The installed `whisper-cli`: PPM's own (in `whisper/bin`, or one directory below, whose name carries the build
    /// tag), else the host's.
    #[cfg(all(unix, test))]
    pub fn binary(&self) -> Option<PathBuf> {
        let root = self.dir().join("bin");
        let direct = root.join("whisper-cli");
        if direct.is_file() {
            return Some(direct);
        }
        if let Ok(entries) = std::fs::read_dir(&root) {
            let mut dirs: Vec<PathBuf> = entries.flatten().filter(|e| e.path().is_dir()).map(|e| e.path()).collect();
            dirs.sort();
            if let Some(found) = dirs.into_iter().map(|d| d.join("whisper-cli")).find(|p| p.is_file()) {
                return Some(found);
            }
        }
        self.system_whisper.clone().filter(|p| p.is_file()).or_else(|| which("whisper-cli")).or_else(|| ["/opt/homebrew/bin/whisper-cli", "/usr/local/bin/whisper-cli", "/usr/bin/whisper-cli"].iter().map(PathBuf::from).find(|p| p.is_file()))
    }

    /// The installed model, found by which catalog file exists on disk.
    #[cfg(all(unix, test))]
    pub fn model(&self) -> Option<PathBuf> {
        MODEL_FILES.iter().map(|f| self.model_dir().join(f)).find(|p| p.exists())
    }

    /// A binary, a model and the VAD model: what a message needs.
    #[cfg(all(unix, test))]
    pub fn ready(&self) -> bool {
        self.binary().is_some() && self.model().is_some() && self.vad_model().exists()
    }

    fn ffmpeg_binary(&self) -> Option<PathBuf> {
        self.ffmpeg.clone().or_else(|| which("ffmpeg"))
    }

    /// `audio` as a WAV whisper can read; anything that is not one already goes through ffmpeg, which reads and writes
    /// temp files (a WAV written to a pipe cannot be rewound to fill in its header's sizes).
    pub async fn to_wav(&self, audio: &[u8]) -> Result<Vec<u8>, VoiceError> {
        if is_wav(audio) {
            return Ok(audio.to_vec());
        }
        // A Telegram voice note (Ogg/Opus) is decoded in-process, so voice needs no ffmpeg on the host.
        if crate::speech::ogg_opus::is_ogg_opus(audio) {
            let audio = audio.to_vec();
            return tokio::task::spawn_blocking(move || crate::speech::ogg_opus::to_wav(&audio, DECODE_LIMIT_SEC as u64))
                .await
                .map_err(|e| err("unreadable_audio", e.to_string()))?
                .map_err(|e| err("unreadable_audio", format!("This voice note could not be read: {e}")));
        }
        let Some(ffmpeg) = self.ffmpeg_binary() else {
            return Err(err("ffmpeg_missing", "Reading this audio needs ffmpeg on the PPM host (a WAV recording does not)"));
        };
        let tmp = self.tmp_dir();
        std::fs::create_dir_all(&tmp).map_err(|e| err("unreadable_audio", e.to_string()))?;
        let id = uuid::Uuid::new_v4();
        let (input, output) = (tmp.join(format!("{id}.in")), tmp.join(format!("{id}.wav")));
        let result = async {
            std::fs::write(&input, audio).map_err(|e| err("unreadable_audio", e.to_string()))?;
            let run = run(&ffmpeg, &ffmpeg_args(&input, &output), CONVERT_TIMEOUT).await.map_err(|e| err("ffmpeg_missing", format!("Could not start ffmpeg: {e}")))?;
            if run.timed_out {
                return Err(err("unreadable_audio", "ffmpeg took too long to read this audio"));
            }
            if run.code != Some(0) {
                let detail = run.stderr.trim().lines().last().map(str::to_owned).unwrap_or_else(|| format!("exit {}", run.code.map_or("?".into(), |c| c.to_string())));
                return Err(err("unreadable_audio", format!("ffmpeg could not read this audio: {detail}")));
            }
            let wav = std::fs::read(&output).unwrap_or_default();
            if !is_wav(&wav) {
                return Err(err("unreadable_audio", "ffmpeg produced no audio from this file"));
            }
            Ok(wav)
        }
        .await;
        let _ = std::fs::remove_file(&input);
        let _ = std::fs::remove_file(&output);
        result
    }

    /// Whether this `whisper-cli` knows `--carry-initial-prompt`: an older build rejects an unknown flag and every
    /// transcription would fail. Asked from its own `--help`.
    #[cfg(all(unix, test))]
    async fn supports_carry_prompt(binary: &Path) -> bool {
        match run(binary, &["--help".into()], Duration::from_secs(3)).await {
            Ok(r) => r.stdout.contains("--carry-initial-prompt") || r.stderr.contains("--carry-initial-prompt"),
            Err(_) => false,
        }
    }

    /// One `whisper-cli` run over a temp WAV, under the lock. Errors when Whisper is not installed, the run fails or it
    /// outruns the timeout.
    #[cfg(all(unix, test))]
    pub async fn transcribe(&self, wav: &[u8], language: &str, prompt: &str) -> Result<(String, u64), String> {
        let _held = WHISPER_LOCK.lock().await;
        let (Some(binary), Some(model)) = (self.binary(), self.model()) else { return Err("Whisper is not installed on this host".into()) };
        let tmp = self.tmp_dir();
        std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
        let path = tmp.join(format!("{}.wav", uuid::Uuid::new_v4()));
        std::fs::write(&path, wav).map_err(|e| e.to_string())?;
        // Asked before the clock starts: the first message after a start pays one `--help` run for it.
        let carry = !prompt.trim().is_empty() && Self::supports_carry_prompt(&binary).await;
        let started = Instant::now();
        let args = whisper_args(&path, &model, &self.vad_model(), language, prompt, carry, std::thread::available_parallelism().map_or(4, |n| n.get()));
        let result = run(&binary, &args, WHISPER_TIMEOUT).await;
        let _ = std::fs::remove_file(&path);
        let run = result.map_err(|e| e.to_string())?;
        if run.timed_out {
            return Err("whisper-cli failed: it took too long".into());
        }
        if run.code != Some(0) {
            let detail = run.stderr.trim().lines().last().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).unwrap_or_else(|| format!("exit {}", run.code.map_or("?".into(), |c| c.to_string())));
            return Err(format!("whisper-cli failed: {detail}"));
        }
        Ok((parse_whisper_text(&run.stdout), started.elapsed().as_millis() as u64))
    }

    /// A voice message from audio to text (`processVoiceMessage`, the hints path). `words` are the project's hint words.
    #[cfg(all(unix, test))]
    pub async fn process(&self, audio: &[u8], words: &[String], lang: &str) -> Result<ProcessResult, VoiceError> {
        if audio.is_empty() {
            return Err(err("empty_audio", "The recording is empty"));
        }
        if audio.len() > MAX_VOICE_AUDIO_BYTES {
            return Err(err("too_long", "The recording is too large"));
        }
        if !self.ready() {
            return Err(err("whisper_missing", "Whisper is not installed on this host"));
        }
        let wav = self.to_wav(audio).await?;
        if let Some(seconds) = wav_duration_sec(&wav) {
            if seconds > VOICE_MAX_SECONDS + DURATION_SLACK_SEC {
                return Err(err("too_long", format!("A voice message can be at most {} minutes long", VOICE_MAX_SECONDS / 60.0)));
            }
        }
        let lang = if lang == "auto" || (lang.len() == 2 && lang.bytes().all(|b| b.is_ascii_lowercase())) { lang } else { "vi" };
        let hint = prompt_words(words);
        let (heard, ms) = match self.transcribe(&wav, lang, &hint.join(", ")).await {
            Ok(t) => t,
            Err(e) => return Err(err(if self.ready() { "transcribe_failed" } else { "whisper_missing" }, e)),
        };
        let heard = heard.trim().to_owned();
        let raw = if !heard.is_empty() && looks_like_prompt_echo(&heard, &hint) { String::new() } else { heard };
        let silent = raw.is_empty();
        Ok(ProcessResult {
            #[cfg(all(unix, test))]
            text: raw.clone(),
            #[cfg(not(all(unix, test)))]
            text: raw,
            #[cfg(all(unix, test))]
            raw,
            cleaned: false,
            cleanup_error: None,
            cleanup_skipped: !silent,
            transcribe_ms: ms,
            cleanup_ms: 0,
            fixes: vec![],
            learned: vec![],
        })
    }
}

struct Run {
    code: Option<i32>,
    #[cfg(all(unix, test))]
    stdout: String,
    stderr: String,
    timed_out: bool,
}

/// Runs a program to its end or `limit`, whichever comes first (then it is killed). A missing binary is an `Err`, not a
/// panic: every per-OS tool is a missing binary somewhere.
async fn run(program: &Path, args: &[String], limit: Duration) -> std::io::Result<Run> {
    let mut child = Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn()?;
    let (mut out, mut err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let read = async {
        let (mut o, mut e) = (String::new(), String::new());
        let _ = tokio::join!(out.read_to_string(&mut o), err.read_to_string(&mut e));
        let status = child.wait().await;
        (o, e, status)
    };
    match tokio::time::timeout(limit, read).await {
        Ok((_stdout, stderr, status)) => Ok(Run {
            code: status?.code(),
            #[cfg(all(unix, test))]
            stdout: _stdout,
            stderr,
            timed_out: false,
        }),
        Err(_) => Ok(Run {
            code: None,
            #[cfg(all(unix, test))]
            stdout: String::new(),
            stderr: String::new(),
            timed_out: true,
        }),
    }
}

// ---- the bridge's side -----------------------------------------------------------------------------------------------

/// The pipeline as Settings → Voice configures it, on the server's database and PPM folder.
pub struct LiveVoice {
    pub s: Server,
}

impl LiveVoice {
    pub fn new(s: &Server) -> Self {
        Self { s: s.clone() }
    }
    fn config(&self) -> Value {
        crate::storage::open_known(&self.s.home, Some(self.s.db_id)).ok().and_then(|db| notifications::read(&db, "voice_message")).unwrap_or(Value::Null)
    }
}

impl VoiceDeps for LiveVoice {
    fn enabled(&self) -> bool {
        self.config()["enabled"] == true
    }
    fn whisper_ready(&self) -> bool {
        crate::speech::voice::whisper_ready(&self.s.home)
    }
    fn enable(&self) -> Result<(), String> {
        crate::voice_settings::enable_from_telegram(&self.s)
    }
    fn review_before_send(&self) -> bool {
        self.config()["review_before_send"] != false
    }
    fn process(&self, input: ProcessInput) -> BoxFut<Result<ProcessResult, VoiceError>> {
        let s = self.s.clone();
        Box::pin(async move {
            let out = crate::speech::voice::process_voice_message(
                &s,
                crate::speech::voice::VoiceMessageInput {
                    audio: input.audio,
                    project: input.project,
                    surface: "telegram",
                    session_id: input.session_id,
                    provider_id: input.provider_id,
                    typed: None,
                    lang: None,
                },
            )
            .await
            .map_err(|e| VoiceError {
                code: e.code.map(str::to_owned),
                message: e.message,
            })?;
            let fixes = out
                .fixes
                .iter()
                .filter_map(|f| {
                    Some(super::voice_card::Fix {
                        from: f["from"].as_str()?.to_owned(),
                        to: f["to"].as_str()?.to_owned(),
                    })
                })
                .collect();
            let learned = out
                .learned
                .iter()
                .filter_map(|l| {
                    Some(super::voice_card::Learned {
                        word: l["word"].as_str()?.to_owned(),
                        from: l["from"].as_str().unwrap_or("").to_owned(),
                    })
                })
                .collect();
            Ok(ProcessResult {
                #[cfg(all(unix, test))]
                raw: out.raw,
                text: out.text,
                cleaned: out.cleaned,
                cleanup_error: out.cleanup_error,
                cleanup_skipped: out.cleanup_skipped,
                transcribe_ms: out.transcribe_ms,
                cleanup_ms: out.cleanup_ms,
                fixes,
                learned,
            })
        })
    }
    fn learn(&self, project: &str, before: &str, after: &str) -> BoxFut<Result<Vec<super::voice_card::Learned>, String>> {
        let (s, project, before, after) = (self.s.clone(), project.to_owned(), before.to_owned(), after.to_owned());
        Box::pin(async move {
            let added = crate::speech::voice::learn_from_edit(&s, &project, &before, &after)
                .await
                .map_err(|e| e.message)?;
            Ok(added
                .iter()
                .filter_map(|l| {
                    Some(super::voice_card::Learned {
                        word: l["word"].as_str()?.to_owned(),
                        from: l["from"].as_str().unwrap_or("").to_owned(),
                    })
                })
                .collect())
        })
    }
    fn uploads_dir(&self) -> PathBuf {
        self.s.home.join("uploads")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    fn wav(seconds: f64) -> Vec<u8> {
        let data = (seconds * 32_000.0) as u32;
        let mut b = b"RIFF".to_vec();
        b.extend((36 + data).to_le_bytes());
        b.extend(b"WAVEfmt ");
        b.extend(16u32.to_le_bytes());
        b.extend([1, 0, 1, 0]);
        b.extend(16_000u32.to_le_bytes());
        b.extend(32_000u32.to_le_bytes());
        b.extend([2, 0, 16, 0]);
        b.extend(b"data");
        b.extend(data.to_le_bytes());
        b.extend(vec![0u8; data as usize]);
        b
    }

    #[cfg(unix)]
    fn script(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// An install in a scratch folder: a fake `whisper-cli` that records its arguments and prints `said`, the models, and
    /// a fake ffmpeg that writes a two-second WAV.
    #[cfg(unix)]
    fn install(said: &str) -> (tempfile::TempDir, Speech) {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        script(
            &home.join("whisper/bin/whisper-bin-test/whisper-cli"),
            &format!("case \"$1\" in --help) echo '--carry-initial-prompt'; exit 0;; esac\nprintf '%s\\n' \"$@\" > \"{}/args\"\nprintf '{said}'", home.display()),
        );
        std::fs::create_dir_all(home.join("whisper/models")).unwrap();
        std::fs::write(home.join("whisper/models").join(MODEL_FILES[0]), b"m").unwrap();
        std::fs::write(home.join("whisper/models").join(VAD_FILE), b"v").unwrap();
        std::fs::write(home.join("two-seconds.wav"), wav(2.0)).unwrap();
        script(&home.join("ffmpeg"), &format!("for a; do last=$a; done\ncp \"{}/two-seconds.wav\" \"$last\"", home.display()));
        let mut speech = Speech::new(&home);
        speech.ffmpeg = Some(home.join("ffmpeg"));
        (dir, speech)
    }

    #[test]
    fn the_wav_header_gives_its_length_and_only_a_riff_wave_is_one() {
        assert!((wav_duration_sec(&wav(2.0)).unwrap() - 2.0).abs() < 1e-9);
        assert!(wav_duration_sec(b"OggS....").is_none() && !is_wav(b"RIFF"));
        // A header written before the recording ended claims more than the file holds.
        let mut cut = wav(2.0);
        cut.truncate(44 + 16_000);
        assert!((wav_duration_sec(&cut).unwrap() - 0.5).abs() < 1e-9);
    }

    #[test]
    fn whisper_output_loses_annotations_bare_marks_and_the_invented_sign_off() {
        let out = "[BLANK_AUDIO]\n Xin  chào \n(nhạc)\n.\n*gunshot*\nHãy subscribe cho kênh Ghiền Mì Gõ Để không bỏ lỡ những video hấp dẫn\nhôm nay [ok] nhé\nCảm ơn các bạn đã theo dõi và hẹn gặp lại.\n";
        assert_eq!(parse_whisper_text(out), "Xin chào hôm nay [ok] nhé");
        assert_eq!(parse_whisper_text("\n \n"), "");
        assert!(is_invented_line("hãy subscribe cho kênh Ghiền Mì Gõ!") && !is_invented_line("hello"));
    }

    #[test]
    fn the_arguments_pass_the_prompt_as_one_element_and_the_carry_flag_only_with_one() {
        let a = whisper_args(Path::new("/t/a.wav"), Path::new("/m/x.bin"), Path::new("/m/vad.bin"), "vi", "PPM,\n  Bun;rm -rf", true, 64);
        assert_eq!(a[..4], ["-m", "/m/x.bin", "-f", "/t/a.wav"]);
        assert!(a.windows(2).any(|w| w == ["-t", "16"]));
        let at = a.iter().position(|x| x == "--prompt").unwrap();
        assert_eq!(a[at + 1], "PPM, Bun;rm -rf");
        assert_eq!(a.last().unwrap(), "--carry-initial-prompt");
        let none = whisper_args(Path::new("a"), Path::new("m"), Path::new("v"), "vi", "  ", true, 0);
        assert!(!none.contains(&"--prompt".to_owned()) && !none.contains(&"--carry-initial-prompt".to_owned()));
        assert!(none.windows(2).any(|w| w == ["-t", "1"]));
    }

    #[test]
    fn the_prompt_keeps_whole_words_in_order_each_once_within_its_limits() {
        let words: Vec<String> = ["PPM", "ppm", "Bun", "  ", "Ghiền  Mì"].iter().map(|s| s.to_string()).collect();
        assert_eq!(prompt_words(&words), ["PPM", "Bun", "Ghiền Mì"]);
        let many: Vec<String> = (0..500).map(|i| format!("word{i}")).collect();
        let kept = prompt_words(&many);
        assert!(kept.join(", ").len() <= PROMPT_MAX_CHARS && kept.len() < 500 && kept[0] == "word0");
        assert_eq!(estimate_tokens("ab"), 2);
        assert_eq!(estimate_tokens("ề"), 3);
    }

    #[test]
    fn a_list_read_back_in_order_is_not_speech_but_a_few_names_said_with_other_words_are() {
        let prompt: Vec<String> = ["Alpha", "Beta", "Gamma", "Delta", "Epsilon", "Zeta"].iter().map(|s| s.to_string()).collect();
        assert!(looks_like_prompt_echo("Alpha, Beta, Gamma, Delta, Epsilon.", &prompt));
        assert!(!looks_like_prompt_echo("Alpha, Beta, then Gamma, Delta, Epsilon", &prompt));
        assert!(!looks_like_prompt_echo("Beta, Alpha, Gamma, Delta, Epsilon", &prompt));
        assert!(!looks_like_prompt_echo("Alpha, Beta", &prompt));
    }

    #[test]
    fn the_word_lists_follow_the_self_learning_switch_and_let_taught_words_fade() {
        let now = jiff::Timestamp::now();
        let (fresh, old) = (now.to_string(), (now - jiff::SignedDuration::from_hours(24 * 40)).to_string());
        let mut config = json!({"enabled":true,"self_learning":false,"words":["Global","ppm"],
            "projects":{"p":{"words":["Own"],"learned":[
                {"word":"Typed","from":"x","at":fresh,"source":"edit","hits":3},
                {"word":"Taught","from":"y","at":fresh,"source":"cleanup"},
                {"word":"Stale","from":"z","at":old,"source":"cleanup"},
                {"word":"ra lệnh","from":"w","at":fresh,"source":"edit","kind":"phrase"}]},
                "q":{"words":[],"learned":[{"word":"Elsewhere","from":"e","at":fresh,"source":"chat"}]}}});
        let ms = now.as_millisecond();
        // Off: what PPM taught itself pauses, words the user taught stay, phrases never reach Whisper.
        assert_eq!(whisper_words(&config, "p", ms), ["Own", "Typed", "Global", "ppm"]);
        config["self_learning"] = json!(true);
        assert_eq!(whisper_words(&config, "p", ms), ["Own", "Typed", "Taught", "Global", "ppm"], "a month unused fades");
        assert_eq!(whisper_words(&config, ASSISTANT_PROJECT, ms), ["Global", "ppm", "Typed", "Taught", "Elsewhere"]);
        assert_eq!(whisper_words(&json!(null), "p", ms), Vec::<String>::new());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_voice_note_is_converted_transcribed_with_the_words_and_the_temp_files_are_gone() {
        let (dir, speech) = install("[BLANK_AUDIO]\\n Xin chào PPM \\n");
        assert!(speech.ready());
        let words = vec!["PPM".to_owned(), "Bun".to_owned()];
        let r = speech.process(b"OggS-not-a-wav", &words, "vi").await.unwrap();
        assert_eq!((r.raw.as_str(), r.text.as_str(), r.cleaned, r.cleanup_skipped), ("Xin chào PPM", "Xin chào PPM", false, true));
        let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
        assert!(args.contains("-l\nvi\n") && args.contains("--prompt\nPPM, Bun\n") && args.contains("--carry-initial-prompt"), "{args}");
        assert!(args.contains("--vad\n") && args.contains("ggml-silero"));
        let left: Vec<_> = std::fs::read_dir(dir.path().join("whisper/tmp")).unwrap().flatten().collect();
        assert!(left.is_empty(), "temp files removed: {left:?}");
        // A WAV never needs ffmpeg.
        let mut without = speech.clone();
        without.ffmpeg = Some(dir.path().join("no-such-ffmpeg"));
        assert_eq!(without.process(&wav(1.0), &[], "vi").await.unwrap().text, "Xin chào PPM");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn silence_and_a_written_back_prompt_come_out_empty_and_a_bad_language_falls_back() {
        let (dir, speech) = install("Hãy subscribe cho kênh Ghiền Mì Gõ Để không bỏ lỡ những video hấp dẫn\\n");
        let r = speech.process(&wav(1.0), &[], "xx1").await.unwrap();
        assert_eq!((r.raw.as_str(), r.cleanup_skipped), ("", false));
        assert!(std::fs::read_to_string(dir.path().join("args")).unwrap().contains("-l\nvi\n"));
        let (_d2, echo) = install("Alpha, Beta, Gamma, Delta, Epsilon\\n");
        let words: Vec<String> = ["Alpha", "Beta", "Gamma", "Delta", "Epsilon"].iter().map(|s| s.to_string()).collect();
        assert_eq!(echo.process(&wav(1.0), &words, "auto").await.unwrap().raw, "");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn each_failure_has_its_own_code() {
        let (dir, mut speech) = install("hi\\n");
        let code = |e: VoiceError| e.code.unwrap();
        assert_eq!(code(speech.process(b"", &[], "vi").await.err().unwrap()), "empty_audio");
        assert_eq!(code(speech.process(&vec![0u8; MAX_VOICE_AUDIO_BYTES + 1], &[], "vi").await.err().unwrap()), "too_long");
        assert_eq!(code(speech.process(&wav(130.0), &[], "vi").await.err().unwrap()), "too_long");
        assert!(speech.process(&wav(124.0), &[], "vi").await.is_ok(), "a few seconds over the limit is the same recording");
        // ffmpeg missing, failing, and producing nothing.
        speech.ffmpeg = Some(dir.path().join("none"));
        assert_eq!(code(speech.process(b"ogg", &[], "vi").await.err().unwrap()), "ffmpeg_missing");
        script(&dir.path().join("ffmpeg"), "echo 'Invalid data found' >&2; exit 1");
        speech.ffmpeg = Some(dir.path().join("ffmpeg"));
        let e = speech.process(b"ogg", &[], "vi").await.err().unwrap();
        assert_eq!((e.code.as_deref(), e.message.as_str()), (Some("unreadable_audio"), "ffmpeg could not read this audio: Invalid data found"));
        script(&dir.path().join("ffmpeg"), "exit 0");
        assert_eq!(code(speech.process(b"ogg", &[], "vi").await.err().unwrap()), "unreadable_audio");
        // whisper failing, and whisper gone.
        script(&dir.path().join("whisper/bin/whisper-bin-test/whisper-cli"), "case \"$1\" in --help) exit 0;; esac\necho 'model is corrupt' >&2; exit 3");
        let e = speech.process(&wav(1.0), &[], "vi").await.err().unwrap();
        assert_eq!((e.code.as_deref(), e.message.as_str()), (Some("transcribe_failed"), "whisper-cli failed: model is corrupt"));
        std::fs::remove_dir_all(dir.path().join("whisper/models")).unwrap();
        assert_eq!(code(speech.process(&wav(1.0), &[], "vi").await.err().unwrap()), "whisper_missing");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_flag_for_carrying_the_prompt_is_left_out_of_a_build_that_lacks_it() {
        let (dir, speech) = install("x\\n");
        script(&dir.path().join("whisper/bin/whisper-bin-test/whisper-cli"), &format!("case \"$1\" in --help) echo 'usage'; exit 0;; esac\nprintf '%s\\n' \"$@\" > \"{}/args\"\necho ok", dir.path().display()));
        speech.process(&wav(1.0), &["PPM".to_owned()], "vi").await.unwrap();
        let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
        assert!(args.contains("--prompt") && !args.contains("--carry-initial-prompt"));
    }

    #[cfg(unix)]
    #[test]
    fn the_install_is_found_in_its_own_folder_first_and_is_ready_only_with_all_three_parts() {
        let dir = tempfile::tempdir().unwrap();
        let speech = Speech::new(dir.path());
        assert!(speech.binary().is_none_or(|p| !p.starts_with(dir.path())) && !speech.ready());
        script(&dir.path().join("whisper/bin/whisper-cli"), "true");
        assert_eq!(speech.binary().unwrap(), dir.path().join("whisper/bin/whisper-cli"));
        assert!(!speech.ready());
        std::fs::create_dir_all(dir.path().join("whisper/models")).unwrap();
        std::fs::write(dir.path().join("whisper/models").join(MODEL_FILES[2]), b"m").unwrap();
        assert!(!speech.ready(), "no VAD model yet");
        std::fs::write(dir.path().join("whisper/models").join(VAD_FILE), b"v").unwrap();
        assert!(speech.ready() && speech.model().unwrap().ends_with(MODEL_FILES[2]));
    }

    #[test]
    fn speech_whisper_ready_checks_catalog_binary_model_and_vad() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        assert!(!crate::speech::voice::whisper_ready(home));
        let bin_dir = home.join("whisper/bin/whisper-bin-test");
        let model_dir = home.join("whisper/models");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&model_dir).unwrap();
        let cli = crate::speech::catalog::cli_name(crate::speech::catalog::current_platform());
        std::fs::write(bin_dir.join(cli), b"bin").unwrap();
        assert!(!crate::speech::voice::whisper_ready(home), "missing model + VAD");
        std::fs::write(model_dir.join(MODEL_FILES[0]), b"model").unwrap();
        assert!(!crate::speech::voice::whisper_ready(home), "missing VAD");
        std::fs::write(model_dir.join(VAD_FILE), b"vad").unwrap();
        assert!(crate::speech::voice::whisper_ready(home));
    }
}
