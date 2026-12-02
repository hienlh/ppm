use super::{regular, Metadata};
use std::{
    collections::HashSet,
    fs::File,
    io::Write,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::Duration,
};
use tokio::process::Command;

static RUNNING: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);
static ENCODER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(super) fn state(dir: &Path, meta: &Metadata) -> &'static str {
    if meta.kind != "video" {
        return "none";
    }
    if regular(dir.join(format!("{}.smooth.mp4", meta.id))).is_some() {
        return "ready";
    }
    if regular(dir.join(format!("{}.smooth.json", meta.id)))
        .and_then(|f| {
            serde_json::from_reader::<_, serde_json::Value>(std::io::Read::take(f, 16384)).ok()
        })
        .is_some_and(|v| v.is_object())
    {
        return "none";
    }
    "pending"
}

pub(super) fn start(dir: PathBuf, id: String, input: File) {
    let target = dir.join(format!("{id}.smooth.mp4"));
    if !RUNNING.lock().unwrap().insert(target.clone()) {
        return;
    }
    tokio::spawn(async move {
        let _permit = ENCODER.lock().await;
        if let Err((state, why)) = encode(&dir, &target, &input).await {
            if regular(dir.join(format!("{id}.bin"))).is_some() {
                if let Ok(mut temp) = tempfile::NamedTempFile::new_in(&dir) {
                    if write!(temp, "{}", serde_json::json!({"state":state,"why":why})).is_ok() {
                        let _ = temp.persist(dir.join(format!("{id}.smooth.json")));
                    }
                }
            }
        }
        RUNNING.lock().unwrap().remove(&target);
    });
}

async fn encode(dir: &Path, target: &Path, input: &File) -> Result<(), (&'static str, String)> {
    let fail = |s: &str| ("failed", s.to_owned());
    #[cfg(target_os = "linux")]
    let input_path = {
        use std::os::fd::AsRawFd;
        format!("/proc/{}/fd/{}", std::process::id(), input.as_raw_fd())
    };
    #[cfg(not(target_os = "linux"))]
    let input_path = crate::platform::fd_real_path(input)
        .map_err(|e| fail(&e.to_string()))?
        .to_string_lossy()
        .into_owned();
    let cmd = || {
        let mut c = Command::new("ffmpeg");
        c.kill_on_drop(true).args([
            "-hide_banner",
            "-nostdin",
            "-protocol_whitelist",
            "file,pipe",
            "-format_whitelist",
            "mov,matroska,webm",
        ]);
        c
    };
    let probe = tokio::time::timeout(
        Duration::from_secs(30),
        cmd().args(["-i", &input_path]).output(),
    )
    .await
    .map_err(|_| fail("probe timed out"))?
    .map_err(|_| fail("ffmpeg is not installed on the PPM host"))?;
    let banner = String::from_utf8_lossy(&probe.stderr);
    let seconds = regex::Regex::new(r"Duration:\s*(\d+):(\d{2}):(\d{2}(?:\.\d+)?)")
        .unwrap()
        .captures(&banner)
        .and_then(|c| {
            Some(
                c[1].parse::<f64>().ok()? * 3600.
                    + c[2].parse::<f64>().ok()? * 60.
                    + c[3].parse::<f64>().ok()?,
            )
        })
        .filter(|v| v.is_finite() && *v > 0.)
        .ok_or_else(|| fail("ffmpeg could not read the video's length"))?;
    if input.metadata().map_err(|e| fail(&e.to_string()))?.len() as f64 * 8. / seconds / 1000.
        <= 5500.
    {
        return Err((
            "skipped",
            "the original is already light enough to play smoothly".into(),
        ));
    }
    let work = tempfile::tempdir_in(dir).map_err(|e| fail(&e.to_string()))?;
    let part = work.path().join("smooth.mp4");
    for pass in ["1", "2"] {
        let mut c = cmd();
        c.args([
            "-loglevel",
            "error",
            "-y",
            "-i",
            &input_path,
            "-c:v",
            "libx264",
            "-preset",
            "medium",
            "-pix_fmt",
            "yuv420p",
            "-b:v",
            "4000k",
            "-maxrate",
            "6000k",
            "-bufsize",
            "8000k",
            "-passlogfile",
        ])
        .arg(work.path().join("pass"))
        .args(["-threads", "4", "-pass", pass]);
        if pass == "1" {
            c.args(["-an", "-f", "null", "-"]);
        } else {
            if banner
                .lines()
                .any(|l| l.contains("Stream #") && l.contains(": Audio:"))
            {
                c.args(["-c:a", "aac", "-b:a", "128k"]);
            } else {
                c.arg("-an");
            }
            c.args(["-movflags", "+faststart"]).arg(&part);
        }
        let status = tokio::time::timeout(
            Duration::from_secs_f64((seconds * 4.).clamp(600., 3600.)),
            c.stderr(std::process::Stdio::null()).status(),
        )
        .await
        .map_err(|_| fail("encoding timed out"))?
        .map_err(|e| fail(&e.to_string()))?;
        if !status.success() {
            return Err(fail("ffmpeg could not encode the video"));
        }
    }
    std::fs::rename(part, target).map_err(|e| fail(&e.to_string()))
}
