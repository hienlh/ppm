//! A voice reply's audio, from text to a file in `uploads/` (TS `voice-reply/voice-reply-audio.ts`): the speech process
//! writes a WAV, and where ffmpeg exists it becomes Ogg/Opus (what Telegram's `sendVoice` shows as a voice note, ~110 KB
//! per 30 s instead of ~2.6 MB). Without ffmpeg the WAV is kept: PPM's player reads it, and Telegram is skipped. The file
//! is `<8 hex>-voice-reply.{ogg,wav}` directly inside `uploads/`, so it plays through the route a voice message does.
use super::{paths, reply_settings, runner};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

const CONVERT_TIMEOUT: Duration = Duration::from_secs(30);
/// ONNX Runtime and the model take ~450 MB while a reply is read.
pub const SYNTH_NEEDS_MB: i64 = 600;

pub fn ffmpeg() -> Option<String> {
    crate::media_h264::find_ffmpeg_binary("ffmpeg")
}

/// ffmpeg's arguments for a mono 48 kHz Opus voice note at 32 kbit/s, tuned for speech.
pub fn ogg_opus_args(input: &Path, output: &Path) -> Vec<std::ffi::OsString> {
    let mut a: Vec<std::ffi::OsString> = ["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i"].iter().map(Into::into).collect();
    a.push(input.into());
    a.extend(["-vn", "-ac", "1", "-ar", "48000", "-c:a", "libopus", "-b:a", "32k", "-application", "voip"].iter().map(Into::into));
    a.push(output.into());
    a
}

async fn to_ogg_opus(wav: &Path, ogg: &Path) -> bool {
    let Some(ff) = ffmpeg() else { return false };
    let mut cmd = tokio::process::Command::new(ff);
    cmd.args(ogg_opus_args(wav, ogg)).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000);
    }
    match tokio::time::timeout(CONVERT_TIMEOUT, cmd.output()).await {
        Ok(Ok(out)) if out.status.success() => true,
        Ok(Ok(out)) => {
            let err = String::from_utf8_lossy(&out.stderr);
            log_warn!("voice-reply", "ffmpeg could not make the voice note: {}", err.trim().lines().last().unwrap_or("failed"));
            let _ = std::fs::remove_file(ogg);
            false
        }
        _ => {
            let _ = std::fs::remove_file(ogg);
            false
        }
    }
}

/// The machine is out of memory now, or too short for the ~600 MB a reply takes (`memoryTooLow`).
pub fn memory_too_low() -> bool {
    crate::metrics::read_system_commit().is_some_and(|c| crate::metrics::commit_exhausted(Some(&c)) || c.free_mb < SYNTH_NEEDS_MB)
}

pub struct ReplyAudio {
    pub path: PathBuf,
    /// The Ogg/Opus voice note Telegram can show; false when only a WAV could be made.
    pub ogg: bool,
    pub duration_sec: f64,
    pub synth_ms: u64,
}

pub struct SynthInput {
    pub text: String,
    pub lang: String,
    pub sid: i64,
    pub speed: f64,
    pub steps: u32,
}

/// Reads `input` aloud with the installed model and stores the result in `uploads/`. `None` (and a log line) when it
/// cannot: low memory, or the speech process failed.
pub async fn synthesize(home: &Path, input: SynthInput, on_chunk: Option<runner::OnChunk>) -> Option<ReplyAudio> {
    if memory_too_low() {
        log_warn!("voice-reply", "voice reply skipped: the machine is out of memory");
        return None;
    }
    let tmp = paths::tmp_dir(home);
    std::fs::create_dir_all(&tmp).ok()?;
    let id: String = uuid::Uuid::new_v4().simple().to_string().chars().take(8).collect();
    let wav = tmp.join(format!("{id}.wav"));
    let res = runner::run(
        runner::SynthRequest {
            lib_dir: paths::lib_dir(home), model_dir: paths::model_dir(home), text: input.text, lang: input.lang,
            sid: input.sid, speed: input.speed, steps: input.steps, num_threads: 4, out_path: wav.clone(), stream: on_chunk.is_some(),
        },
        on_chunk,
    )
    .await;
    let done = match res {
        Ok(d) => d,
        Err(e) => {
            log_warn!("voice-reply", "voice reply not read: {e}");
            let _ = std::fs::remove_file(&wav);
            return None;
        }
    };
    let uploads = crate::assistant::telegram::documents::uploads_dir(home);
    std::fs::create_dir_all(&uploads).ok()?;
    let ogg = uploads.join(format!("{id}-voice-reply.ogg"));
    let out = if to_ogg_opus(&wav, &ogg).await {
        Some(ReplyAudio { path: ogg, ogg: true, duration_sec: done.duration_sec, synth_ms: done.synth_ms })
    } else {
        let kept = uploads.join(format!("{id}-voice-reply.wav"));
        std::fs::rename(&wav, &kept).ok().map(|_| ReplyAudio { path: kept, ogg: false, duration_sec: done.duration_sec, synth_ms: done.synth_ms })
    };
    let _ = std::fs::remove_file(&wav);
    out
}

/// The settings a reply is read with (voice, speed, steps), from the stored row.
pub fn input_for(text: String, lang: String, config: &Value) -> SynthInput {
    SynthInput {
        text,
        lang,
        sid: config["sid"].as_i64().unwrap_or(0),
        speed: config["speed"].as_f64().unwrap_or(1.0),
        steps: reply_settings::steps(config),
    }
}
