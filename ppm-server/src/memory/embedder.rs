//! Embedding backends for PPM memory (`src/services/memory/embedding/{embedder,api-embedder,local-embedder}.ts`
//! in TS `b22b8718`):
//! - `ApiEmbedder`: OpenAI-compatible `POST <url>/embeddings` with E5 prefixing, 15 s timeout,
//!   index-ordered vectors, and secret redaction.
//! - `LocalEmbedder`: persistent `bun embed-host.mjs` child process in `<home>/memory-embed`,
//!   started lazily, chunked at 16 texts, stopped after 10 min idle, and restart-capped at 3
//!   crashes per 10 min window until `reset()`.

use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, LazyLock,
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
    sync::{oneshot, Mutex},
    task::JoinHandle,
};

pub(crate) const EMBED_BATCH_SIZE: usize = 16;
pub(crate) const LOCAL_EMBED_MODEL: &str = "Xenova/multilingual-e5-small";
pub(crate) const LOCAL_EMBED_DTYPE: &str = "q8";
pub(crate) const EMBEDDING_OFF_REASON: &str =
    "No embedding source is set; search uses full text only";
pub(crate) const API_EMBED_TIMEOUT_MS: u64 = 15_000;
pub(crate) const LOCAL_IDLE_MS: u64 = 10 * 60_000;
pub(crate) const LOCAL_MAX_RESTARTS: usize = 3;
pub(crate) const LOCAL_RESTART_WINDOW_MS: u64 = 10 * 60_000;
pub(crate) const QUERY_EMBED_TIMEOUT_MS: u64 = 3_000;
pub(crate) const EMBED_BATCH_TIMEOUT_MS: u64 = 60_000;
const STOP_GRACE_MS: u64 = 2_000;
const STDERR_TAIL_CHARS: usize = 2_000;
const EMBED_HOST_FILE: &str = "embed-host.mjs";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EmbedKind {
    Query,
    Passage,
}

impl EmbedKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            EmbedKind::Query => "query",
            EmbedKind::Passage => "passage",
        }
    }
}

pub(crate) fn is_e5_model(model: &str) -> bool {
    static E5: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)(^|[^a-z0-9])e5([^a-z0-9]|$)").unwrap());
    E5.is_match(model)
}

pub(crate) fn apply_e5_prefix(texts: &[String], kind: EmbedKind, model: &str) -> Vec<String> {
    if !is_e5_model(model) {
        return texts.to_vec();
    }
    let prefix = match kind {
        EmbedKind::Query => "query: ",
        EmbedKind::Passage => "passage: ",
    };
    texts.iter().map(|t| format!("{prefix}{t}")).collect()
}

pub(crate) fn local_model_id() -> String {
    format!("local:{LOCAL_EMBED_MODEL}@{LOCAL_EMBED_DTYPE}")
}

pub(crate) fn api_model_id(url: &str, model: &str) -> String {
    format!("api:{url}#{model}")
}

pub(crate) fn redact_secrets(mut msg: String, secrets: &[&str]) -> String {
    let mut keys: Vec<&str> = secrets.iter().copied().filter(|s| !s.is_empty()).collect();
    keys.sort_by_key(|s| std::cmp::Reverse(s.len()));
    for key in keys {
        msg = msg.replace(key, "[REDACTED]");
    }
    msg
}

// ---------------------------------------------------------------------------
// ApiEmbedder (OpenAI-compatible `POST <url>/embeddings`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) struct ApiEmbedder {
    pub(crate) model: String,
    api_model: String,
    endpoint: String,
    api_key: Option<String>,
    timeout_ms: u64,
}

impl ApiEmbedder {
    pub(crate) fn new(url: &str, api_model: &str, api_key: Option<&str>, timeout_ms: Option<u64>) -> Self {
        let trimmed_url = url.trim_end_matches('/');
        Self {
            model: api_model_id(url, api_model),
            api_model: api_model.to_owned(),
            endpoint: format!("{trimmed_url}/embeddings"),
            api_key: api_key.filter(|k| !k.is_empty()).map(str::to_owned),
            timeout_ms: timeout_ms.unwrap_or(API_EMBED_TIMEOUT_MS),
        }
    }

    pub(crate) async fn embed(&self, texts: &[String], kind: EmbedKind) -> Result<Vec<Vec<f32>>, String> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let prefixed = apply_e5_prefix(texts, kind, &self.api_model);
        let payload = json!({ "model": self.api_model, "input": prefixed }).to_string();
        // Write request JSON to a private temp file so large passage batches never hit ARG_MAX,
        // while keeping Authorization strictly on stdin (`--header @-`) off the process cmdline.
        let mut body_file = tempfile::NamedTempFile::new()
            .map_err(|e| format!("Embedding request failed: {e}"))?;
        body_file
            .write_all(payload.as_bytes())
            .and_then(|_| body_file.flush())
            .map_err(|e| format!("Embedding request failed: {e}"))?;
        let data_arg = format!("@{}", body_file.path().display());
        let max_time_secs = ((self.timeout_ms + 999) / 1000).max(1).to_string();

        let mut headers = "Content-Type: application/json\n".to_owned();
        if let Some(key) = self.api_key.as_deref() {
            if axum::http::HeaderValue::from_str(key).is_err() {
                return Err("Invalid authorization header".into());
            }
            headers.push_str(&format!("Authorization: Bearer {key}\n"));
        }

        let endpoint = self.endpoint.clone();
        let timeout_ms = self.timeout_ms;
        let result: Result<Vec<Vec<f32>>, String> = tokio::time::timeout(
            Duration::from_millis(timeout_ms),
            async {
                let mut child = crate::hidden_spawn::tokio_command("curl")
                    .args([
                        "-q",
                        "--silent",
                        "--proto",
                        "=http,https",
                        "--max-time",
                        &max_time_secs,
                        "--max-filesize",
                        "16777216",
                        "--header",
                        "@-",
                        "--data-binary",
                        &data_arg,
                        "--write-out",
                        "\n%{http_code}",
                        "--url",
                        &endpoint,
                    ])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .kill_on_drop(true)
                    .spawn()
                    .map_err(|_| format!("Embedding API {endpoint} unreachable"))?;
                if let Some(mut stdin) = child.stdin.take() {
                    stdin
                        .write_all(headers.as_bytes())
                        .await
                        .map_err(|_| "Embedding request failed".to_owned())?;
                }
                let out = child
                    .wait_with_output()
                    .await
                    .map_err(|_| "Embedding request failed".to_owned())?;
                if out.status.code() == Some(28) {
                    return Err(format!("Embedding API {endpoint} timed out after {timeout_ms} ms"));
                }
                if !out.status.success() {
                    return Err(format!("Embedding API {endpoint} unreachable"));
                }
                let raw = String::from_utf8_lossy(&out.stdout);
                let (body, status) = raw
                    .rsplit_once('\n')
                    .ok_or_else(|| "Invalid embedding response".to_owned())?;
                let status = status.trim();
                let value: Value = serde_json::from_str(body).unwrap_or_default();
                if !status.starts_with('2') {
                    let fallback: String = body.trim().chars().take(500).collect();
                    let message = [
                        &value["error"]["message"],
                        &value["error"],
                        &value["message"],
                        &value["detail"],
                    ]
                    .into_iter()
                    .find_map(Value::as_str)
                    .unwrap_or(&fallback);
                    return Err(format!("Embedding API HTTP {status}: {message}"));
                }
                let data = value["data"]
                    .as_array()
                    .ok_or_else(|| format!("Embedding API {endpoint} answered without a data array"))?;
                if data.len() != texts.len() {
                    return Err(format!(
                        "Embedding API {endpoint} returned {} vectors for {} texts",
                        data.len(),
                        texts.len()
                    ));
                }
                let mut ordered: Vec<&Value> = data.iter().collect();
                if ordered.iter().all(|d| d["index"].is_number()) {
                    ordered.sort_by(|a, b| {
                        a["index"]
                            .as_f64()
                            .unwrap_or(0.0)
                            .partial_cmp(&b["index"].as_f64().unwrap_or(0.0))
                            .unwrap_or(std::cmp::Ordering::Equal)
                    });
                }
                let mut vectors = Vec::with_capacity(ordered.len());
                for item in ordered {
                    let arr = item["embedding"].as_array().ok_or_else(|| {
                        format!("Embedding API {endpoint} returned an item without an embedding")
                    })?;
                    let mut vec = Vec::with_capacity(arr.len());
                    for num in arr {
                        let Some(f) = num.as_f64() else {
                            return Err(format!(
                                "Embedding API {endpoint} returned a non-numeric embedding value"
                            ));
                        };
                        vec.push(f as f32);
                    }
                    vectors.push(vec);
                }
                Ok(vectors)
            },
        )
        .await
        .map_err(|_| format!("Embedding API {} timed out after {} ms", self.endpoint, self.timeout_ms))?;

        result.map_err(|e| {
            if let Some(key) = self.api_key.as_deref() {
                redact_secrets(e, &[key])
            } else {
                e
            }
        })
    }
}

// ---------------------------------------------------------------------------
// LocalEmbedder (persistent `bun embed-host.mjs` subprocess)
// ---------------------------------------------------------------------------

struct PendingLocal {
    expected: usize,
    tx: oneshot::Sender<Result<Vec<Vec<f32>>, String>>,
}

struct RunningLocal {
    /// Read only by the tests (`pid()`).
    #[cfg_attr(not(test), allow(dead_code))]
    pid: Option<u32>,
    stdin: Option<ChildStdin>,
    child: Arc<Mutex<Child>>,
    pending: Arc<Mutex<HashMap<u64, PendingLocal>>>,
    stopping: Arc<std::sync::atomic::AtomicBool>,
    _reader: JoinHandle<()>,
    _stderr_reader: JoinHandle<()>,
    _watcher: JoinHandle<()>,
}

struct LocalState {
    host: Option<Arc<Mutex<RunningLocal>>>,
    idle_task: Option<JoinHandle<()>>,
    crash_times: Vec<Instant>,
    unavailable: Option<String>,
}

pub(crate) struct LocalEmbedder {
    pub(crate) model: String,
    install_dir: PathBuf,
    idle_ms: u64,
    max_restarts: usize,
    restart_window_ms: u64,
    seq: AtomicU64,
    state: Arc<Mutex<LocalState>>,
}

impl LocalEmbedder {
    pub(crate) fn new(install_dir: PathBuf) -> Arc<Self> {
        Self::with_options(
            install_dir,
            LOCAL_IDLE_MS,
            LOCAL_MAX_RESTARTS,
            LOCAL_RESTART_WINDOW_MS,
        )
    }

    pub(crate) fn with_options(
        install_dir: PathBuf,
        idle_ms: u64,
        max_restarts: usize,
        restart_window_ms: u64,
    ) -> Arc<Self> {
        Arc::new(Self {
            model: local_model_id(),
            install_dir,
            idle_ms,
            max_restarts,
            restart_window_ms,
            seq: AtomicU64::new(0),
            state: Arc::new(Mutex::new(LocalState {
                host: None,
                idle_task: None,
                crash_times: Vec::new(),
                unavailable: None,
            })),
        })
    }

    pub(crate) fn install_dir(&self) -> &Path {
        &self.install_dir
    }

    #[cfg(test)]
    pub(crate) async fn pid(&self) -> Option<u32> {
        let host = self.state.lock().await.host.clone()?;
        let pid = host.lock().await.pid;
        pid
    }

    pub(crate) async fn reset(&self) {
        let mut st = self.state.lock().await;
        st.unavailable = None;
        st.crash_times.clear();
    }

    pub(crate) async fn close(&self) {
        let host = {
            let mut st = self.state.lock().await;
            if let Some(task) = st.idle_task.take() {
                task.abort();
            }
            st.host.take()
        };
        if let Some(host) = host {
            stop_running_host(host, 0).await;
        }
    }

    pub(crate) async fn embed(self: &Arc<Self>, texts: &[String], kind: EmbedKind) -> Result<Vec<Vec<f32>>, String> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let prefixed = apply_e5_prefix(texts, kind, LOCAL_EMBED_MODEL);
        let mut out = Vec::with_capacity(prefixed.len());
        for chunk in prefixed.chunks(EMBED_BATCH_SIZE) {
            let vectors = self.request_chunk(chunk, kind).await?;
            out.extend(vectors);
        }
        Ok(out)
    }

    async fn request_chunk(self: &Arc<Self>, texts: &[String], kind: EmbedKind) -> Result<Vec<Vec<f32>>, String> {
        let host = self.ensure_host().await?;
        {
            let mut st = self.state.lock().await;
            if let Some(task) = st.idle_task.take() {
                task.abort();
            }
        }
        let id = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = oneshot::channel();
        let line = format!(
            "{}\n",
            json!({ "id": id, "texts": texts, "kind": kind.as_str() })
        );
        {
            let mut h = host.lock().await;
            h.pending
                .lock()
                .await
                .insert(id, PendingLocal { expected: texts.len(), tx });
            let write_res = match h.stdin.as_mut() {
                Some(stdin) => match stdin.write_all(line.as_bytes()).await {
                    Ok(()) => stdin.flush().await,
                    Err(e) => Err(e),
                },
                None => Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "stdin closed",
                )),
            };
            if let Err(e) = write_res {
                h.pending.lock().await.remove(&id);
                return Err(format!("Could not write to the local embedding host: {e}"));
            }
        }
        let answer = rx
            .await
            .unwrap_or_else(|_| Err("Local embedding host exited before answering".to_owned()));
        self.arm_idle(host).await;
        answer
    }

    async fn arm_idle(self: &Arc<Self>, host: Arc<Mutex<RunningLocal>>) {
        let pending_empty = {
            let h = host.lock().await;
            let empty = h.pending.lock().await.is_empty();
            empty
        };
        if !pending_empty {
            return;
        }
        let mut st = self.state.lock().await;
        let same = st
            .host
            .as_ref()
            .is_some_and(|cur| Arc::ptr_eq(cur, &host));
        if !same {
            return;
        }
        if let Some(prev) = st.idle_task.take() {
            prev.abort();
        }
        let state = self.state.clone();
        let idle_ms = self.idle_ms;
        st.idle_task = Some(tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(idle_ms)).await;
            let to_stop = {
                let mut st = state.lock().await;
                let still_same = st
                    .host
                    .as_ref()
                    .is_some_and(|cur| Arc::ptr_eq(cur, &host));
                if still_same {
                    st.host.take()
                } else {
                    None
                }
            };
            if let Some(h) = to_stop {
                stop_running_host(h, STOP_GRACE_MS).await;
            }
        }));
    }

    async fn ensure_host(self: &Arc<Self>) -> Result<Arc<Mutex<RunningLocal>>, String> {
        let mut st = self.state.lock().await;
        if let Some(host) = st.host.as_ref() {
            return Ok(host.clone());
        }
        if let Some(reason) = st.unavailable.as_ref() {
            return Err(reason.clone());
        }
        let host_path = self.install_dir.join(EMBED_HOST_FILE);
        if !host_path.is_file() {
            return Err("Local embedding model is not installed".to_owned());
        }
        let mut child = Command::new(crate::install_parts::bun_program())
            .arg(EMBED_HOST_FILE)
            .current_dir(&self.install_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("Could not start the local embedding host: {e}"))?;
        let pid = child.id();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let pending: Arc<Mutex<HashMap<u64, PendingLocal>>> = Arc::new(Mutex::new(HashMap::new()));
        let stopping = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        let child_arc = Arc::new(Mutex::new(child));

        // Stdout line reader dispatching responses to pending callers.
        let pending_out = pending.clone();
        let reader = tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                let Some(id) = v["id"].as_u64() else {
                    continue;
                };
                let Some(waiter) = pending_out.lock().await.remove(&id) else {
                    continue;
                };
                if let Some(err) = v["error"].as_str() {
                    let _ = waiter.tx.send(Err(err.to_owned()));
                    continue;
                }
                let parsed = v["vectors"]
                    .as_array()
                    .ok_or_else(|| "Local embedding host returned no vectors".to_owned())
                    .and_then(|arr| {
                        if arr.len() != waiter.expected {
                            return Err(format!(
                                "Local embedding host returned {} vectors for {} texts",
                                arr.len(),
                                waiter.expected
                            ));
                        }
                        let mut out = Vec::with_capacity(arr.len());
                        for item in arr {
                            let nums = item
                                .as_array()
                                .ok_or_else(|| "Local embedding host returned invalid vector".to_owned())?;
                            let mut row = Vec::with_capacity(nums.len());
                            for n in nums {
                                let Some(f) = n.as_f64() else {
                                    return Err("Local embedding host returned non-numeric vector".to_owned());
                                };
                                row.push(f as f32);
                            }
                            out.push(row);
                        }
                        Ok(out)
                    });
                let _ = waiter.tx.send(parsed);
            }
        });

        // Stderr tail collector for crash diagnostics.
        let stderr_buf = stderr_tail.clone();
        let stderr_reader = tokio::spawn(async move {
            let mut reader = stderr;
            let mut chunk = [0u8; 4096];
            // A character split across two reads is held back until its rest arrives.
            let mut carry: Vec<u8> = Vec::new();
            loop {
                match reader.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        carry.extend_from_slice(&chunk[..n]);
                        let complete = match std::str::from_utf8(&carry) {
                            Ok(_) => carry.len(),
                            Err(e) if e.error_len().is_none() => e.valid_up_to(),
                            Err(_) => carry.len(),
                        };
                        let s = String::from_utf8_lossy(&carry[..complete]).into_owned();
                        carry.drain(..complete);
                        let mut buf = stderr_buf.lock().await;
                        buf.push_str(&s);
                        if buf.len() > STDERR_TAIL_CHARS * 2 {
                            let keep: String = buf
                                .chars()
                                .rev()
                                .take(STDERR_TAIL_CHARS)
                                .collect::<Vec<_>>()
                                .into_iter()
                                .rev()
                                .collect();
                            *buf = keep;
                        }
                    }
                }
            }
        });

        let running = Arc::new(Mutex::new(RunningLocal {
            pid,
            stdin,
            child: child_arc.clone(),
            pending: pending.clone(),
            stopping: stopping.clone(),
            _reader: reader,
            _stderr_reader: stderr_reader,
            _watcher: tokio::spawn(async {}),
        }));

        // Exit watcher: clears host slot, fails any pending waiters, and records unexpected crashes.
        let running_weak = Arc::downgrade(&running);
        let state_arc = self.state.clone();
        let max_restarts = self.max_restarts;
        let restart_window_ms = self.restart_window_ms;
        let watcher = tokio::spawn(async move {
            let status = loop {
                tokio::time::sleep(Duration::from_millis(50)).await;
                let mut c = child_arc.lock().await;
                match c.try_wait() {
                    Ok(Some(st)) => break Some(st),
                    Ok(None) => continue,
                    Err(_) => break None,
                }
            };
            let was_stopping = stopping.load(Ordering::Acquire);
            let tail = stderr_tail.lock().await.trim().to_owned();
            let err_msg = if was_stopping {
                "Local embedding host was stopped".to_owned()
            } else if !tail.is_empty() {
                format!(
                    "Local embedding host exited unexpectedly ({}): {tail}",
                    status.and_then(|s| s.code()).map_or_else(|| "signal".into(), |c| format!("code {c}"))
                )
            } else {
                format!(
                    "Local embedding host exited before answering ({})",
                    status.and_then(|s| s.code()).map_or_else(|| "signal".into(), |c| format!("code {c}"))
                )
            };
            let mut pend = pending.lock().await;
            for (_, waiter) in pend.drain() {
                let _ = waiter.tx.send(Err(err_msg.clone()));
            }
            drop(pend);

            let mut st = state_arc.lock().await;
            if let Some(strong) = running_weak.upgrade() {
                if st.host.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, &strong)) {
                    st.host = None;
                }
            }
            if !was_stopping {
                let now = Instant::now();
                let window = Duration::from_millis(restart_window_ms);
                st.crash_times.retain(|t| now.saturating_duration_since(*t) <= window);
                st.crash_times.push(now);
                if st.crash_times.len() >= max_restarts {
                    let window_desc = if restart_window_ms >= 60_000 {
                        format!("{} minutes", (restart_window_ms + 30_000) / 60_000)
                    } else {
                        format!("{restart_window_ms} ms")
                    };
                    st.unavailable = Some(format!(
                        "Local embedding host crashed {max_restarts} times in {window_desc}; save settings or Sync now to retry"
                    ));
                }
            }
        });
        running.lock().await._watcher = watcher;
        st.host = Some(running.clone());
        Ok(running)
    }
}

async fn stop_running_host(host: Arc<Mutex<RunningLocal>>, grace_ms: u64) {
    let child_arc = {
        let mut h = host.lock().await;
        h.stopping.store(true, Ordering::Release);
        // Dropping stdin signals EOF to embed-host.mjs so it exits cleanly.
        h.stdin.take();
        h.child.clone()
    };
    if grace_ms == 0 {
        let mut c = child_arc.lock().await;
        let _ = c.kill().await;
        let _ = c.wait().await;
        return;
    }
    let deadline = Instant::now() + Duration::from_millis(grace_ms);
    loop {
        {
            let mut c = child_arc.lock().await;
            if c.try_wait().ok().flatten().is_some() {
                return;
            }
        }
        if Instant::now() >= deadline {
            let mut c = child_arc.lock().await;
            let _ = c.kill().await;
            let _ = c.wait().await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

// ---------------------------------------------------------------------------
// ActiveEmbedder wrapper
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub(crate) enum ActiveEmbedder {
    Local(Arc<LocalEmbedder>),
    Api(Arc<ApiEmbedder>),
}

impl ActiveEmbedder {
    pub(crate) fn model(&self) -> &str {
        match self {
            ActiveEmbedder::Local(l) => &l.model,
            ActiveEmbedder::Api(a) => &a.model,
        }
    }

    pub(crate) async fn embed(&self, texts: &[String], kind: EmbedKind) -> Result<Vec<Vec<f32>>, String> {
        match self {
            ActiveEmbedder::Local(l) => l.embed(texts, kind).await,
            ActiveEmbedder::Api(a) => a.embed(texts, kind).await,
        }
    }
}

/// Manages the cached embedder for a memory host (`currentEmbedder` in TS `memory-settings.ts`).
#[derive(Default)]
pub(crate) struct EmbedderRegistry {
    key: Option<String>,
    current: Option<ActiveEmbedder>,
    /// Standalone warm local embedder used by `POST /api/memory/embedding/test` when `source != local`.
    test_local: Option<Arc<LocalEmbedder>>,
}

impl EmbedderRegistry {
    /// Updates the active embedder from `ai.memory.embedding`, closing any replaced `LocalEmbedder`.
    pub(crate) async fn configure(&mut self, home: &Path, ai: &Value) {
        let emb = &ai["memory"]["embedding"];
        let install_dir = home.join("memory-embed");
        let next_key = match emb["source"].as_str() {
            Some("local") => Some(json!(["local", install_dir]).to_string()),
            Some("api") => {
                let url = emb["api_url"].as_str().unwrap_or("");
                let model = emb["api_model"].as_str().unwrap_or("");
                if !url.is_empty() && !model.is_empty() {
                    Some(json!(["api", url, model, emb["api_key"].as_str().unwrap_or("")]).to_string())
                } else {
                    None
                }
            }
            _ => None,
        };
        if self.key == next_key {
            if let Some(ActiveEmbedder::Local(l)) = &self.current {
                l.reset().await;
            }
            return;
        }
        if let Some(ActiveEmbedder::Local(prev)) = self.current.take() {
            prev.close().await;
        }
        self.key = next_key;
        self.current = match emb["source"].as_str() {
            Some("local") => {
                let local = self
                    .test_local
                    .take()
                    .filter(|l| l.install_dir() == install_dir)
                    .unwrap_or_else(|| LocalEmbedder::new(install_dir));
                local.reset().await;
                Some(ActiveEmbedder::Local(local))
            }
            Some("api") => {
                let url = emb["api_url"].as_str().unwrap_or("");
                let model = emb["api_model"].as_str().unwrap_or("");
                if !url.is_empty() && !model.is_empty() {
                    Some(ActiveEmbedder::Api(Arc::new(ApiEmbedder::new(
                        url,
                        model,
                        emb["api_key"].as_str(),
                        None,
                    ))))
                } else {
                    None
                }
            }
            _ => None,
        };
    }

    pub(crate) fn current(&self) -> Option<ActiveEmbedder> {
        self.current.clone()
    }

    /// Returns the warm `LocalEmbedder` for `testLocal`, reusing the active one when `source == local`.
    pub(crate) fn local_for_test(&mut self, home: &Path) -> Arc<LocalEmbedder> {
        let install_dir = home.join("memory-embed");
        if let Some(ActiveEmbedder::Local(l)) = &self.current {
            if l.install_dir() == install_dir {
                return l.clone();
            }
        }
        if let Some(l) = &self.test_local {
            if l.install_dir() == install_dir {
                return l.clone();
            }
        }
        let local = LocalEmbedder::new(install_dir);
        self.test_local = Some(local.clone());
        local
    }

    pub(crate) async fn close_local(&mut self) {
        if let Some(ActiveEmbedder::Local(l)) = &self.current {
            l.close().await;
        }
        if let Some(l) = self.test_local.take() {
            l.close().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn e5_prefix_matches_ts_regex() {
        let texts = vec!["hello".into()];
        assert_eq!(
            apply_e5_prefix(&texts, EmbedKind::Query, "Xenova/multilingual-e5-small"),
            vec!["query: hello"]
        );
        assert_eq!(
            apply_e5_prefix(&texts, EmbedKind::Passage, "intfloat/e5-base-v2"),
            vec!["passage: hello"]
        );
        assert_eq!(
            apply_e5_prefix(&texts, EmbedKind::Query, "text-embedding-3-small"),
            vec!["hello"]
        );
        assert_eq!(
            apply_e5_prefix(&texts, EmbedKind::Query, "my-fe5x-model"),
            vec!["hello"]
        );
    }

    #[tokio::test]
    async fn local_embedder_reuses_persistent_process_and_stops_on_idle_and_close() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("embed-host.mjs"),
            r#"
import { createInterface } from "node:readline";
const rl = createInterface({ input: process.stdin });
for await (const line of rl) {
  if (!line.trim()) continue;
  const req = JSON.parse(line);
  const vectors = req.texts.map((t) => [t.length, req.kind === "query" ? 1 : 2]);
  process.stdout.write(JSON.stringify({ id: req.id, vectors }) + "\n");
}
"#,
        )
        .unwrap();
        let embedder = LocalEmbedder::with_options(dir.path().to_path_buf(), 250, 3, 60_000);
        let v1 = embedder
            .embed(&["alpha".into()], EmbedKind::Query)
            .await
            .unwrap();
        assert_eq!(v1, vec![vec!["query: alpha".len() as f32, 1.0]]);
        let pid1 = embedder.pid().await.expect("host must stay alive after first call");

        let v2 = embedder
            .embed(&["beta".into()], EmbedKind::Passage)
            .await
            .unwrap();
        assert_eq!(v2, vec![vec!["passage: beta".len() as f32, 2.0]]);
        let pid2 = embedder.pid().await;
        assert_eq!(pid1, pid2.unwrap(), "second call must reuse the same persistent host PID");

        // Wait past idle timeout (250 ms) and confirm host exits cleanly.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(embedder.pid().await, None, "host must stop after idle timeout");

        // Spawns fresh on next call, and close() tears it down immediately.
        let _ = embedder.embed(&["gamma".into()], EmbedKind::Query).await.unwrap();
        assert!(embedder.pid().await.is_some());
        embedder.close().await;
        assert_eq!(embedder.pid().await, None);
    }
}
