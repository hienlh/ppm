//! A voice reply's audio, from text to a file in `uploads/` (TS `voice-reply-audio.ts`): the speech process writes a
//! WAV, and where ffmpeg exists it becomes Ogg/Opus (what Telegram's `sendVoice` shows as a voice note, ~110 KB per 30 s
//! instead of ~2.6 MB). Without ffmpeg the WAV is kept: PPM's player reads it, and Telegram is skipped.
//!
//! The file is named `<8 hex>-voice-reply.{ogg,wav}` directly inside `uploads/`, so it passes `is_stored_voice_path`
//! and plays through the same route and player as a voice message.
use crate::speech::tts::{catalog, catalog::ModelSpec, lease, runner, synth};
use std::path::{Path, PathBuf};
use std::time::Duration;

const CONVERT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Audio {
    pub path: PathBuf,
    /// `audio/ogg` or `audio/wav`.
    pub mime: &'static str,
    pub duration_sec: f64,
    pub synth_ms: u64,
}

pub(crate) struct SynthInput<'a> {
    pub text: &'a str,
    pub lang: &'a str,
    pub sid: i64,
    pub speed: f64,
    pub steps: i32,
}

/// ffmpeg's arguments for a mono 48 kHz Opus voice note at 32 kbit/s, tuned for speech.
pub(crate) fn ogg_opus_args(input: &Path, output: &Path) -> Vec<String> {
    let s = |p: &Path| p.to_string_lossy().into_owned();
    let mut args: Vec<String> = ["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i"].map(String::from).into();
    args.push(s(input));
    args.extend(["-vn", "-ac", "1", "-ar", "48000", "-c:a", "libopus", "-b:a", "32k", "-application", "voip"].map(String::from));
    args.push(s(output));
    args
}

async fn to_ogg_opus(ffmpeg: &str, wav: &Path, ogg: &Path) -> bool {
    let run = tokio::process::Command::new(ffmpeg)
        .args(ogg_opus_args(wav, ogg))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(CONVERT_TIMEOUT, run).await {
        Ok(Ok(out)) if out.status.success() => true,
        Ok(Ok(out)) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let last = stderr.trim().lines().last().map(str::to_owned).unwrap_or_else(|| format!("exit {}", out.status.code().unwrap_or(-1)));
            plog!(Warn, "voice-reply", "", "ffmpeg could not make the voice note: {last}");
            let _ = std::fs::remove_file(ogg);
            false
        }
        Ok(Err(_)) => false,
        Err(_) => {
            plog!(Warn, "voice-reply", "", "ffmpeg could not make the voice note: it took longer than {} s", CONVERT_TIMEOUT.as_secs());
            let _ = std::fs::remove_file(ogg);
            false
        }
    }
}

/// Test seams: the speech process and ffmpeg.
#[derive(Default, Clone)]
pub(crate) struct AudioOptions {
    pub synth_command: Option<Vec<std::ffi::OsString>>,
    /// `Some(None)`: no ffmpeg on this host.
    pub ffmpeg: Option<Option<String>>,
    pub skip_memory_check: bool,
    /// The free-memory check, before the reading and before each piece's process; the real one when `None`.
    pub memory_low: Option<fn(i64) -> bool>,
}

/// How long the speech process may take for `chars` characters: TS's 90 s, which covers its ~90-word summary, plus
/// 40 ms a character past the first 1,000, since the whole answer is read (4,000 characters: 210 s; a desktop CPU reads
/// about four times faster than that).
pub(crate) fn synth_timeout(chars: usize) -> std::time::Duration {
    runner::SYNTH_TIMEOUT + std::time::Duration::from_millis(40 * chars.saturating_sub(1_000) as u64)
}

/// Silence between two pieces of one reply (the opening, then the rest): about a sentence's pause.
const PIECE_GAP_SEC: f64 = 0.4;

/// The sample rate and PCM data of a WAV the speech process wrote (`pauses::wav16`: 44-byte header, mono 16-bit).
fn wav_pcm(bytes: &[u8]) -> Result<(u32, &[u8]), String> {
    if bytes.len() < 44 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" || &bytes[36..40] != b"data" {
        return Err("the speech process wrote no WAV".into());
    }
    let rate = u32::from_le_bytes(bytes[24..28].try_into().unwrap_or_default());
    Ok((rate, &bytes[44..]))
}

/// The pieces' WAVs as one, [`PIECE_GAP_SEC`] of silence between two.
fn join_wavs(pieces: &[Vec<u8>]) -> Result<Vec<u8>, String> {
    let mut pcm = Vec::new();
    let mut rate = 0;
    for (n, bytes) in pieces.iter().enumerate() {
        let (r, data) = wav_pcm(bytes)?;
        // One reply is one model, so every piece has its rate; pieces of two rates would play at the wrong speed.
        if n > 0 && r != rate {
            return Err(format!("the pieces of one reply have different sample rates ({rate} and {r})"));
        }
        if n > 0 {
            pcm.resize(pcm.len() + (f64::from(r) * PIECE_GAP_SEC) as usize * 2, 0);
        }
        pcm.extend_from_slice(data);
        rate = r;
    }
    // The speech process's own header, sized for the joined samples.
    let mut out = crate::speech::tts::pauses::wav16(&[], rate);
    out[4..8].copy_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
    out[40..44].copy_from_slice(&(pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(&pcm);
    Ok(out)
}

/// One reply read aloud in one or more pieces, each streamed as it is read, then stored as one file. One model reads
/// every piece, so the pieces share a sample rate; it stays leased until the reading is finished or dropped.
pub(crate) struct Reading {
    home: PathBuf,
    model: &'static ModelSpec,
    _lease: lease::Lease,
    opts: AudioOptions,
    id: String,
    wavs: Vec<PathBuf>,
    rate: Option<u32>,
    duration_sec: f64,
    synth_ms: u64,
    on_chunk: Option<std::sync::Arc<std::sync::Mutex<runner::OnChunk>>>,
}

impl Reading {
    /// `Err` (and a log line) when the machine is too short of memory to read.
    pub(crate) async fn start(home: &Path, model: &'static ModelSpec, opts: AudioOptions, on_chunk: Option<runner::OnChunk>) -> Result<Self, String> {
        let needs = model.needs_mb;
        let too_low = opts.memory_low.unwrap_or(crate::speech::tts::memory_too_low);
        if !opts.skip_memory_check && tokio::task::spawn_blocking(move || too_low(needs)).await.unwrap_or(false) {
            plog!(Warn, "voice-reply", "", "voice reply skipped: the machine is out of memory");
            return Err("the machine is out of memory".into());
        }
        std::fs::create_dir_all(catalog::tmp_dir(home)).map_err(|e| e.to_string())?;
        Ok(Reading {
            home: home.to_owned(),
            model,
            _lease: lease::take(model.components),
            opts,
            id: uuid::Uuid::new_v4().simple().to_string()[..8].to_owned(),
            wavs: Vec::new(),
            rate: None,
            duration_sec: 0.0,
            synth_ms: 0,
            on_chunk: on_chunk.map(|f| std::sync::Arc::new(std::sync::Mutex::new(f))),
        })
    }

    /// Reads one piece; a piece after the first is streamed after a short silence, sent with its first sound (review
    /// n1: sent before, the pause played while the piece was still being made and the wait came after it).
    pub(crate) async fn read(&mut self, input: &SynthInput<'_>) -> Result<(), String> {
        let mut pause = self.rate.map(|rate| vec![0u8; (f64::from(rate) * PIECE_GAP_SEC) as usize * 2]);
        let wav = catalog::tmp_dir(&self.home).join(format!("{}-{}.wav", self.id, self.wavs.len()));
        let home = self.home.clone();
        let req = synth::Request::for_model(
            self.model,
            &|id| catalog::component_dir(&home, id),
            synth::Reading { text: input.text, lang: input.lang, sid: input.sid as u32, speed: input.speed as f32, steps: input.steps, out_path: wav.clone(), stream: self.on_chunk.is_some() },
        );
        let on_chunk: Option<runner::OnChunk> = self.on_chunk.clone().map(|f| {
            Box::new(move |pcm: Vec<u8>, rate: u32| {
                let mut send = f.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(pause) = pause.take() {
                    send(pause, rate);
                }
                send(pcm, rate)
            }) as runner::OnChunk
        });
        self.wavs.push(wav.clone());
        let timeout = Some(synth_timeout(input.text.chars().count()) * self.model.timeout_factor);
        // Asked again right before each piece's process: memory can run short between two pieces.
        let memory = (!self.opts.skip_memory_check).then(|| runner::MemoryGate::of(self.model, self.opts.memory_low));
        match runner::run(&req, runner::RunOptions { command: self.opts.synth_command.clone(), on_chunk, timeout, memory_max_mb: runner::memory_max_mb(self.model), memory }).await {
            synth::Response::Done { duration_sec, synth_ms, .. } => {
                if self.duration_sec > 0.0 {
                    self.duration_sec += PIECE_GAP_SEC;
                }
                self.duration_sec += duration_sec;
                self.synth_ms += synth_ms;
                if self.rate.is_none() {
                    self.rate = std::fs::read(&wav).ok().and_then(|b| wav_pcm(&b).ok().map(|(r, _)| r));
                }
                Ok(())
            }
            synth::Response::Failed { error, .. } => {
                // The pieces read before this one stay; this one leaves nothing.
                self.wavs.pop();
                let _ = std::fs::remove_file(&wav);
                plog!(Warn, "voice-reply", "", "voice reply not read: {error}");
                Err(error)
            }
        }
    }

    /// The pieces as one file in `uploads/`: Ogg/Opus where ffmpeg exists, else the WAV.
    pub(crate) async fn finish(mut self) -> Result<Audio, String> {
        let wavs = std::mem::take(&mut self.wavs);
        let result = self.store(&wavs).await;
        for w in &wavs {
            let _ = std::fs::remove_file(w);
        }
        result
    }

    async fn store(&self, wavs: &[PathBuf]) -> Result<Audio, String> {
        let wav = match wavs {
            [] => return Err("nothing was read".into()),
            [one] => one.clone(),
            many => {
                let joined = catalog::tmp_dir(&self.home).join(format!("{}.wav", self.id));
                let pieces = many.iter().map(std::fs::read).collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
                std::fs::write(&joined, join_wavs(&pieces)?).map_err(|e| e.to_string())?;
                joined
            }
        };
        let result = async {
            let uploads = crate::assistant::telegram::documents::uploads_dir(&self.home);
            std::fs::create_dir_all(&uploads).map_err(|e| e.to_string())?;
            let ffmpeg = match self.opts.ffmpeg.clone() {
                Some(f) => f,
                None => crate::media_h264::find_ffmpeg_binary("ffmpeg"),
            };
            let ogg = uploads.join(format!("{}-voice-reply.ogg", self.id));
            if let Some(ffmpeg) = ffmpeg {
                if to_ogg_opus(&ffmpeg, &wav, &ogg).await {
                    return Ok(Audio { path: ogg, mime: "audio/ogg", duration_sec: self.duration_sec, synth_ms: self.synth_ms });
                }
            }
            let kept = uploads.join(format!("{}-voice-reply.wav", self.id));
            std::fs::rename(&wav, &kept).or_else(|_| std::fs::copy(&wav, &kept).map(|_| ())).map_err(|e| e.to_string())?;
            Ok(Audio { path: kept, mime: "audio/wav", duration_sec: self.duration_sec, synth_ms: self.synth_ms })
        }
        .await;
        if wavs.len() > 1 {
            let _ = std::fs::remove_file(&wav);
        }
        result
    }
}

impl Drop for Reading {
    /// A reading given up half way leaves no WAV behind.
    fn drop(&mut self) {
        for w in &self.wavs {
            let _ = std::fs::remove_file(w);
        }
    }
}

/// Reads `input` aloud with the installed model and stores the result in `uploads/`. `Err` (and a log line) when it
/// cannot: low memory, the speech process failed.
/// `on_chunk` gets each piece as soon as it is read (16-bit PCM): the reply starts playing before it is all made.
pub(crate) async fn synthesize(home: &Path, model: &'static ModelSpec, input: &SynthInput<'_>, opts: AudioOptions, on_chunk: Option<runner::OnChunk>) -> Result<Audio, String> {
    let mut reading = Reading::start(home, model, opts, on_chunk).await?;
    reading.read(input).await?;
    reading.finish().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    /// A speech process that writes a WAV-looking file where it was asked to and answers, like the real one.
    #[cfg(unix)]
    fn fake_synth(dir: &Path, answer: &str) -> Vec<OsString> {
        let script = dir.join(format!("synth-{}.sh", answer.len()));
        crate::test_fakes::write_fake(
            &script,
            &format!("#!/bin/sh\nreq=$(cat)\nout=$(printf '%s' \"$req\" | sed -n 's/.*\"outPath\":\"\\([^\"]*\\)\".*/\\1/p')\nprintf 'RIFF' > \"$out\"\necho '{answer}'\n"),
        );
        vec![script.into_os_string()]
    }

    fn input() -> SynthInput<'static> {
        SynthInput { text: "Hello.", lang: "en", sid: 3, speed: 1.0, steps: 5 }
    }

    #[test]
    fn two_pieces_become_one_wav_with_a_pause_between() {
        use crate::speech::tts::pauses::wav16;
        let joined = join_wavs(&[wav16(&[0.5; 10], 1000), wav16(&[-0.5; 6], 1000)]).unwrap();
        let (rate, pcm) = wav_pcm(&joined).unwrap();
        assert_eq!(rate, 1000);
        assert_eq!(pcm.len(), (10 + 400 + 6) * 2, "both pieces and 0.4 s of silence");
        assert_eq!(u32::from_le_bytes(joined[4..8].try_into().unwrap()) as usize, joined.len() - 8);
        assert!(pcm[20..820].iter().all(|b| *b == 0));
        assert!(join_wavs(&[b"RIFF".to_vec()]).is_err(), "no WAV, no file");
        assert_eq!(join_wavs(&[wav16(&[0.5; 4], 44_100), wav16(&[0.5; 4], 48_000)]), Err("the pieces of one reply have different sample rates (44100 and 48000)".into()));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_reply_read_in_two_pieces_is_one_file_and_a_failed_second_piece_keeps_the_first() {
        let _serial = runner::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let (piece, fail_next) = (dir.path().join("piece.wav"), dir.path().join("fail-next"));
        std::fs::write(&piece, crate::speech::tts::pauses::wav16(&[0.5; 100], 1000)).unwrap();
        // A speech process that copies a real WAV where it was asked to, and fails once when `fail-next` exists.
        let script = dir.path().join("synth-copy.sh");
        crate::test_fakes::write_fake(
            &script,
            &format!(
                "#!/bin/sh\nreq=$(cat)\nif [ -e '{f}' ]; then rm '{f}'; echo '{{\"ok\":false,\"error\":\"died\"}}'; exit 0; fi\n\
                 out=$(printf '%s' \"$req\" | sed -n 's/.*\"outPath\":\"\\([^\"]*\\)\".*/\\1/p')\ncp '{p}' \"$out\"\n\
                 echo '{{\"ok\":true,\"durationSec\":1,\"sampleRate\":1000,\"loadMs\":1,\"synthMs\":2}}'\n",
                f = fail_next.display(),
                p = piece.display()
            ),
        );
        let opts = || AudioOptions { synth_command: Some(vec![script.clone().into_os_string()]), ffmpeg: Some(None), skip_memory_check: true, memory_low: None };
        let pcm_len = |audio: &Audio| wav_pcm(&std::fs::read(&audio.path).unwrap()).unwrap().1.len();

        let mut reading = Reading::start(&home, &catalog::SUPERTONIC, opts(), None).await.unwrap();
        reading.read(&input()).await.unwrap();
        reading.read(&input()).await.unwrap();
        let both = reading.finish().await.unwrap();
        assert!((both.duration_sec - 2.4).abs() < 1e-9 && both.synth_ms == 4, "{} s, {} ms", both.duration_sec, both.synth_ms);
        assert_eq!(pcm_len(&both), (100 + 400 + 100) * 2, "both pieces and the pause, in one file");
        assert!(std::fs::read_dir(catalog::tmp_dir(&home)).unwrap().next().is_none(), "no WAV is left in tmp");

        let mut reading = Reading::start(&home, &catalog::SUPERTONIC, opts(), None).await.unwrap();
        reading.read(&input()).await.unwrap();
        std::fs::write(&fail_next, "").unwrap();
        assert_eq!(reading.read(&input()).await, Err("died".into()));
        let opening = reading.finish().await.unwrap();
        assert_eq!((opening.duration_sec, pcm_len(&opening)), (1.0, 100 * 2), "the piece already heard is the reply");
        assert!(std::fs::read_dir(catalog::tmp_dir(&home)).unwrap().next().is_none(), "no WAV is left in tmp");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn memory_that_runs_short_between_two_pieces_starts_no_process_and_keeps_the_first() {
        use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering::SeqCst};
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        static NEEDS: AtomicI64 = AtomicI64::new(0);
        // Enough is free for the reading's own check and the first piece's process, then no longer.
        fn short_after_the_first_piece(needs: i64) -> bool {
            NEEDS.store(needs, SeqCst);
            ASKED.fetch_add(1, SeqCst) >= 2
        }
        let _serial = runner::TEST_SERIAL.lock().await;
        ASKED.store(0, SeqCst);
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let (piece, runs) = (dir.path().join("piece.wav"), dir.path().join("runs"));
        std::fs::write(&piece, crate::speech::tts::pauses::wav16(&[0.5; 100], 1000)).unwrap();
        let script = dir.path().join("synth-count.sh");
        crate::test_fakes::write_fake(
            &script,
            &format!(
                "#!/bin/sh\nreq=$(cat)\necho run >> '{r}'\n\
                 out=$(printf '%s' \"$req\" | sed -n 's/.*\"outPath\":\"\\([^\"]*\\)\".*/\\1/p')\ncp '{p}' \"$out\"\n\
                 echo '{{\"ok\":true,\"durationSec\":1,\"sampleRate\":1000,\"loadMs\":1,\"synthMs\":2}}'\n",
                r = runs.display(),
                p = piece.display()
            ),
        );
        let opts = AudioOptions { synth_command: Some(vec![script.into_os_string()]), ffmpeg: Some(None), skip_memory_check: false, memory_low: Some(short_after_the_first_piece) };
        let mut reading = Reading::start(&home, &catalog::VIENEU_TURBO, opts, None).await.unwrap();
        reading.read(&input()).await.unwrap();
        assert_eq!(reading.read(&input()).await, Err(runner::OUT_OF_MEMORY.into()));
        assert_eq!(std::fs::read_to_string(&runs).unwrap().lines().count(), 1, "no process for the second piece");
        assert_eq!((ASKED.load(SeqCst), NEEDS.load(SeqCst)), (3, catalog::VIENEU_TURBO.needs_mb), "the reading, then each piece right before its process");
        let opening = reading.finish().await.unwrap();
        assert_eq!((opening.duration_sec, wav_pcm(&std::fs::read(&opening.path).unwrap()).unwrap().1.len()), (1.0, 100 * 2), "the whole first piece is the reply");
        assert!(std::fs::read_dir(catalog::tmp_dir(&home)).unwrap().next().is_none(), "no WAV is left in tmp");
    }

    #[test]
    fn a_long_answer_gets_time_to_be_read_whole() {
        assert_eq!(synth_timeout(0), runner::SYNTH_TIMEOUT);
        assert_eq!(synth_timeout(1_000), runner::SYNTH_TIMEOUT);
        assert_eq!(synth_timeout(4_000), std::time::Duration::from_secs(210));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn without_ffmpeg_the_wav_is_kept_in_uploads_under_a_voice_name() {
        let _serial = runner::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let opts = AudioOptions {
            synth_command: Some(fake_synth(dir.path(), r#"{"ok":true,"durationSec":1.25,"sampleRate":44100,"loadMs":1,"synthMs":7}"#)),
            ffmpeg: Some(None),
            skip_memory_check: true,
            memory_low: None,
        };
        let audio = synthesize(&home, &catalog::SUPERTONIC, &input(), opts, None).await.unwrap();
        assert_eq!((audio.mime, audio.duration_sec, audio.synth_ms), ("audio/wav", 1.25, 7));
        assert!(audio.path.starts_with(crate::assistant::telegram::documents::uploads_dir(&home)));
        assert!(crate::assistant::card_actions::is_stored_voice_path(&audio.path.to_string_lossy()), "{}", audio.path.display());
        assert_eq!(std::fs::read(&audio.path).unwrap(), b"RIFF");
        assert!(std::fs::read_dir(catalog::tmp_dir(&home)).unwrap().next().is_none(), "no WAV is left in tmp");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn with_ffmpeg_it_becomes_an_ogg_voice_note_and_a_failed_reading_stores_nothing() {
        let _serial = runner::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        // An ffmpeg stand-in that writes its last argument.
        let ffmpeg = dir.path().join("ffmpeg.sh");
        crate::test_fakes::write_fake(&ffmpeg, "#!/bin/sh\nfor a; do last=$a; done\nprintf 'OggS' > \"$last\"\n");
        let opts = AudioOptions {
            synth_command: Some(fake_synth(dir.path(), r#"{"ok":true,"durationSec":2,"sampleRate":44100,"loadMs":1,"synthMs":3}"#)),
            ffmpeg: Some(Some(ffmpeg.to_string_lossy().into_owned())),
            skip_memory_check: true,
            memory_low: None,
        };
        let audio = synthesize(&home, &catalog::SUPERTONIC, &input(), opts, None).await.unwrap();
        assert_eq!(audio.mime, "audio/ogg");
        assert!(audio.path.to_string_lossy().ends_with("-voice-reply.ogg"));
        assert_eq!(std::fs::read(&audio.path).unwrap(), b"OggS");

        let failed = AudioOptions { synth_command: Some(fake_synth(dir.path(), r#"{"ok":false,"error":"no model"}"#)), ffmpeg: Some(None), skip_memory_check: true, memory_low: None };
        assert_eq!(synthesize(&home, &catalog::SUPERTONIC, &input(), failed, None).await, Err("no model".into()));
        let stored = std::fs::read_dir(crate::assistant::telegram::documents::uploads_dir(&home)).unwrap().count();
        assert_eq!(stored, 1, "only the first reply is stored");
    }

    #[test]
    fn the_voice_note_is_mono_48k_opus_for_speech() {
        assert_eq!(
            ogg_opus_args(Path::new("/t/a.wav"), Path::new("/u/b.ogg")).join(" "),
            "-hide_banner -loglevel error -nostdin -y -i /t/a.wav -vn -ac 1 -ar 48000 -c:a libopus -b:a 32k -application voip /u/b.ogg"
        );
    }
}
