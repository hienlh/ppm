//! Background embedding queue (`src/services/memory/embedding/embed-queue.ts` in TS `b22b8718`).
//!
//! After a reconcile it finds active memories missing a vector for the current model (or holding a
//! stale revision) and embeds them in batches of `EMBED_BATCH_SIZE` (16), one batch at a time,
//! with a per-batch timeout (`EMBED_BATCH_TIMEOUT_MS` = 60 s). A model change recorded in
//! `<memory-root>/embed-model.json` deletes the previous model's vectors so two models are never
//! mixed.

use super::{
    bounded,
    embedder::{ActiveEmbedder, EmbedKind, EMBEDDING_OFF_REASON, EMBED_BATCH_SIZE, EMBED_BATCH_TIMEOUT_MS},
    index::{self, IndexRow},
    store,
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Mutex;

const MODEL_FILE: &str = "embed-model.json";
/// Batches that may fail one after another before a run gives up: the source is down, not one batch bad.
const FAILED_BATCHES_IN_A_ROW: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EmbedQueueStatus {
    pub model: Option<String>,
    pub vectors: i64,
    pub total: i64,
    pub running: bool,
    pub reason: Option<String>,
    /// Notes the last run left without a vector because their file was not the indexed one.
    pub skipped: i64,
}

impl EmbedQueueStatus {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "model": self.model,
            "vectors": self.vectors,
            "total": self.total,
            "running": self.running,
            "reason": self.reason,
            "skipped": self.skipped,
        })
    }
}

enum PendingKeys {
    All,
    Some(HashSet<String>),
}

struct QueueState {
    running: bool,
    reason: Option<String>,
    pending: Option<PendingKeys>,
    draining: bool,
    last_error_logged: Option<String>,
    skipped: i64,
}

type EmbedderProvider = Arc<dyn Fn() -> Option<ActiveEmbedder> + Send + Sync>;
type StatusSink = Arc<dyn Fn(EmbedQueueStatus) + Send + Sync>;

pub(crate) struct EmbedQueue {
    root: PathBuf,
    embedder: EmbedderProvider,
    timeout_ms: u64,
    on_change: Option<StatusSink>,
    state: Arc<Mutex<QueueState>>,
}

impl EmbedQueue {
    pub(crate) fn new(
        root: PathBuf,
        embedder: EmbedderProvider,
        timeout_ms: Option<u64>,
        on_change: Option<StatusSink>,
    ) -> Arc<Self> {
        Arc::new(Self {
            root,
            embedder,
            timeout_ms: timeout_ms.unwrap_or(EMBED_BATCH_TIMEOUT_MS),
            on_change,
            state: Arc::new(Mutex::new(QueueState {
                running: false,
                reason: None,
                pending: None,
                draining: false,
                last_error_logged: None,
                skipped: 0,
            })),
        })
    }

    pub(crate) fn keys_for(&self, project_key: Option<&str>) -> Vec<String> {
        match project_key.filter(|k| !k.is_empty()) {
            Some("global") => vec!["global".to_owned()],
            Some(k) => vec![k.to_owned(), "global".to_owned()],
            None => index::all_project_keys(&self.root),
        }
    }

    pub(crate) async fn status(&self, project_key: Option<&str>) -> EmbedQueueStatus {
        let embedder = (self.embedder)();
        let model = embedder.as_ref().map(|e| e.model().to_owned());
        let (running, reason, skipped) = {
            let st = self.state.lock().await;
            let r = if embedder.is_some() {
                st.reason.clone()
            } else {
                Some(EMBEDDING_OFF_REASON.to_owned())
            };
            (st.running, r, st.skipped)
        };
        let keys = self.keys_for(project_key);
        let root = self.root.clone();
        let model_q = model.clone();
        let (total, vectors) = tokio::task::spawn_blocking(move || {
            let index_path = root.join("index.db");
            if !index_path.is_file() {
                return (0i64, 0i64);
            }
            let Ok(db) = Connection::open_with_flags(&index_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            else {
                return (0, 0);
            };
            let _ = db.busy_timeout(Duration::from_secs(5));
            let rows = index::list_active(&db, &keys).unwrap_or_default();
            let total = rows.len() as i64;
            let Some(m) = model_q.as_deref() else {
                return (total, 0);
            };
            let have: HashMap<(String, String), String> = index::get_vectors(&db, &keys, m)
                .unwrap_or_default()
                .into_iter()
                .map(|v| ((v.project_key, v.id), v.revision))
                .collect();
            let cut = index::chunked(&db, &keys, m).unwrap_or_default();
            let count = rows
                .iter()
                .filter(|r| {
                    let k = (r.project_key.clone(), r.id.clone());
                    have.get(&k) == Some(&r.revision) && cut.get(&k) == Some(&r.revision)
                })
                .count() as i64;
            (total, count)
        })
        .await
        .unwrap_or((0, 0));

        EmbedQueueStatus {
            model,
            vectors,
            total,
            running,
            reason,
            skipped,
        }
    }

    async fn emit(&self) {
        if let Some(sink) = &self.on_change {
            let st = self.status(None).await;
            sink(st);
        }
    }

    async fn set_reason(&self, next: Option<String>) {
        let mut st = self.state.lock().await;
        if let Some(msg) = next.as_ref() {
            if st.last_error_logged.as_deref() != Some(msg.as_str()) {
                log_warn!("memory-embed-queue", "memory embedding: {msg}");
                st.last_error_logged = Some(msg.clone());
            }
        } else {
            st.last_error_logged = None;
        }
        st.reason = next;
    }

    /// Kicks background embedding for `project_key` (plus global), or every folder when `None`.
    /// Returns a handle that resolves when this drain finishes (for tests/awaiting); callers that
    /// want fire-and-forget simply ignore or spawn it.
    pub(crate) async fn kick(self: &Arc<Self>, project_key: Option<String>) {
        let should_start = {
            let mut st = self.state.lock().await;
            match project_key.filter(|k| !k.is_empty()) {
                None => st.pending = Some(PendingKeys::All),
                Some(k) => match &mut st.pending {
                    Some(PendingKeys::All) => {}
                    Some(PendingKeys::Some(set)) => {
                        for key in self.keys_for(Some(&k)) {
                            set.insert(key);
                        }
                    }
                    None => {
                        let mut set = HashSet::new();
                        for key in self.keys_for(Some(&k)) {
                            set.insert(key);
                        }
                        st.pending = Some(PendingKeys::Some(set));
                    }
                },
            }
            if st.draining {
                false
            } else {
                st.draining = true;
                true
            }
        };
        if !should_start {
            return;
        }
        self.drain().await;
    }

    async fn drain(self: &Arc<Self>) {
        {
            let mut st = self.state.lock().await;
            st.running = true;
        }
        self.emit().await;
        loop {
            let next = {
                let mut st = self.state.lock().await;
                st.pending.take()
            };
            let Some(asked) = next else {
                break;
            };
            let keys = match asked {
                PendingKeys::All => self.keys_for(None),
                PendingKeys::Some(set) => set.into_iter().collect(),
            };
            if let Err(err) = self.run_once(keys).await {
                self.set_reason(Some(err)).await;
            }
        }
        {
            let mut st = self.state.lock().await;
            st.running = false;
            st.draining = false;
        }
        self.emit().await;
    }

    async fn run_once(&self, keys: Vec<String>) -> Result<(), String> {
        let Some(embedder) = (self.embedder)() else {
            let mut st = self.state.lock().await;
            st.reason = Some(EMBEDDING_OFF_REASON.to_owned());
            return Ok(());
        };
        let model = embedder.model().to_owned();
        let root = self.root.clone();
        let model_for_prep = model.clone();
        let todo: Vec<(IndexRow, bool)> = tokio::task::spawn_blocking(move || -> Result<Vec<(IndexRow, bool)>, String> {
            index::reconcile(&root).map_err(|e| e.to_string())?;
            adopt_model(&root, &model_for_prep)?;
            let db = Connection::open_with_flags(
                root.join("index.db"),
                OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .map_err(|e| e.to_string())?;
            let _ = db.busy_timeout(Duration::from_secs(5));
            let rows = index::list_active(&db, &keys).map_err(|e| e.to_string())?;
            let have: HashMap<(String, String), String> = index::get_vectors(&db, &keys, &model_for_prep)
                .map_err(|e| e.to_string())?
                .into_iter()
                .map(|v| ((v.project_key, v.id), v.revision))
                .collect();
            let cut = index::chunked(&db, &keys, &model_for_prep).map_err(|e| e.to_string())?;
            Ok(rows
                .into_iter()
                .filter_map(|r| {
                    let k = (r.project_key.clone(), r.id.clone());
                    let head = have.get(&k) != Some(&r.revision);
                    (head || cut.get(&k) != Some(&r.revision)).then_some((r, head))
                })
                .collect())
        })
        .await
        .map_err(|e| e.to_string())??;

        let mut skipped: Vec<String> = Vec::new();
        let mut failed = None;
        let mut failed_in_a_row = 0;
        for batch in todo.chunks(EMBED_BATCH_SIZE) {
            let batch_owned = batch.to_vec();
            let (items, unread) = tokio::task::spawn_blocking(move || read_items(batch_owned))
                .await
                .map_err(|e| e.to_string())?;
            skipped.extend(unread);
            if items.is_empty() {
                continue;
            }
            match self.embed_batch(&embedder, items).await {
                Ok(()) => failed_in_a_row = 0,
                Err(err) => {
                    log_warn!("memory-embed-queue", "memory embedding batch failed: {err}");
                    failed = Some(err);
                    failed_in_a_row += 1;
                    if failed_in_a_row == FAILED_BATCHES_IN_A_ROW {
                        break;
                    }
                }
            }
            self.emit().await;
            tokio::task::yield_now().await;
        }
        if !skipped.is_empty() {
            log_warn!(
                "memory-embed-queue",
                "memory embedding skipped {} notes whose file is not the indexed one: {}",
                skipped.len(),
                skipped.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
            );
        }
        self.state.lock().await.skipped = skipped.len() as i64;
        match failed {
            Some(err) => Err(err),
            None => {
                self.set_reason(None).await;
                Ok(())
            }
        }
    }

    async fn embed_batch(&self, embedder: &ActiveEmbedder, items: Vec<Item>) -> Result<(), String> {
        // One list for the batch: each note's whole text (when it needs a vector), then its parts.
        let texts: Vec<String> = items
            .iter()
            .flat_map(|i| {
                i.head
                    .clone()
                    .into_iter()
                    .chain(i.parts.iter().map(|(_, part)| format!("{}\n\n{part}", i.name)))
            })
            .collect();
        let timeout_ms = self.timeout_ms;
        let mut vectors = Vec::with_capacity(texts.len());
        for some in texts.chunks(EMBED_BATCH_SIZE) {
            let got = tokio::time::timeout(
                Duration::from_millis(timeout_ms),
                embedder.embed(some, EmbedKind::Passage),
            )
            .await
            .map_err(|_| {
                format!(
                    "embedding batch timed out after {} s",
                    (timeout_ms as f64) / 1000.0
                )
            })??;
            if got.len() != some.len() {
                return Err(format!(
                    "embedding source answered {} vectors for {} texts",
                    got.len(),
                    some.len()
                ));
            }
            vectors.extend(got);
        }
        let root = self.root.clone();
        let model_save = embedder.model().to_owned();
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            let mut vectors = vectors.into_iter();
            for item in items {
                let row = item.row;
                if item.head.is_some() {
                    let vector = vectors.next().unwrap_or_default();
                    index::put_vector(&root, &row.project_key, &row.id, &row.scope, &model_save, &row.revision, &vector)
                        .map_err(|e| e.to_string())?;
                }
                let parts: Vec<_> = item
                    .parts
                    .into_iter()
                    .zip(vectors.by_ref())
                    .map(|((offset, text), vector)| (offset, text, vector))
                    .collect();
                index::put_chunks(&root, &row.project_key, &row.id, &model_save, &row.revision, &parts)
                    .map_err(|e| e.to_string())?;
            }
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())??;
        Ok(())
    }
}

/// Drops stored vectors of the previous model recorded beside `index.db` when the model changes.
pub(crate) fn adopt_model(root: &Path, model: &str) -> Result<usize, String> {
    fs::create_dir_all(root).map_err(|e| e.to_string())?;
    let file = root.join(MODEL_FILE);
    let previous = fs::read_to_string(&file)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v["model"].as_str().map(str::to_owned));
    if previous.as_deref() == Some(model) {
        return Ok(0);
    }
    let mut removed = 0usize;
    if let Some(prev) = previous {
        removed = index::delete_vectors_by_model(root, &prev).map_err(|e| e.to_string())?;
        log_info!("memory-embed-queue", "memory embedding model changed from {prev} to {model}; dropped {removed} vectors"
        );
    }
    let tmp = root.join(format!("{MODEL_FILE}.{}.tmp", std::process::id()));
    fs::write(&tmp, format!("{}\n", json!({ "model": model }))).map_err(|e| e.to_string())?;
    fs::rename(&tmp, &file).map_err(|e| e.to_string())?;
    Ok(removed)
}

/// Characters of one part of a long note: about 400 tokens of mixed Vietnamese and English, under the model's 512.
const CHUNK_CHARS: usize = 1_200;

/// Cuts a body that one vector cannot hold into parts that end at a line (or a space) where possible,
/// each with its start in UTF-16 units. A body that fits gives none.
fn chunks(body: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let (mut rest, mut offset) = (body, 0);
    while let Some((end, _)) = rest.char_indices().nth(CHUNK_CHARS) {
        let window = &rest[..end];
        let cut = window
            .rfind('\n')
            .filter(|&i| i >= end / 2)
            .or_else(|| window.rfind(' ').filter(|&i| i >= end / 2))
            .map_or(end, |i| i + 1);
        out.push((offset, &rest[..cut]));
        offset += rest[..cut].encode_utf16().count();
        rest = &rest[cut..];
    }
    if !out.is_empty() && !rest.is_empty() {
        out.push((offset, rest));
    }
    out
}

/// One note to embed: its whole text (when its vector is missing) and its parts.
struct Item {
    row: IndexRow,
    head: Option<String>,
    name: String,
    parts: Vec<(usize, String)>,
}

/// The notes of a batch that can be read, and the ids of those that cannot.
fn read_items(batch: Vec<(IndexRow, bool)>) -> (Vec<Item>, Vec<String>) {
    let (mut items, mut unread) = (Vec::new(), Vec::new());
    for (row, head) in batch {
        let id = row.id.clone();
        match read_item(row, head) {
            Some(item) => items.push(item),
            None => unread.push(id),
        }
    }
    (items, unread)
}

/// `None` when the file is gone or has changed since it was indexed.
fn read_item(row: IndexRow, head: bool) -> Option<Item> {
    let path = Path::new(&row.path);
    let (file, meta) = bounded::open_regular(path).ok().flatten()?;
    let text = bounded::read_bounded(file, &meta).ok()?;
    let scope = if row.scope == "global" { "global" } else { "project" };
    let record = store::parse(&text, &row.id, scope);
    if record.revision != row.revision {
        return None;
    }
    let head = head.then(|| format!("{}\n{}\n\n{}", record.name, record.description, record.body).trim().to_owned());
    let parts = chunks(&record.body).into_iter().map(|(at, part)| (at, part.to_owned())).collect();
    Some(Item { row, head, name: record.name, parts })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_body_is_cut_at_line_ends_with_positions_memory_read_understands() {
        assert!(chunks("short").is_empty());
        let body = (0..200).map(|i| format!("dòng {i:03} 😀 ghi chú dài.")).collect::<Vec<_>>().join("\n");
        let parts = chunks(&body);
        assert!(parts.len() > 2);
        assert_eq!(parts.iter().map(|p| p.1).collect::<String>(), body);
        let units: Vec<u16> = body.encode_utf16().collect();
        for (offset, text) in &parts {
            assert!(text.chars().count() <= CHUNK_CHARS);
            assert!(String::from_utf16(&units[*offset..]).unwrap().starts_with(text));
        }
        assert!(parts[..parts.len() - 1].iter().all(|p| p.1.ends_with('\n')));
    }
}
