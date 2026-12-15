//! A voice reply's audio, from text to a file in `uploads/` (TS `voice-reply-audio.ts`): the speech process writes a
//! WAV, and where ffmpeg exists it becomes Ogg/Opus (what Telegram's `sendVoice` shows as a voice note, ~110 KB per 30 s
//! instead of ~2.6 MB). Without ffmpeg the WAV is kept: PPM's player reads it, and Telegram is skipped.
//!
//! The file is named `<8 hex>-voice-reply.{ogg,wav}` directly inside `uploads/`, so it passes `is_stored_voice_path`
//! and plays through the same route and player as a voice message.
use crate::speech::tts::{catalog, runner, synth};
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
}

/// How long the speech process may take for `chars` characters: TS's 90 s, which covers its ~90-word summary, plus
/// 40 ms a character past the first 1,000, since the whole answer is read (4,000 characters: 210 s; a desktop CPU reads
/// about four times faster than that).
pub(crate) fn synth_timeout(chars: usize) -> std::time::Duration {
    runner::SYNTH_TIMEOUT + std::time::Duration::from_millis(40 * chars.saturating_sub(1_000) as u64)
}

/// Reads `input` aloud with the installed model and stores the result in `uploads/`. `Err` (and a log line) when it
/// cannot: low memory, the speech process failed.
/// `on_chunk` gets each piece as soon as it is read (16-bit PCM): the reply starts playing before it is all made.
pub(crate) async fn synthesize(home: &Path, input: &SynthInput<'_>, opts: AudioOptions, on_chunk: Option<runner::OnChunk>) -> Result<Audio, String> {
    if !opts.skip_memory_check && tokio::task::spawn_blocking(crate::speech::tts::memory_too_low).await.unwrap_or(false) {
        plog!(Warn, "voice-reply", "", "voice reply skipped: the machine is out of memory");
        return Err("the machine is out of memory".into());
    }
    let tmp = catalog::tmp_dir(home);
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let id = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
    let wav = tmp.join(format!("{id}.wav"));
    let req = synth::Request {
        lib_dir: catalog::lib_dir(home),
        model_dir: catalog::model_dir(home),
        text: input.text.to_owned(),
        lang: input.lang.to_owned(),
        sid: input.sid as i32,
        speed: input.speed as f32,
        steps: input.steps,
        num_threads: 4,
        out_path: wav.clone(),
        stream: on_chunk.is_some(),
        max_chunk_chars: None,
    };
    let result = async {
        let timeout = Some(synth_timeout(input.text.chars().count()));
        let res = runner::run(&req, runner::RunOptions { command: opts.synth_command.clone(), on_chunk, timeout, ..Default::default() }).await;
        let (duration_sec, synth_ms) = match res {
            synth::Response::Done { duration_sec, synth_ms, .. } => (duration_sec, synth_ms),
            synth::Response::Failed { error, .. } => {
                plog!(Warn, "voice-reply", "", "voice reply not read: {error}");
                return Err(error);
            }
        };
        let uploads = crate::assistant::telegram::documents::uploads_dir(home);
        std::fs::create_dir_all(&uploads).map_err(|e| e.to_string())?;
        let ffmpeg = match opts.ffmpeg.clone() {
            Some(f) => f,
            None => crate::media_h264::find_ffmpeg_binary("ffmpeg"),
        };
        let ogg = uploads.join(format!("{id}-voice-reply.ogg"));
        if let Some(ffmpeg) = ffmpeg {
            if to_ogg_opus(&ffmpeg, &wav, &ogg).await {
                return Ok(Audio { path: ogg, mime: "audio/ogg", duration_sec, synth_ms });
            }
        }
        let kept = uploads.join(format!("{id}-voice-reply.wav"));
        std::fs::rename(&wav, &kept).or_else(|_| std::fs::copy(&wav, &kept).map(|_| ())).map_err(|e| e.to_string())?;
        Ok(Audio { path: kept, mime: "audio/wav", duration_sec, synth_ms })
    }
    .await;
    let _ = std::fs::remove_file(&wav);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    /// A speech process that writes a WAV-looking file where it was asked to and answers, like the real one.
    fn fake_synth(dir: &Path, answer: &str) -> Vec<OsString> {
        let script = dir.join(format!("synth-{}.sh", answer.len()));
        crate::test_fake_script::write_fake_script(
            &script,
            &format!("#!/bin/sh\nreq=$(cat)\nout=$(printf '%s' \"$req\" | sed -n 's/.*\"outPath\":\"\\([^\"]*\\)\".*/\\1/p')\nprintf 'RIFF' > \"$out\"\necho '{answer}'\n"),
        );
        vec![script.into_os_string()]
    }

    fn input() -> SynthInput<'static> {
        SynthInput { text: "Hello.", lang: "en", sid: 3, speed: 1.0, steps: 5 }
    }

    #[test]
    fn a_long_answer_gets_time_to_be_read_whole() {
        assert_eq!(synth_timeout(0), runner::SYNTH_TIMEOUT);
        assert_eq!(synth_timeout(1_000), runner::SYNTH_TIMEOUT);
        assert_eq!(synth_timeout(4_000), std::time::Duration::from_secs(210));
    }

    #[tokio::test]
    async fn without_ffmpeg_the_wav_is_kept_in_uploads_under_a_voice_name() {
        let _serial = runner::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let opts = AudioOptions {
            synth_command: Some(fake_synth(dir.path(), r#"{"ok":true,"durationSec":1.25,"sampleRate":44100,"loadMs":1,"synthMs":7}"#)),
            ffmpeg: Some(None),
            skip_memory_check: true,
        };
        let audio = synthesize(&home, &input(), opts, None).await.unwrap();
        assert_eq!((audio.mime, audio.duration_sec, audio.synth_ms), ("audio/wav", 1.25, 7));
        assert!(audio.path.starts_with(crate::assistant::telegram::documents::uploads_dir(&home)));
        assert!(crate::assistant::card_actions::is_stored_voice_path(&audio.path.to_string_lossy()), "{}", audio.path.display());
        assert_eq!(std::fs::read(&audio.path).unwrap(), b"RIFF");
        assert!(std::fs::read_dir(catalog::tmp_dir(&home)).unwrap().next().is_none(), "no WAV is left in tmp");
    }

    #[tokio::test]
    async fn with_ffmpeg_it_becomes_an_ogg_voice_note_and_a_failed_reading_stores_nothing() {
        let _serial = runner::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        // An ffmpeg stand-in that writes its last argument.
        let ffmpeg = dir.path().join("ffmpeg.sh");
        crate::test_fake_script::write_fake_script(&ffmpeg, "#!/bin/sh\nfor a; do last=$a; done\nprintf 'OggS' > \"$last\"\n");
        let opts = AudioOptions {
            synth_command: Some(fake_synth(dir.path(), r#"{"ok":true,"durationSec":2,"sampleRate":44100,"loadMs":1,"synthMs":3}"#)),
            ffmpeg: Some(Some(ffmpeg.to_string_lossy().into_owned())),
            skip_memory_check: true,
        };
        let audio = synthesize(&home, &input(), opts, None).await.unwrap();
        assert_eq!(audio.mime, "audio/ogg");
        assert!(audio.path.to_string_lossy().ends_with("-voice-reply.ogg"));
        assert_eq!(std::fs::read(&audio.path).unwrap(), b"OggS");

        let failed = AudioOptions { synth_command: Some(fake_synth(dir.path(), r#"{"ok":false,"error":"no model"}"#)), ffmpeg: Some(None), skip_memory_check: true };
        assert_eq!(synthesize(&home, &input(), failed, None).await, Err("no model".into()));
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
