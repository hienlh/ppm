use super::*;
use sha2::{Digest, Sha256};
use std::io::Read;

pub(super) async fn prepare(home: &Path, source: &Path, ffmpeg: &str, ffprobe: &str, audio: bool, cap: usize) -> io::Result<Vec<Value>> {
    let cache = home.join("chat-media");
    std::fs::create_dir_all(&cache)?;
    // Snapshot before probing: neither decoder follows a swapped upload path.
    let stage = tempfile::tempdir_in(&cache)?;
    let snapshot = stage.path().join("source");
    let mut original = std::fs::File::open(source)?;
    let mut copy = std::fs::File::create(&snapshot)?;
    let copied = io::copy(&mut original.by_ref().take(MAX_BYTES + 1), &mut copy)?;
    drop(original);
    if copied > MAX_BYTES { return Err(io::Error::other("Media attachment exceeds 128 MiB")); }
    drop(copy);
    let mut hash = Sha256::new();
    let mut reader = std::fs::File::open(&snapshot)?;
    let mut buf = [0u8;65536];
    loop { let n = reader.read(&mut buf)?; if n == 0 {break;} hash.update(&buf[..n]); }
    drop(reader);
    let dir = cache.join(format!("{:x}-{}-{}", hash.finalize(), cap.clamp(1,120), audio));
    let mut probe = command(ffprobe, &snapshot);
    probe.args(["-of","json","-show_entries","format=format_name,duration:stream=codec_type"]);
    let data: Value = serde_json::from_slice(&run(probe).await?).map_err(io::Error::other)?;
    let formats = data["format"]["format_name"].as_str().unwrap_or("");
    if !formats.split(',').any(|f| matches!(f,"mp3"|"wav"|"mov"|"mp4"|"m4a"|"matroska"|"webm"|"ogg")) {
        return Err(io::Error::other("Unsupported media container"));
    }
    let duration = data["format"]["duration"].as_str().and_then(|v|v.parse::<f64>().ok()).unwrap_or(0.0);
    if !duration.is_finite() || duration <= 0.0 || duration > MAX_SECONDS {
        return Err(io::Error::other("Audio/video must be between 0 and 600 seconds"));
    }
    let has = |kind:&str| data["streams"].as_array().is_some_and(|v|v.iter().any(|x|x["codec_type"]==kind));
    let video = has("video");
    let has_audio = has("audio");
    if !video && (!has_audio || !audio) {
        return Err(io::Error::other("This model/CLI cannot listen to audio. Choose an audio-capable model and Codex 0.177.4 or later."));
    }
    let times = if video {sample_times(duration,cap)} else {vec![]};
    if !dir.join("complete").is_file() {
        if has_audio && audio {
            let mut cmd = command(ffmpeg,&snapshot);
            cmd.args(["-vn","-ac","1","-ar","24000","-t","600","-f","wav"]).arg(stage.path().join("audio.wav"));
            run(cmd).await?;
        }
        for (index,at) in times.iter().enumerate() {
            let mut cmd = Command::new(ffmpeg);
            cmd.args(["-v","error","-threads","1","-ss"]).arg(format!("{at:.3}"))
                .args(["-protocol_whitelist","file,pipe","-i"]).arg(&snapshot)
                .args(["-frames:v","1","-an","-vf","scale=1280:1280:force_original_aspect_ratio=decrease","-q:v","3","-threads","1","-filter_threads","1"])
                .arg(stage.path().join(format!("frame-{index}.jpg")));
            run(cmd).await?;
        }
        std::fs::remove_file(&snapshot)?;
        std::fs::write(stage.path().join("complete"), b"1")?;
        if !dir.exists() {std::fs::rename(stage.path(), &dir)?;}
        if !dir.join("complete").is_file() {return Err(io::Error::other("Incomplete media cache; remove it and retry"));}
    }
    let name = source.file_name().unwrap_or_default().to_string_lossy();
    let mut notice = format!("[Media attachment: {name}; duration {duration:.3}s. ");
    if video {notice.push_str(&format!("Sampled {} frames (cap {}); this is sampled video coverage, not every frame. ",times.len(),cap));}
    notice.push_str(if has_audio && audio {"Native audio included.]"} else if has_audio {"Frames only: this model/CLI does not support audio; the soundtrack was NOT included.]"} else {"No audio track in this file.]"});
    let mut items = vec![text(notice)];
    if has_audio && audio {items.push(json!({"type":"localAudio","path":dir.join("audio.wav")}));}
    for (index, at) in times.iter().enumerate() {
        items.push(text(format!("Video frame at {at:.3}s:")));
        items.push(json!({"type":"localImage","path":dir.join(format!("frame-{index}.jpg"))}));
    }
    Ok(items)
}
