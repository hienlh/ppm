use super::*;
use axum::{
    body::Body,
    response::{IntoResponse, Response},
};
use std::{
    fs::File,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    process::Command,
    sync::{mpsc, oneshot},
};
type Job = oneshot::Sender<()>;
#[derive(Clone, Default)]
pub(crate) struct Players {
    jobs: Arc<Mutex<HashMap<u64, (Option<String>, Job)>>>,
    encoder: Arc<tokio::sync::Mutex<Option<String>>>,
    sequence: Arc<std::sync::atomic::AtomicU64>,
}
impl Players {
    fn stop(&self, id: &str) -> bool {
        let mut jobs = self.jobs.lock().unwrap();
        let key = jobs
            .iter()
            .find(|(_, (sid, _))| sid.as_deref() == Some(id))
            .map(|(k, _)| *k);
        key.and_then(|key| jobs.remove(&key))
            .map(|(_, cancel)| cancel.send(()).is_ok())
            .unwrap_or(false)
    }
    async fn encoder(&self) -> Option<String> {
        let mut cache = self.encoder.lock().await;
        if cache.is_some() {
            return cache.clone();
        }
        for encoder in ["h264_nvenc", "h264_qsv", "h264_vaapi", "libx264"] {
            let mut cmd = command("ffmpeg");
            cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
            if !device(&mut cmd, encoder) {
                continue;
            }
            cmd.args([
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=256x256:r=30:d=0.2",
                "-frames:v",
                "3",
            ]);
            if encoder == "h264_vaapi" {
                cmd.args(["-vf", "format=nv12,hwupload"]);
            } else {
                cmd.args(["-pix_fmt", "yuv420p"]);
            }
            cmd.args(["-c:v", encoder, "-f", "null", "-"]);
            if tokio::time::timeout(Duration::from_secs(10), cmd.status())
                .await
                .is_ok_and(|r| r.is_ok_and(|s| s.success()))
            {
                *cache = Some(encoder.to_owned());
                break;
            }
        }
        cache.clone()
    }
}
fn device(cmd: &mut Command, encoder: &str) -> bool {
    if encoder != "h264_vaapi" {
        return true;
    }
    let node = std::fs::read_dir("/dev/dri").ok().and_then(|d| {
        d.flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("renderD"))
            .map(|e| e.path())
            .min()
    });
    if let Some(node) = node {
        cmd.arg("-vaapi_device").arg(node);
        true
    } else {
        false
    }
}
fn command(name: &str) -> Command {
    let mut c = Command::new(name);
    c.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    c
}
async fn open(s: Server, project: Option<String>, q: &Params) -> Result<File, Failure> {
    let input = q
        .get("path")
        .filter(|s| !s.is_empty())
        .cloned()
        .ok_or_else(|| {
            bad(if project.is_some() {
                "Missing query parameter: path"
            } else {
                "path is required"
            })
        })?;
    let result = if let Some(name) = project {
        in_project(s, name, input.clone(), move |root, _| root.file(&input)).await
    } else {
        system::with_path(s, input, |root, p| root.file(&p.to_string_lossy())).await
    };
    result.map_err(|e| {
        if e.0 == StatusCode::NOT_FOUND {
            Failure(e.0, "File not found".into())
        } else {
            e
        }
    })
}
async fn probe(s: Server, project: Option<String>, q: Params) -> Reply {
    let file = open(s.clone(), project, &q).await?;
    let encoder = s.players.encoder().await;
    let mut cmd = command("ffprobe");
    cmd.args([
        "-v",
        "error",
        "-of",
        "json",
        "-show_entries",
        "format=format_name,duration:stream=codec_type,codec_name,width,height",
        "-protocol_whitelist",
        "fd",
        "-fd",
        "0",
        "-i",
        "fd:",
    ])
    .stdin(Stdio::from(file))
    .stdout(Stdio::piped());
    let out = tokio::time::timeout(Duration::from_secs(15), cmd.output())
        .await
        .ok()
        .and_then(Result::ok)
        .filter(|o| o.status.success())
        .and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok())
        .unwrap_or_default();
    let stream = |kind: &str| {
        let Some(v) = out["streams"].as_array().and_then(|ss| {
            ss.iter()
                .find(|s| s["codec_type"] == kind && s["codec_name"].is_string())
        }) else {
            return Value::Null;
        };
        let mut info = json!({"codec":v["codec_name"]});
        if kind == "video" {
            for key in ["width", "height"] {
                if let Some(n) = v.get(key) {
                    info[key] = n.clone();
                }
            }
        }
        info
    };
    let duration = out["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|n| n.is_finite() && *n > 0.);
    Ok(api::ok(
        json!({"transcodable":encoder.is_some(),"encoder":encoder,"duration":duration,"container":out["format"]["format_name"],"video":stream("video"),"audio":stream("audio")}),
    ))
}
fn sid(q: &Params) -> Option<&str> {
    q.get("sid").map(String::as_str).filter(|s| {
        !s.is_empty()
            && s.len() <= 64
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    })
}
async fn stop(State(s): State<Server>, Query(q): Query<Params>) -> Reply {
    Ok(api::ok(
        json!({"stopped":s.players.stop(sid(&q).ok_or_else(||bad("sid is required"))?)}),
    ))
}
async fn transcode(s: Server, project: Option<String>, q: Params) -> Result<Response, Failure> {
    let file = open(s.clone(), project, &q).await?;
    let players = s.players;
    let encoder = players.encoder().await.ok_or_else(|| {
        Failure(
            StatusCode::NOT_IMPLEMENTED,
            "ffmpeg is not installed or has no working H.264 encoder".into(),
        )
    })?;
    let session = sid(&q);
    if let Some(id) = session {
        players.stop(id);
    }
    let mut cmd = command("ffmpeg");
    cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
    device(&mut cmd, &encoder);
    if let Some(t) = q
        .get("start")
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.)
    {
        cmd.arg("-ss").arg(format!("{t:.3}"));
    }
    cmd.args([
        "-protocol_whitelist",
        "fd",
        "-fd",
        "0",
        "-i",
        "fd:",
        "-map",
        "0:v:0",
        "-map",
        "0:a:0?",
        "-vf",
    ]);
    if encoder == "h264_vaapi" {
        cmd.arg("scale='min(1920,iw)':-2,format=nv12,hwupload");
    } else {
        cmd.args(["scale='min(1920,iw)':-2", "-pix_fmt", "yuv420p"]);
    }
    cmd.args(["-c:v", &encoder]);
    let smooth = q.get("quality").is_some_and(|s| s == "smooth");
    if encoder == "libx264" {
        cmd.args(["-preset", "veryfast"]);
        if !smooth {
            cmd.args(["-crf", "23", "-maxrate", "8M", "-bufsize", "16M"]);
        }
    }
    if smooth {
        cmd.args(["-b:v", "4000k", "-maxrate", "5000k", "-bufsize", "8000k"]);
    }
    cmd.args([
        "-g",
        "60",
        "-c:a",
        "aac",
        "-b:a",
        "128k",
        "-ac",
        "2",
        "-movflags",
        "frag_keyframe+empty_moov+default_base_moof",
        "-f",
        "mp4",
        "pipe:1",
    ])
    .stdin(Stdio::from(file))
    .stdout(Stdio::piped());
    let key = players
        .sequence
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (cancel, mut cancelled) = oneshot::channel();
    let mut child = {
        let mut jobs = players.jobs.lock().unwrap();
        if jobs.len() >= 4 {
            return Err(Failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "Too many concurrent transcodes (max 4)".into(),
            ));
        }
        let child = cmd.spawn().map_err(|e| bad(e.to_string()))?;
        jobs.insert(key, (session.map(str::to_owned), cancel));
        child
    };
    let mut pipe = child.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel(4);
    tokio::spawn(async move {
        let pump = async {
            let mut buf = [0u8; 32768];
            loop {
                match pipe.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if sender
                            .send(Ok::<_, std::io::Error>(axum::body::Bytes::copy_from_slice(
                                &buf[..n],
                            )))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }
        };
        tokio::select! {_=pump=>{},_=&mut cancelled=>{},_=sender.closed()=>{}}
        let _ = child.kill().await;
        players.jobs.lock().unwrap().remove(&key);
    });
    let body = Body::from_stream(futures_util::stream::unfold(receiver, |mut r| async move {
        r.recv().await.map(|b| (b, r))
    }));
    Ok((
        [
            ("content-type", "video/mp4"),
            ("cache-control", "no-store"),
            ("x-ppm-encoder", &encoder),
        ],
        body,
    )
        .into_response())
}
pub(super) fn routes() -> Router<Server> {
    Router::new()
        .route(
            "/api/fs/probe",
            get(|State(s): State<Server>, Query(q): Query<Params>| probe(s, None, q)),
        )
        .route(
            "/api/project/{name}/files/probe",
            get(
                |State(s): State<Server>, Path(p): Path<String>, Query(q): Query<Params>| {
                    probe(s, Some(p), q)
                },
            ),
        )
        .route(
            "/api/fs/transcode",
            get(|State(s): State<Server>, Query(q): Query<Params>| transcode(s, None, q))
                .delete(stop),
        )
        .route(
            "/api/project/{name}/files/transcode",
            get(
                |State(s): State<Server>, Path(p): Path<String>, Query(q): Query<Params>| {
                    transcode(s, Some(p), q)
                },
            )
            .delete(stop),
        )
}
