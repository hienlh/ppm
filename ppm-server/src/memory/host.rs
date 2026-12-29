//! Persistent out-of-process memory host (`ppm-server __memory__`, matching TS `memory-host.ts`
//! and `memory-host-client.ts` at `b22b8718`).
//!
//! - **`MemoryHostEngine`**: owns the `EmbedderRegistry` (warm `LocalEmbedder` / `ApiEmbedder`),
//!   the background `EmbedQueue`, index reconciliation, sync, and hybrid search. Runs inside the
//!   spawned `ppm-server __memory__` child process (JSON lines over stdio) and directly in unit tests.
//! - **`MemoryHostClient`**: held on `Server`; lazily spawns `ppm-server __memory__` once, sends
//!   `configure` whenever `ai` memory settings change or the host restarts, multiplexes concurrent
//!   requests with deadlines (killing after 3 consecutive timeouts), and forwards out-of-band
//!   `changed` / `embedding` events to `Server::events` (`/ws/global`).

use super::{
    embed_queue::{EmbedQueue, EmbedQueueStatus},
    embedder::{
        ActiveEmbedder, EmbedKind, EmbedderRegistry, EMBEDDING_OFF_REASON, QUERY_EMBED_TIMEOUT_MS,
    },
    index, public, search, status as mem_status, sync,
};
use crate::{api, chat::prepare, Server};
use axum::http::StatusCode;
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::Write as _,
    path::PathBuf,
    process::Stdio,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
    sync::{oneshot, Mutex, RwLock},
    task::JoinHandle,
};

pub(crate) const READY_TIMEOUT_MS: u64 = 10_000;
pub(crate) const DEFAULT_DEADLINE_MS: u64 = 30_000;
pub(crate) const SYNC_ALL_DEADLINE_MS: u64 = 10 * 60_000;
pub(crate) const LOCAL_TEST_DEADLINE_MS: u64 = 60_000;
const HUNG_AFTER_TIMEOUTS: u32 = 3;

type EventSink = Arc<dyn Fn(Value) + Send + Sync>;

fn unavailable(e: impl std::fmt::Display) -> api::Failure {
    api::Failure(
        StatusCode::SERVICE_UNAVAILABLE,
        format!("PPM memory is unavailable right now: {e}"),
    )
}

fn readiness(emb: &Value, install: &Value, queue_reason: Option<String>) -> (bool, Option<String>) {
    match emb["source"].as_str().unwrap_or("off") {
        "off" => (
            false,
            Some(queue_reason.unwrap_or_else(|| EMBEDDING_OFF_REASON.to_owned())),
        ),
        "local" => match install["state"].as_str() {
            Some("ready") => (true, queue_reason),
            Some("failed") => (
                false,
                Some(format!(
                    "The local model failed to install: {}",
                    install["reason"].as_str().unwrap_or("")
                )),
            ),
            Some("installing") => (false, Some("The local model is installing".to_owned())),
            _ => (false, Some("The local model is not installed".to_owned())),
        },
        "api" => {
            let url = emb["api_url"].as_str().unwrap_or("");
            let model = emb["api_model"].as_str().unwrap_or("");
            if url.is_empty() || model.is_empty() {
                (
                    false,
                    Some("An API source needs a URL and a model".to_owned()),
                )
            } else {
                (true, queue_reason)
            }
        }
        _ => (
            false,
            Some(queue_reason.unwrap_or_else(|| EMBEDDING_OFF_REASON.to_owned())),
        ),
    }
}

async fn embed_query(
    embedder: Option<ActiveEmbedder>,
    query: &str,
    timeout_ms: u64,
) -> Result<(String, Vec<f32>), String> {
    let Some(embedder) = embedder else {
        return Err("no embedding source is configured".to_owned());
    };
    let model = embedder.model().to_owned();
    let texts = vec![query.to_owned()];
    let res = tokio::time::timeout(
        Duration::from_millis(timeout_ms),
        embedder.embed(&texts, EmbedKind::Query),
    )
    .await;
    match res {
        Err(_) => Err(format!(
            "embedding the query timed out after {} s",
            (timeout_ms as f64) / 1000.0
        )),
        Ok(Err(err)) => Err(format!("embedding the query failed: {err}")),
        Ok(Ok(mut vecs)) => match vecs.drain(..).next().filter(|v| !v.is_empty()) {
            Some(v) => Ok((model, v)),
            None => Err("embedding the query returned no vector".to_owned()),
        },
    }
}

// ---------------------------------------------------------------------------
// MemoryHostEngine (runs inside `ppm-server __memory__` and in-process tests)
// ---------------------------------------------------------------------------

pub(crate) struct MemoryHostEngine {
    home: PathBuf,
    root: PathBuf,
    ai: Arc<RwLock<Value>>,
    registry: Arc<Mutex<EmbedderRegistry>>,
    current_embedder: Arc<std::sync::RwLock<Option<ActiveEmbedder>>>,
    queue: Arc<EmbedQueue>,
    emit: EventSink,
}

impl MemoryHostEngine {
    pub(crate) fn new(home: PathBuf, emit: EventSink) -> Arc<Self> {
        let root = home.join("memory");
        let current_embedder: Arc<std::sync::RwLock<Option<ActiveEmbedder>>> =
            Arc::new(std::sync::RwLock::new(None));
        let reader = current_embedder.clone();
        let emit_queue = emit.clone();
        let queue = EmbedQueue::new(
            root.clone(),
            Arc::new(move || reader.read().ok().and_then(|g| g.clone())),
            None,
            Some(Arc::new(move |st: EmbedQueueStatus| {
                emit_queue(json!({ "kind": "embedding", "status": st.to_json() }));
            })),
        );
        Arc::new(Self {
            home,
            root,
            ai: Arc::new(RwLock::new(json!({}))),
            registry: Arc::new(Mutex::new(EmbedderRegistry::default())),
            current_embedder,
            queue,
            emit,
        })
    }

    pub(crate) async fn handle(self: &Arc<Self>, op: &str, args: Value) -> Result<Value, String> {
        match op {
            "configure" => {
                let ai = args.get("ai").cloned().unwrap_or_else(|| json!({}));
                *self.ai.write().await = ai.clone();
                let mut reg = self.registry.lock().await;
                reg.configure(&self.home, &ai).await;
                let active = reg.current();
                drop(reg);
                if let Ok(mut slot) = self.current_embedder.write() {
                    *slot = active;
                }
                Ok(Value::Null)
            }
            "status" => self.op_status(args).await,
            "syncAll" => self.op_sync_all(args).await,
            "search" => self.op_search(args).await,
            "similar" => self.op_similar(args).await,
            "kick" => {
                let key = args["key"].as_str().map(str::to_owned);
                let await_done = args["await"].as_bool().unwrap_or(false);
                if await_done {
                    self.queue.kick(key).await;
                } else {
                    let q = self.queue.clone();
                    tokio::spawn(async move {
                        q.kick(key).await;
                    });
                }
                Ok(Value::Null)
            }
            "testLocal" => {
                let text = args["text"]
                    .as_str()
                    .unwrap_or("PPM keeps memories that every provider can read.")
                    .to_owned();
                let local = {
                    let mut reg = self.registry.lock().await;
                    reg.local_for_test(&self.home)
                };
                let vectors = tokio::time::timeout(
                    Duration::from_millis(LOCAL_TEST_DEADLINE_MS),
                    local.embed(&[text], EmbedKind::Query),
                )
                .await
                .map_err(|_| "No answer from the local model after 60 s".to_owned())??;
                let dims = vectors.first().map_or(0, Vec::len);
                if dims == 0 {
                    return Err("Local embedding host returned no vector".to_owned());
                }
                Ok(json!({ "dims": dims }))
            }
            "closeLocal" => {
                self.registry.lock().await.close_local().await;
                Ok(Value::Null)
            }
            "written" => {
                let scope = args["scope"].as_str().unwrap_or("global").to_owned();
                let project_path = args["projectPath"].as_str().map(str::to_owned);
                let root = self.root.clone();
                tokio::task::spawn_blocking(move || index::reconcile(&root))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())?;
                let key = if scope == "project" {
                    project_path.as_deref().map(mem_status::project_key)
                } else {
                    Some("global".to_owned())
                };
                let q = self.queue.clone();
                tokio::spawn(async move {
                    q.kick(key).await;
                });
                (self.emit)(json!({
                    "kind": "changed",
                    "projectPath": project_path.unwrap_or_default(),
                    "scopes": [scope],
                }));
                Ok(Value::Null)
            }
            other => Err(format!("Unknown memory host op: {other}")),
        }
    }

    async fn op_status(&self, args: Value) -> Result<Value, String> {
        let key = args["key"].as_str().map(str::to_owned);
        let install = args.get("install").cloned().unwrap_or_else(|| json!({ "state": "not-installed" }));
        let ai = self.ai.read().await.clone();
        let settings = public(&ai);
        let root = self.root.clone();
        let key_for_fs = key.clone();
        let (providers, counts) = tokio::task::spawn_blocking(move || -> Result<(Value, Value), String> {
            let providers = mem_status::providers(&root, key_for_fs.as_deref())
                .map_err(|e| e.1.trim_start_matches("PPM memory is unavailable right now: ").to_owned())?;
            index::reconcile(&root).map_err(|e| e.to_string())?;
            let mut counts = json!({"project": 0, "global": 0, "archived": 0});
            let idx_path = root.join("index.db");
            if idx_path.is_file() {
                let db = Connection::open_with_flags(&idx_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .map_err(|e| e.to_string())?;
                let _ = db.busy_timeout(Duration::from_secs(5));
                let mut q = db
                    .prepare("SELECT project_key, archived, count(*) FROM memories WHERE project_key='global' OR project_key=? GROUP BY project_key,archived")
                    .map_err(|e| e.to_string())?;
                let rows = q
                    .query_map([&key_for_fs], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, bool>(1)?,
                            r.get::<_, i64>(2)?,
                        ))
                    })
                    .map_err(|e| e.to_string())?;
                for row in rows {
                    let (scope, archived, n) = row.map_err(|e| e.to_string())?;
                    let field = if archived {
                        "archived"
                    } else if scope == "global" {
                        "global"
                    } else {
                        "project"
                    };
                    counts[field] = json!(counts[field].as_i64().unwrap_or(0) + n);
                }
            }
            Ok((providers, counts))
        })
        .await
        .map_err(|e| e.to_string())??;

        let queue_status = self.queue.status(key.as_deref()).await;
        let (ready, reason) = readiness(&ai["memory"]["embedding"], &install, queue_status.reason);
        let mut embedding = settings["embedding"].clone();
        for (k, v) in json!({
            "model": queue_status.model,
            "ready": ready,
            "reason": reason,
            "vectors": queue_status.vectors,
            "total": queue_status.total,
            "running": queue_status.running,
            "skipped": queue_status.skipped,
            "install": install,
        })
        .as_object()
        .unwrap()
        {
            embedding[k] = v.clone();
        }
        Ok(json!({
            "enabled": settings["enabled"],
            "root": self.root,
            "counts": counts,
            "providers": providers,
            "embedding": embedding,
        }))
    }

    async fn op_sync_all(&self, args: Value) -> Result<Value, String> {
        // Sync now resets past local crash counts (matches TS LocalEmbedder.reset()).
        if let Some(ActiveEmbedder::Local(local)) = self.current_embedder.read().ok().and_then(|g| g.clone()) {
            local.reset().await;
        }
        let projects = args["projects"].as_array().cloned().unwrap_or_default();
        let root = self.root.clone();
        let mut out = tokio::task::spawn_blocking(move || sync::all(&root, &projects))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        // Emit every `memory:changed` event BEFORE returning the HTTP reply so WS listeners see it first.
        if let Some(events) = out.as_object_mut().and_then(|m| m.remove("events")) {
            for ev in events.as_array().into_iter().flatten() {
                (self.emit)(json!({
                    "kind": "changed",
                    "projectPath": ev["projectPath"],
                    "scopes": ev["scopes"],
                }));
            }
        }
        let q = self.queue.clone();
        tokio::spawn(async move {
            q.kick(None).await;
        });
        Ok(out)
    }

    /// The memories a new one would repeat. Its text is embedded the way a stored note is, after redaction.
    async fn op_similar(&self, args: Value) -> Result<Value, String> {
        let project_path = args["projectPath"].as_str().map(str::to_owned);
        let clean = |key: &str| super::redact::clean(args[key].as_str().unwrap_or("")).0;
        let name = clean("name");
        let text = format!("{name}\n{}\n\n{}", clean("description"), clean("body")).trim().to_owned();
        let scope = if args["scope"] == "global" { "global" } else { "all" };
        let embedder = self.current_embedder.read().ok().and_then(|g| g.clone());
        let vector = match embedder {
            Some(e) => {
                let model = e.model().to_owned();
                let wait = Duration::from_millis(args["timeoutMs"].as_u64().unwrap_or(QUERY_EMBED_TIMEOUT_MS));
                let got = tokio::time::timeout(wait, e.embed(&[text], EmbedKind::Passage)).await;
                got.ok().and_then(Result::ok).and_then(|mut v| v.pop()).map(|v| (model, v))
            }
            None => None,
        };
        let root = self.root.clone();
        let found = tokio::task::spawn_blocking(move || {
            let keys = search::keys_for_scope(project_path.as_deref(), scope);
            search::similar(&root, &keys, &name, vector)
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
        Ok(json!(found.into_iter().map(|m| json!({"id": m.id, "scope": m.scope, "name": m.name})).collect::<Vec<_>>()))
    }

    async fn op_search(&self, args: Value) -> Result<Value, String> {
        let project_path = args["projectPath"].as_str().map(str::to_owned);
        let query = args["query"].as_str().unwrap_or("").to_owned();
        let scope = args["scope"].as_str().unwrap_or("all").to_owned();
        let limit = args["limit"].as_u64().unwrap_or(10) as usize;
        let timeout_ms = args["timeoutMs"].as_u64().unwrap_or(QUERY_EMBED_TIMEOUT_MS);

        let embedder = self.current_embedder.read().ok().and_then(|g| g.clone());
        let query_vec = embed_query(embedder, &query, timeout_ms).await;
        let root = self.root.clone();
        let resp = tokio::task::spawn_blocking(move || {
            search::find_hybrid(&root, project_path.as_deref(), &query, &scope, limit, query_vec)
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;

        Ok(json!({
            "mode": resp.mode.as_str(),
            "reason": resp.reason,
            "results": resp.results.into_iter().map(|h| json!({
                "id": h.id,
                "scope": h.scope,
                "name": h.name,
                "description": h.description,
                "source": h.source,
                "score": h.score,
                "strong": h.strong,
                "coverage": h.coverage,
                "z": h.z,
                "offset": h.passage.as_ref().map(|p| p.offset),
                "passage": h.passage.map(|p| p.text),
            })).collect::<Vec<_>>(),
        }))
    }

    pub(crate) async fn shutdown(&self) {
        self.registry.lock().await.close_local().await;
    }
}

/// Stdio entry point for `ppm-server __memory__`.
pub(crate) fn run_stdio_worker() -> crate::storage::Result<()> {
    let home = crate::storage::data_home()?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async move {
        let out_lock = Arc::new(std::sync::Mutex::new(std::io::stdout()));
        let send = {
            let out_lock = out_lock.clone();
            Arc::new(move |frame: Value| {
                if let Ok(mut out) = out_lock.lock() {
                    let _ = writeln!(out, "{frame}");
                    let _ = out.flush();
                }
            })
        };
        let emit: EventSink = {
            let send = send.clone();
            Arc::new(move |event: Value| send(json!({ "event": event })))
        };
        let engine = MemoryHostEngine::new(home, emit);
        send(json!({ "ready": true }));

        // tokio's `io-std` is not enabled: a thread feeds stdin lines to the loop. It ends with the
        // process (a blocked `read` cannot be cancelled), and EOF closes the channel.
        let (line_tx, mut line_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        std::thread::spawn(move || {
            use std::io::BufRead;
            let mut stdin = std::io::stdin().lock();
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match stdin.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        // Lossy, like TS's streaming TextDecoder: a bad byte never ends the host.
                        if line_tx.send(String::from_utf8_lossy(&buf).into_owned()).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        while let Some(line) = line_rx.recv().await {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let Some(id) = msg["id"].as_u64() else {
                continue;
            };
            let Some(op) = msg["op"].as_str().map(str::to_owned) else {
                continue;
            };
            let args = msg.get("args").cloned().unwrap_or_else(|| json!({}));
            if op == "configure" {
                // `configure` takes effect before the next request is read (matching TS memory-host.ts).
                match engine.handle(&op, args).await {
                    Ok(result) => send(json!({ "id": id, "ok": true, "result": result })),
                    Err(error) => send(json!({ "id": id, "ok": false, "error": error })),
                }
            } else {
                let engine = engine.clone();
                let send = send.clone();
                tokio::spawn(async move {
                    match engine.handle(&op, args).await {
                        Ok(result) => send(json!({ "id": id, "ok": true, "result": result })),
                        Err(error) => send(json!({ "id": id, "ok": false, "error": error })),
                    }
                });
            }
        }
        engine.shutdown().await;
    });
    Ok(())
}

// ---------------------------------------------------------------------------
// MemoryHostClient (held on `Server`, spawns persistent `ppm-server __memory__`)
// ---------------------------------------------------------------------------

struct RunningHost {
    generation: u64,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    child: Arc<Mutex<Child>>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>,
    _reader: JoinHandle<()>,
}

struct ClientInner {
    running: Option<Arc<RunningHost>>,
    generation: u64,
    configured_gen: u64,
    last_ai: Option<String>,
    consecutive_timeouts: u32,
}

#[derive(Clone)]
pub(crate) struct MemoryHostClient {
    seq: Arc<AtomicU64>,
    inner: Arc<Mutex<ClientInner>>,
    /// Stands for the memory child, which a test binary cannot start.
    #[cfg(test)]
    pub(crate) similar_answer: Arc<std::sync::Mutex<Option<Value>>>,
}

impl Default for MemoryHostClient {
    fn default() -> Self {
        Self {
            seq: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            similar_answer: Default::default(),
            inner: Arc::new(Mutex::new(ClientInner {
                running: None,
                generation: 0,
                configured_gen: 0,
                last_ai: None,
                consecutive_timeouts: 0,
            })),
        }
    }
}

fn memory_ai_slice(ai: &Value) -> Value {
    json!({
        "share_provider_context": ai["share_provider_context"],
        "tab_tools": ai["tab_tools"],
        "ppm_tools": ai["ppm_tools"],
        "memory": ai["memory"],
    })
}

impl MemoryHostClient {
    async fn ensure_running(&self, s: &Server) -> Result<Arc<RunningHost>, String> {
        let mut guard = self.inner.lock().await;
        if let Some(host) = guard.running.as_ref() {
            let alive = host.child.lock().await.try_wait().ok().flatten().is_none();
            if alive {
                return Ok(host.clone());
            }
            guard.running = None;
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut child = Command::new(exe)
            .arg("__memory__")
            .env(crate::storage::child_home_env().0, &*s.home)
            .env_remove(crate::storage::child_home_env().1)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("could not start memory host: {e}"))?;
        let stdin = Arc::new(Mutex::new(child.stdin.take()));
        let stdout = child.stdout.take().unwrap();
        let child_arc = Arc::new(Mutex::new(child));
        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let (ready_tx, ready_rx) = oneshot::channel::<Result<(), String>>();

        let events = s.events.clone();
        let pending_reader = pending.clone();
        let reader = tokio::spawn(async move {
            let mut ready_tx = Some(ready_tx);
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(frame) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                if frame["ready"] == true {
                    if let Some(tx) = ready_tx.take() {
                        let _ = tx.send(Ok(()));
                    }
                    continue;
                }
                if let Some(event) = frame.get("event") {
                    match event["kind"].as_str() {
                        Some("changed") => {
                            let _ = events.send(
                                json!({
                                    "type": "memory:changed",
                                    "projectPath": event["projectPath"].as_str().unwrap_or(""),
                                    "scopes": event["scopes"],
                                })
                                .to_string(),
                            );
                        }
                        Some("embedding") => {
                            let _ = events.send(
                                json!({
                                    "type": "memory:changed",
                                    "embedding": event["status"],
                                })
                                .to_string(),
                            );
                        }
                        _ => {}
                    }
                    continue;
                }
                if let Some(id) = frame["id"].as_u64() {
                    if let Some(tx) = pending_reader.lock().await.remove(&id) {
                        if frame["ok"] == true {
                            let _ = tx.send(Ok(frame["result"].clone()));
                        } else {
                            let msg = frame["error"]
                                .as_str()
                                .unwrap_or("memory host request failed")
                                .to_owned();
                            let _ = tx.send(Err(msg));
                        }
                    }
                }
            }
            if let Some(tx) = ready_tx.take() {
                let _ = tx.send(Err("memory host exited before ready".to_owned()));
            }
            let mut pend = pending_reader.lock().await;
            for (_, tx) in pend.drain() {
                let _ = tx.send(Err("memory host exited".to_owned()));
            }
        });

        match tokio::time::timeout(Duration::from_millis(READY_TIMEOUT_MS), ready_rx).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(e))) => {
                let _ = child_arc.lock().await.kill().await;
                return Err(e);
            }
            Ok(Err(_)) => {
                let _ = child_arc.lock().await.kill().await;
                return Err("memory host exited before ready".to_owned());
            }
            Err(_) => {
                let _ = child_arc.lock().await.kill().await;
                return Err(format!("memory host did not start within {READY_TIMEOUT_MS} ms"));
            }
        }

        guard.generation += 1;
        let host = Arc::new(RunningHost {
            generation: guard.generation,
            stdin,
            child: child_arc,
            pending,
            _reader: reader,
        });
        guard.running = Some(host.clone());
        Ok(host)
    }

    async fn send_raw(
        &self,
        host: &Arc<RunningHost>,
        op: &str,
        args: Value,
        deadline: Duration,
    ) -> Result<Value, String> {
        let id = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = oneshot::channel();
        host.pending.lock().await.insert(id, tx);
        let line = format!("{}\n", json!({ "id": id, "op": op, "args": args }));
        let write_res = {
            let mut stdin_guard = host.stdin.lock().await;
            match stdin_guard.as_mut() {
                Some(stdin) => match stdin.write_all(line.as_bytes()).await {
                    Ok(()) => stdin.flush().await,
                    Err(e) => Err(e),
                },
                None => Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "memory host stdin closed",
                )),
            }
        };
        if let Err(e) = write_res {
            host.pending.lock().await.remove(&id);
            return Err(format!("memory host write failed: {e}"));
        }
        match tokio::time::timeout(deadline, rx).await {
            Ok(Ok(res)) => {
                self.inner.lock().await.consecutive_timeouts = 0;
                res
            }
            Ok(Err(_)) => Err("memory host exited".to_owned()),
            Err(_) => {
                host.pending.lock().await.remove(&id);
                let kill = {
                    let mut guard = self.inner.lock().await;
                    guard.consecutive_timeouts += 1;
                    if guard.consecutive_timeouts >= HUNG_AFTER_TIMEOUTS {
                        guard.consecutive_timeouts = 0;
                        guard
                            .running
                            .take()
                            .filter(|h| h.generation == host.generation)
                    } else {
                        None
                    }
                };
                if let Some(hung) = kill {
                    hung.stdin.lock().await.take();
                    let _ = hung.child.lock().await.kill().await;
                }
                Err(format!(
                    "memory host op {op} timed out after {} ms",
                    deadline.as_millis()
                ))
            }
        }
    }

    async fn request_with_ai(
        &self,
        s: &Server,
        ai: &Value,
        op: &str,
        args: Value,
        deadline: Duration,
    ) -> Result<Value, String> {
        let host = self.ensure_running(s).await?;
        let ai_slice = memory_ai_slice(ai);
        let ai_json = ai_slice.to_string();
        let needs_cfg = {
            let guard = self.inner.lock().await;
            guard.configured_gen != host.generation || guard.last_ai.as_deref() != Some(ai_json.as_str())
        };
        if needs_cfg {
            self.send_raw(
                &host,
                "configure",
                json!({ "ai": ai_slice }),
                Duration::from_millis(DEFAULT_DEADLINE_MS),
            )
            .await?;
            let mut guard = self.inner.lock().await;
            guard.configured_gen = host.generation;
            guard.last_ai = Some(ai_json);
        }
        self.send_raw(&host, op, args, deadline).await
    }

    pub(crate) async fn status(
        &self,
        s: &Server,
        ai: &Value,
        key: Option<String>,
        install: Value,
    ) -> Result<Value, api::Failure> {
        self.request_with_ai(
            s,
            ai,
            "status",
            json!({ "key": key, "install": install }),
            Duration::from_millis(DEFAULT_DEADLINE_MS),
        )
        .await
        .map_err(unavailable)
    }

    pub(crate) async fn sync_all(
        &self,
        s: &Server,
        ai: &Value,
        projects: Vec<String>,
    ) -> Result<Value, api::Failure> {
        self.request_with_ai(
            s,
            ai,
            "syncAll",
            json!({ "projects": projects }),
            Duration::from_millis(SYNC_ALL_DEADLINE_MS),
        )
        .await
        .map_err(unavailable)
    }

    pub(crate) async fn search(
        &self,
        s: &Server,
        ai: &Value,
        project_path: Option<&str>,
        query: &str,
        scope: &str,
        limit: usize,
    ) -> Result<Value, String> {
        self.request_with_ai(
            s,
            ai,
            "search",
            json!({
                "projectPath": project_path,
                "query": query,
                "scope": scope,
                "limit": limit,
            }),
            Duration::from_millis(DEFAULT_DEADLINE_MS),
        )
        .await
    }

    pub(crate) async fn similar(&self, s: &Server, ai: &Value, args: Value) -> Result<Value, String> {
        #[cfg(test)]
        if let Some(answer) = self.similar_answer.lock().unwrap().clone() {
            return Ok(answer);
        }
        self.request_with_ai(s, ai, "similar", args, Duration::from_millis(DEFAULT_DEADLINE_MS)).await
    }

    pub(crate) async fn kick(&self, s: &Server, key: Option<String>) -> Result<(), String> {
        let ai = api::db(s.clone(), |db| Ok(prepare::config(db)?))
            .await
            .map_err(|e| e.1)?;
        self.request_with_ai(
            s,
            &ai,
            "kick",
            json!({ "key": key }),
            Duration::from_millis(DEFAULT_DEADLINE_MS),
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn configure(&self, ai: &Value) -> Result<(), String> {
        let running = {
            let guard = self.inner.lock().await;
            guard.running.clone()
        };
        let Some(host) = running else {
            return Ok(());
        };
        let ai_slice = memory_ai_slice(ai);
        let ai_json = ai_slice.to_string();
        self.send_raw(
            &host,
            "configure",
            json!({ "ai": ai_slice }),
            Duration::from_millis(DEFAULT_DEADLINE_MS),
        )
        .await?;
        let mut guard = self.inner.lock().await;
        guard.configured_gen = host.generation;
        guard.last_ai = Some(ai_json);
        Ok(())
    }

    pub(crate) async fn written(
        &self,
        s: &Server,
        ai: &Value,
        scope: &str,
        project_path: Option<&str>,
    ) -> Result<(), String> {
        self.request_with_ai(
            s,
            ai,
            "written",
            json!({ "scope": scope, "projectPath": project_path }),
            Duration::from_millis(DEFAULT_DEADLINE_MS),
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn test_local(&self, s: &Server, ai: &Value, text: &str) -> Result<usize, String> {
        let res = self
            .request_with_ai(
                s,
                ai,
                "testLocal",
                json!({ "text": text }),
                Duration::from_millis(LOCAL_TEST_DEADLINE_MS),
            )
            .await?;
        res["dims"]
            .as_u64()
            .map(|n| n as usize)
            .ok_or_else(|| "Local embedding host returned no vector".to_owned())
    }

    /// Stops any warm local embedder inside a running host (before deleting `memory-embed/`).
    pub(crate) async fn close_local(&self) {
        let host = { self.inner.lock().await.running.clone() };
        if let Some(host) = host {
            let _ = self
                .send_raw(
                    &host,
                    "closeLocal",
                    json!({}),
                    Duration::from_millis(5_000),
                )
                .await;
        }
    }

    /// Stops the persistent memory host cleanly on server shutdown.
    pub(crate) async fn stop(&self) {
        let host = { self.inner.lock().await.running.take() };
        if let Some(host) = host {
            host.stdin.lock().await.take();
            let mut child = host.child.lock().await;
            if tokio::time::timeout(Duration::from_secs(2), child.wait())
                .await
                .is_err()
            {
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::store;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn write_test_memory(root: &std::path::Path, scope: &'static str, project: Option<&str>, name: &str, desc: &str, body: &str) -> String {
        let input = store::Input {
            id: None,
            scope,
            project_path: project,
            name,
            description: desc,
            ty: "project",
            body,
            chat: None,
            by_person: false,
            evidence: None,
        };
        store::write_tool(root, &input, None).unwrap().0.id
    }

    /// A warm local embedder that runs `before` (with the request `req`) ahead of every answer.
    async fn stub_engine(home: &std::path::Path, before: &str) -> Arc<MemoryHostEngine> {
        let embed_dir = home.join("memory-embed");
        std::fs::create_dir_all(&embed_dir).unwrap();
        let script = r#"
import { createInterface } from "node:readline";
import { appendFileSync, existsSync, readdirSync, writeFileSync } from "node:fs";
const rl = createInterface({ input: process.stdin });
for await (const line of rl) {
  if (!line.trim()) continue;
  const req = JSON.parse(line);
  const say = (body) => process.stdout.write(JSON.stringify({ id: req.id, ...body }) + "\n");
  __BEFORE__
  say({ vectors: req.texts.map(() => [1.0, 0.0, 0.0, 0.0]) });
}
"#;
        std::fs::write(embed_dir.join("embed-host.mjs"), script.replace("__BEFORE__", before)).unwrap();
        let engine = MemoryHostEngine::new(home.to_path_buf(), Arc::new(|_| {}));
        let ai = json!({ "memory": { "enabled": true, "embedding": { "source": "local" } } });
        engine.handle("configure", json!({ "ai": ai })).await.unwrap();
        engine
    }

    async fn vector_status(engine: &Arc<MemoryHostEngine>) -> Value {
        let args = json!({ "install": { "state": "ready" } });
        engine.handle("status", args).await.unwrap()["embedding"].take()
    }

    #[tokio::test]
    async fn an_index_copied_from_another_folder_still_embeds_the_current_files() {
        let dir = tempfile::tempdir().unwrap();
        let (old, home) = (dir.path().join("old"), dir.path().join("home"));
        let root = home.join("memory");
        let edited = write_test_memory(&old, "global", None, "Edited later", "one", "First text.");
        let same = write_test_memory(&old, "global", None, "Left alone", "two", "Second text.");
        index::reconcile(&old).unwrap();
        // The import: the notes and the index are copied, then one note changes in the new folder.
        std::fs::create_dir_all(root.join("global")).unwrap();
        std::fs::copy(old.join("index.db"), root.join("index.db")).unwrap();
        for id in [&edited, &same] {
            let file = format!("global/{id}.md");
            std::fs::copy(old.join(&file), root.join(&file)).unwrap();
        }
        let file = root.join(format!("global/{edited}.md"));
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, text.replace("First text.", "A much longer new text.")).unwrap();

        let engine = stub_engine(&home, "").await;
        engine.handle("kick", json!({ "await": true })).await.unwrap();

        let status = vector_status(&engine).await;
        assert_eq!((&status["vectors"], &status["total"]), (&json!(2), &json!(2)));
        let db = rusqlite::Connection::open(root.join("index.db")).unwrap();
        let elsewhere: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM memories WHERE path NOT LIKE ? || '%'",
                [root.to_string_lossy()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(elsewhere, 0, "an unchanged note must not keep pointing at the old folder");
        engine.shutdown().await;
    }

    fn write_many(root: &std::path::Path, count: usize) {
        for i in 0..count {
            write_test_memory(root, "global", None, &format!("Note {i}"), "d", &format!("Body {i}."));
        }
        index::reconcile(root).unwrap();
    }

    #[tokio::test]
    async fn a_failed_batch_does_not_block_the_batches_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        write_many(&home.join("memory"), 18);
        let engine = stub_engine(
            &home,
            r#"const mark = new URL("./failed", import.meta.url);
  if (!existsSync(mark)) { writeFileSync(mark, "x"); say({ error: "bad batch" }); continue; }"#,
        )
        .await;

        engine.handle("kick", json!({ "await": true })).await.unwrap();

        let status = vector_status(&engine).await;
        assert_eq!(status["vectors"], 2, "the second batch (18 - 16) is embedded");
        assert!(status["reason"].as_str().unwrap().contains("bad batch"), "{status}");
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn notes_skipped_because_their_file_changed_are_counted() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        write_many(&home.join("memory"), 18);
        // Every file changes while the first batch is being embedded, so the second cannot be read.
        let notes = serde_json::to_string(&home.join("memory/global")).unwrap();
        let before = format!(
            r#"const mark = new URL("./changed", import.meta.url);
  if (!existsSync(mark)) {{
    writeFileSync(mark, "x");
    for (const f of readdirSync({notes})) appendFileSync({notes} + "/" + f, "\nmore\n");
  }}"#
        );
        let engine = stub_engine(&home, &before).await;

        engine.handle("kick", json!({ "await": true })).await.unwrap();
        assert_eq!(vector_status(&engine).await["skipped"], 2);

        engine.handle("kick", json!({ "await": true })).await.unwrap();
        let status = vector_status(&engine).await;
        assert_eq!((&status["vectors"], &status["skipped"]), (&json!(18), &json!(0)));
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn engine_local_stub_embeds_and_finds_by_meaning_with_z_score_threshold() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let root = home.join("memory");
        let embed_dir = home.join("memory-embed");
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&embed_dir).unwrap();
        std::fs::create_dir_all(&proj).unwrap();

        // Deterministic local stub embed-host.mjs: assigns orthogonal 4D basis vectors by topic
        // ("deploy/restart" -> [1,0,0,0], everything else -> [0,1,0,0] with slight index jitter)
        // and records its PID so we verify testLocal reuses the warm host.
        std::fs::write(
            embed_dir.join("embed-host.mjs"),
            r#"
import { createInterface } from "node:readline";
import { writeFileSync } from "node:fs";
const rl = createInterface({ input: process.stdin });
for await (const line of rl) {
  if (!line.trim()) continue;
  const req = JSON.parse(line);
  writeFileSync(new URL("./last-pid.txt", import.meta.url), String(process.pid));
  const vectors = req.texts.map((t, i) => {
    const low = t.toLowerCase();
    if (low.includes("bicycle") || low.includes("cycling") || low.includes("pedal")) {
      return [1.0, 0.0, 0.0, 0.0];
    }
    const jitter = ((i % 7) + 1) * 0.001;
    return [0.0, 1.0, jitter, 0.0];
  });
  process.stdout.write(JSON.stringify({ id: req.id, vectors }) + "\n");
}
"#,
        )
        .unwrap();

        let events = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let ev_sink = events.clone();
        let engine = MemoryHostEngine::new(
            home.clone(),
            Arc::new(move |ev| ev_sink.lock().unwrap().push(ev)),
        );

        let proj_str = proj.to_str().unwrap();
        // 1. Write 2 memories (below MIN_VECTORS_FOR_Z=20): one about "bicycle pedal", one unrelated.
        let bike_id = write_test_memory(
            &root,
            "project",
            Some(proj_str),
            "Commute notes",
            "daily bicycle route",
            "Lubricate the pedal chain every Sunday.",
        );
        let _other_id = write_test_memory(
            &root,
            "global",
            None,
            "Database tip",
            "sqlite journal mode",
            "Enable WAL mode for readers.",
        );
        index::reconcile(&root).unwrap();

        let ai_local = json!({
            "memory": { "enabled": true, "embedding": { "source": "local" } }
        });
        engine.handle("configure", json!({ "ai": ai_local })).await.unwrap();
        engine.handle("kick", json!({ "await": true })).await.unwrap();

        // Status shows vectors == 2, total == 2, running == false, ready == true when install is ready.
        let st = engine
            .handle(
                "status",
                json!({
                    "key": mem_status::project_key(proj_str),
                    "install": { "state": "ready" }
                }),
            )
            .await
            .unwrap();
        assert_eq!(st["embedding"]["vectors"], 2);
        assert_eq!(st["embedding"]["total"], 2);
        assert_eq!(st["embedding"]["running"], false);
        assert_eq!(st["embedding"]["ready"], true);

        // Search by meaning with ZERO overlapping keywords ("cycling" -> matches "bicycle/pedal" vector).
        // With only 2 vectors (< 20), mode is "hybrid" and bicycle ranks #1, but strong is false.
        let res_small = engine
            .handle(
                "search",
                json!({ "projectPath": proj_str, "query": "cycling", "scope": "all", "limit": 5 }),
            )
            .await
            .unwrap();
        assert_eq!(res_small["mode"], "hybrid");
        let hits_small = res_small["results"].as_array().unwrap();
        assert_eq!(hits_small[0]["id"], bike_id);
        assert_eq!(hits_small[0]["strong"], false, "below 20 vectors meaning alone is weak");

        // 2. Add 32 more unrelated memories and kick again: now z-score >= 5.5 -> strong!
        for i in 0..32 {
            write_test_memory(
                &root,
                "global",
                None,
                &format!("Filler {i}"),
                &format!("unrelated topic {i}"),
                &format!("General note number {i} about compilers."),
            );
        }
        index::reconcile(&root).unwrap();
        engine.handle("kick", json!({ "await": true })).await.unwrap();

        let res_large = engine
            .handle(
                "search",
                json!({ "projectPath": proj_str, "query": "cycling", "scope": "all", "limit": 5 }),
            )
            .await
            .unwrap();
        assert_eq!(res_large["mode"], "hybrid");
        let hits_large = res_large["results"].as_array().unwrap();
        assert_eq!(hits_large[0]["id"], bike_id);
        assert_eq!(hits_large[0]["strong"], true, "a z-score >= 5.5 marks a meaning-only hit strong");

        // 3. testLocal reuses the same warm child PID; closeLocal tears it down cleanly.
        let pid_before = std::fs::read_to_string(embed_dir.join("last-pid.txt")).unwrap();
        let tested = engine.handle("testLocal", json!({ "text": "cycling" })).await.unwrap();
        assert_eq!(tested["dims"], 4);
        let pid_after = std::fs::read_to_string(embed_dir.join("last-pid.txt")).unwrap();
        assert_eq!(pid_before, pid_after, "testLocal must reuse the warm local embedder");

        engine.handle("closeLocal", json!({})).await.unwrap();
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn engine_api_embedder_batches_sorts_prefixes_redacts_switches_models_and_falls_back_on_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let root = home.join("memory");
        std::fs::create_dir_all(&root).unwrap();

        // Loopback OpenAI-compatible `/v1/embeddings` server:
        // - Captures requests (model, input array, Authorization header)
        // - Returns embeddings out-of-order (reversed `index`) to verify index sorting
        // - Supports `delay_ms` switch for testing QUERY_EMBED_TIMEOUT_MS fallback
        // - Supports `fail_echo_key` switch to verify secret redaction
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_requests = Arc::new(std::sync::Mutex::new(Vec::<(String, Value)>::new()));
        let delay_ms = Arc::new(AtomicU64::new(0));
        let fail_echo = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen_srv = seen_requests.clone();
        let delay_srv = delay_ms.clone();
        let fail_srv = fail_echo.clone();

        let srv_task = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let seen_srv = seen_srv.clone();
                let delay_srv = delay_srv.clone();
                let fail_srv = fail_srv.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let mut header_end = None;
                    let mut content_len = 0usize;
                    loop {
                        let Ok(n) = sock.read(&mut tmp).await else { return };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if header_end.is_none() {
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                header_end = Some(pos + 4);
                                let head = String::from_utf8_lossy(&buf[..pos]);
                                for line in head.lines() {
                                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                        if let Some(he) = header_end {
                            if buf.len() >= he + content_len {
                                break;
                            }
                        }
                    }
                    let Some(he) = header_end else { return };
                    let head = String::from_utf8_lossy(&buf[..he]).into_owned();
                    let body: Value = serde_json::from_slice(&buf[he..he + content_len]).unwrap_or(Value::Null);
                    seen_srv.lock().unwrap().push((head.clone(), body.clone()));

                    let d = delay_srv.load(Ordering::Relaxed);
                    if d > 0 {
                        tokio::time::sleep(Duration::from_millis(d)).await;
                    }
                    if fail_srv.load(Ordering::Relaxed) {
                        let err_body = json!({"error": {"message": "bad token sk-secret-embed-999"}}).to_string();
                        let resp = format!(
                            "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            err_body.len(),
                            err_body
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                        return;
                    }
                    let inputs = body["input"].as_array().cloned().unwrap_or_default();
                    // Return in reverse index order to verify `ApiEmbedder` sorts by `index`.
                    let mut data = Vec::new();
                    for (idx, item) in inputs.iter().enumerate().rev() {
                        let s = item.as_str().unwrap_or("").to_ascii_lowercase();
                        let vec = if s.contains("volcano") || s.contains("magma") {
                            vec![1.0, 0.0, 0.0]
                        } else {
                            vec![0.0, 1.0, (idx as f64) * 0.001]
                        };
                        data.push(json!({ "index": idx, "embedding": vec }));
                    }
                    let ok_body = json!({ "data": data }).to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        ok_body.len(),
                        ok_body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        // Write 18 memories (> EMBED_BATCH_SIZE=16) so batching splits into 16 + 2!
        let volcano_id = write_test_memory(
            &root,
            "global",
            None,
            "Geology note",
            "active volcano study",
            "Basalt flows near the caldera.",
        );
        for i in 0..17 {
            write_test_memory(
                &root,
                "global",
                None,
                &format!("Memo {i}"),
                &format!("routine entry {i}"),
                &format!("Standard checklist item {i}."),
            );
        }
        index::reconcile(&root).unwrap();

        let engine = MemoryHostEngine::new(home.clone(), Arc::new(|_| {}));
        let api_url = format!("http://{addr}/v1");
        let ai_v1 = json!({
            "memory": {
                "enabled": true,
                "embedding": {
                    "source": "api",
                    "api_url": api_url,
                    "api_model": "intfloat/e5-small-v2",
                    "api_key": "sk-secret-embed-999"
                }
            }
        });
        engine.handle("configure", json!({ "ai": ai_v1 })).await.unwrap();
        engine.handle("kick", json!({ "await": true })).await.unwrap();

        // Verify batching (>16 texts => 2 batches: 16 + 2), E5 "passage: " prefix, and Bearer auth.
        {
            let reqs = seen_requests.lock().unwrap();
            let batch_sizes: Vec<usize> = reqs
                .iter()
                .map(|(_, b)| b["input"].as_array().map_or(0, Vec::len))
                .collect();
            assert_eq!(batch_sizes, vec![16, 2], "18 passages must batch as 16 + 2");
            assert!(
                reqs[0].0.to_ascii_lowercase().contains("authorization: bearer sk-secret-embed-999"),
                "Authorization header must carry Bearer key"
            );
            assert!(
                reqs[0].1["input"][0].as_str().unwrap().starts_with("passage: "),
                "E5 model must prefix passages with 'passage: '"
            );
        }

        // Hybrid query with E5 "query: " prefix finds volcano memory via "magma" (zero keyword overlap).
        let search_ok = engine
            .handle(
                "search",
                json!({ "query": "magma", "scope": "global", "limit": 5 }),
            )
            .await
            .unwrap();
        assert_eq!(search_ok["mode"], "hybrid");
        assert_eq!(search_ok["results"][0]["id"], volcano_id);
        {
            let reqs = seen_requests.lock().unwrap();
            let last_input = reqs.last().unwrap().1["input"][0].as_str().unwrap();
            assert_eq!(last_input, "query: magma");
        }

        // A long note is cut: every part is embedded once, and it counts as done only then.
        let body = "A line of the long release log.\n".repeat(100);
        write_test_memory(&root, "global", None, "Release log", "history", &body);
        engine.handle("kick", json!({ "await": true })).await.unwrap();
        let sent = seen_requests.lock().unwrap().len();
        assert_eq!(seen_requests.lock().unwrap()[sent - 1].1["input"].as_array().unwrap().len(), 4, "whole note + 3 parts");
        let status = engine.handle("status", json!({})).await.unwrap();
        assert_eq!(status["vectors"], status["total"], "{status}");
        engine.handle("kick", json!({ "await": true })).await.unwrap();
        assert_eq!(seen_requests.lock().unwrap().len(), sent, "nothing is embedded twice");

        // Timeout fallback: slow query > timeoutMs falls back to keywords-only with exact reason.
        delay_ms.store(400, Ordering::Relaxed);
        let search_to = engine
            .handle(
                "search",
                json!({ "query": "volcano", "scope": "global", "limit": 5, "timeoutMs": 100 }),
            )
            .await
            .unwrap();
        assert_eq!(search_to["mode"], "text");
        assert_eq!(search_to["reason"], "embedding the query timed out after 0.1 s");
        assert_eq!(search_to["results"][0]["id"], volcano_id);
        delay_ms.store(0, Ordering::Relaxed);

        // Secret redaction on API error.
        fail_echo.store(true, Ordering::Relaxed);
        let search_err = engine
            .handle(
                "search",
                json!({ "query": "volcano", "scope": "global", "limit": 5 }),
            )
            .await
            .unwrap();
        assert_eq!(search_err["mode"], "text");
        let reason = search_err["reason"].as_str().unwrap();
        assert!(!reason.contains("sk-secret-embed-999"), "API key leaked in reason: {reason}");
        assert!(reason.contains("[REDACTED]"), "expected [REDACTED] in reason: {reason}");
        fail_echo.store(false, Ordering::Relaxed);

        // Switching API model updates embed-model.json and deletes previous model's vectors.
        let ai_v2 = json!({
            "memory": {
                "enabled": true,
                "embedding": {
                    "source": "api",
                    "api_url": api_url,
                    "api_model": "text-embedding-3-small",
                    "api_key": "sk-secret-embed-999"
                }
            }
        });
        engine.handle("configure", json!({ "ai": ai_v2 })).await.unwrap();
        engine.handle("kick", json!({ "await": true })).await.unwrap();
        let prev_model = format!("api:{api_url}#intfloat/e5-small-v2");
        let next_model = format!("api:{api_url}#text-embedding-3-small");
        let db = rusqlite::Connection::open(root.join("index.db")).unwrap();
        assert!(
            index::get_vectors(&db, &["global".to_owned()], &prev_model)
                .unwrap()
                .is_empty(),
            "old model vectors must be deleted on model switch"
        );
        assert_eq!(
            index::get_vectors(&db, &["global".to_owned()], &next_model)
                .unwrap()
                .len(),
            19
        );
        assert_eq!(
            index::get_chunks(&db, &["global".to_owned()], &next_model).unwrap().len(),
            3,
            "the long note is cut again for the new model"
        );
        let model_file = std::fs::read_to_string(root.join("embed-model.json")).unwrap();
        assert!(model_file.contains(&next_model));

        srv_task.abort();
        engine.shutdown().await;
    }
}
