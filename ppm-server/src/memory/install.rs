use crate::{api, Server};
use axum::extract::State;
use serde_json::{json, Value};
use std::{
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    process::Command,
    sync::{watch, Mutex as AsyncMutex},
    task::JoinHandle,
};

const PACKAGE: &str = "@huggingface/transformers@4.3.2";
type Job = (watch::Sender<bool>, JoinHandle<()>);
#[derive(Clone, Default)]
pub struct Installer {
    job: Arc<AsyncMutex<Option<Job>>>,
    state: Arc<Mutex<Option<Value>>>,
}
pub(super) fn status(s: &Server) -> Value {
    s.memory_install.state.lock().unwrap().clone().unwrap_or_else(||
        json!({"state":if s.home.join("memory-embed/installed.json").is_file(){"ready"}else{"not-installed"}}))
}
fn report(s: &Server, status: Value) {
    *s.memory_install.state.lock().unwrap() = Some(status.clone());
    let _ = s
        .events
        .send(json!({"type":"memory:embed-install","status":status}).to_string());
}
fn progress(step: &str, bytes: u64) -> Value {
    json!({"state":"installing","step":step,"bytes":bytes,"totalBytes":650*1024*1024})
}
fn size(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                size(&entry.path())
            } else {
                std::fs::symlink_metadata(entry.path())
                    .map(|m| m.len())
                    .unwrap_or(0)
            }
        })
        .sum()
}
async fn step(
    s: &Server,
    dir: &Path,
    args: &[&str],
    name: &str,
    timeout: Duration,
) -> Result<(), String> {
    let mut child = Command::new(crate::install_parts::bun_program())
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut ticks = tokio::time::interval(Duration::from_secs(1));
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            result=child.wait()=>{let result=result.map_err(|e|e.to_string())?;return if result.success(){Ok(())}else{Err(format!("{name} failed: {result}"))}},
            _=&mut deadline=>{return Err(format!("{name} timed out"))},
            _=ticks.tick()=>{let path=dir.to_owned();let bytes=tokio::task::spawn_blocking(move||size(&path)).await.unwrap_or_default();report(s,progress(name,bytes));}
        }
    }
}
async fn work(s: &Server) -> Result<(), String> {
    let dir = s.home.join("memory-embed");
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| e.to_string())?;
    if tokio::fs::symlink_metadata(&dir)
        .await
        .map_err(|e| e.to_string())?
        .file_type()
        .is_symlink()
    {
        return Err("Invalid install directory".into());
    }
    let marker = dir.join("installed.json");
    match tokio::fs::remove_file(&marker).await {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
        _ => {}
    }
    let manifest = dir.join("package.json");
    if !manifest.exists() {
        tokio::fs::write(
            &manifest,
            r#"{"name":"ppm-memory-embed","private":true,"dependencies":{}}"#,
        )
        .await
        .map_err(|e| e.to_string())?;
    }
    step(
        s,
        &dir,
        &["add", PACKAGE],
        "packages",
        Duration::from_secs(900),
    )
    .await?;
    tokio::fs::write(dir.join("embed-host.mjs"), include_bytes!("embed-host.mjs"))
        .await
        .map_err(|e| e.to_string())?;
    step(
        s,
        &dir,
        &["embed-host.mjs", "--warm"],
        "model",
        Duration::from_secs(1800),
    )
    .await?;
    tokio::fs::write(
        marker,
        json!({"package":PACKAGE,"at":jiff::Timestamp::now().to_string()}).to_string(),
    )
    .await
    .map_err(|e| e.to_string())
}
pub(super) async fn start(State(s): State<Server>) -> api::Reply {
    let mut job = s.memory_install.job.lock().await;
    if job.as_ref().is_some_and(|(_, task)| !task.is_finished()) {
        return Ok(api::ok(status(&s)));
    }
    let first = progress("packages", 0);
    report(&s, first.clone());
    let (stop, mut rx) = watch::channel(false);
    let state = s.clone();
    let task = tokio::spawn(async move {
        let result = tokio::select! {r=work(&state)=>r,_=rx.changed()=>return};
        let is_ready = result.is_ok();
        report(
            &state,
            match result {
                Ok(()) => json!({"state":"ready"}),
                Err(reason) => json!({"state":"failed","reason":reason}),
            },
        );
        // Kick background embedding once the local model finishes installing (`kickWhenInstalled`).
        if is_ready {
            if let Ok(ai) = api::db(state.clone(), |db| Ok(crate::chat::prepare::config(db)?)).await {
                if super::enabled(&ai) && ai["memory"]["embedding"]["source"] == "local" {
                    let _ = state.memory_host.kick(&state, None).await;
                }
            }
        }
    });
    *job = Some((stop, task));
    Ok(api::ok(first))
}
pub(super) async fn remove(State(s): State<Server>) -> api::Reply {
    let mut job = s.memory_install.job.lock().await;
    if let Some((stop, task)) = job.take() {
        let _ = stop.send(true);
        let _ = task.await;
    }
    // Shut down any warm local embedding host before removing `memory-embed/`.
    s.memory_host.close_local().await;
    match tokio::fs::remove_dir_all(s.home.join("memory-embed")).await {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(api::bad(e.to_string())),
        _ => {}
    }
    let value = json!({"state":"not-installed"});
    report(&s, value.clone());
    Ok(api::ok(value))
}
