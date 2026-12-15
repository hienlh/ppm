//! Native audio and sampled video, from durable PPM uploads only.
use serde_json::{json, Value};
use std::{io, path::{Path, PathBuf}, process::Stdio, time::Duration};
use tokio::process::Command;
mod process;
#[cfg(test)] mod tests;

pub(crate) const MAX_BYTES: u64 = 128 * 1024 * 1024;
pub(crate) const MAX_SECONDS: f64 = 600.0;
static CONVERT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) fn is_media(path: &Path) -> bool {
    matches!(path.extension().and_then(|x| x.to_str()).unwrap_or("").to_ascii_lowercase().as_str(),
        "mp3" | "wav" | "m4a" | "ogg" | "mp4" | "mov" | "webm")
}

pub(crate) fn model_audio(catalog: &Value, model: &str) -> bool {
    catalog["data"].as_array().into_iter().flatten().find(|row| {
        if model.is_empty() { row["isDefault"] == true } else { row["model"] == model || row["id"] == model }
    }).is_some_and(|row| row["inputModalities"].as_array().is_some_and(|m| m.iter().any(|x| x == "audio")))
}

pub(crate) fn sample_times(duration: f64, cap: usize) -> Vec<f64> {
    let n = (duration.ceil() as usize).min(cap.clamp(1,120)).max(1);
    if n == 1 { return vec![0.0]; }
    if duration.ceil() as usize <= cap { return (0..n).map(|i| i as f64).collect(); }
    (0..n).map(|i| i as f64 * (duration - 0.05).max(0.0) / (n-1) as f64).collect()
}

/// Only a direct child of uploads can be attached. Canonical checks reject aliases and symlinks.
pub(crate) fn source(home: &Path, path: &str) -> io::Result<PathBuf> {
    let requested = Path::new(path);
    let uploads = std::fs::canonicalize(home.join("uploads"))?;
    let meta = std::fs::symlink_metadata(requested)?;
    let file = std::fs::canonicalize(requested)?;
    if meta.file_type().is_symlink() || !meta.is_file() || file.parent() != Some(uploads.as_path())
        || meta.len() > MAX_BYTES || meta.len() == 0 || !is_media(&file) {
        return Err(io::Error::other("Attach a supported audio/video file uploaded to this PPM (max 128 MiB)"));
    }
    Ok(file)
}

/// Called with the actual session's app-server catalog, never a different account's cache.
pub(crate) async fn inputs(home: &Path, paths: &Value, audio: bool, cap: usize) -> io::Result<Vec<Value>> {
    let Some(paths) = paths.as_array() else { return Ok(vec![]); };
    if paths.len() > 4 { return Err(io::Error::other("Attach at most four audio/video files per message")); }
    let _permit = CONVERT.lock().await;
    let caps = crate::media_h264::get_ffmpeg_capabilities().await;
    let ffmpeg = caps.ffmpeg.ok_or_else(|| io::Error::other("FFmpeg is needed for audio/video attachments"))?;
    let ffprobe = caps.ffprobe.ok_or_else(|| io::Error::other("FFprobe is needed for audio/video attachments"))?;
    let mut out = Vec::new();
    for path in paths {
        let file = source(home, path.as_str().ok_or_else(|| io::Error::other("Invalid media attachment"))?)?;
        out.extend(process::prepare(home, &file, &ffmpeg, &ffprobe, audio, cap).await?);
    }
    Ok(out)
}

async fn run(mut cmd: Command) -> io::Result<Vec<u8>> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(60), cmd.output()).await
        .map_err(|_| io::Error::other("Media processing exceeded 60 seconds"))??;
    if !output.status.success() { return Err(io::Error::other("Could not decode the audio/video attachment")); }
    Ok(output.stdout)
}

fn command(binary: &str, file: &Path) -> Command {
    let mut cmd = Command::new(binary);
    cmd.args(["-v","error","-threads","1","-protocol_whitelist","file,pipe",
        "-format_whitelist","mov,mp3,wav,ogg,matroska,webm","-i"]).arg(file);
    cmd
}

fn text(s: String) -> Value { json!({"type":"text","text":s,"text_elements":[]}) }
