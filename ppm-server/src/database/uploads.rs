use crate::{
    api::{self, Failure, Reply},
    Server,
};
use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::StatusCode,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::io::AsyncWriteExt;

const MAX_FILE: u64 = 128 << 20;
const MAX_TOTAL: u64 = 2 << 30;
const TTL: Duration = Duration::from_secs(3600);

#[derive(Default)]
pub(crate) struct Uploads {
    entries: Mutex<HashMap<String, (Instant, Arc<Upload>)>>,
    bytes: Arc<AtomicU64>,
    sweeper: tokio::sync::OnceCell<()>,
}

struct Reservation {
    bytes: Arc<AtomicU64>,
    size: u64,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.bytes.fetch_sub(self.size, Ordering::Relaxed);
    }
}

pub(super) struct Upload {
    pub file: std::fs::File,
    pub name: String,
    _reservation: Reservation,
}

#[derive(Deserialize)]
pub(super) struct Name {
    #[serde(default)]
    name: String,
}

pub(super) async fn save(
    State(s): State<Server>,
    Query(Name { name }): Query<Name>,
    body: Body,
) -> Reply {
    let bad = |m: &str| Failure(StatusCode::BAD_REQUEST, m.into());
    let large = |m: &str| Failure(StatusCode::PAYLOAD_TOO_LARGE, m.into());
    if name
        .trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
        .is_empty()
    {
        return Err(bad("The file needs a name"));
    }
    if name.encode_utf16().count() > 255 {
        return Err(bad("The file name is longer than 255 characters"));
    }
    if name.chars().any(|c| c.is_ascii_control()) {
        return Err(bad("The file name holds a control character"));
    }
    let io = |e: std::io::Error| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    let mut file = tokio::fs::File::from_std(tempfile::tempfile_in(s.home.as_path()).map_err(io)?);
    let mut reservation = Reservation {
        bytes: s.uploads.bytes.clone(),
        size: 0,
    };
    let mut chunks = body.into_data_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| bad("The upload was cancelled"))?;
        let n = chunk.len() as u64;
        if reservation.size + n > MAX_FILE {
            return Err(large("The file is larger than 128 MB"));
        }
        reservation.bytes.fetch_update(Ordering::Relaxed,Ordering::Relaxed,|used| (used+n<=MAX_TOTAL).then_some(used+n))
            .map_err(|_|large("Uploaded files already take 2,048 MB: remove some from the tab, and add this one again"))?;
        reservation.size += n;
        file.write_all(&chunk).await.map_err(io)?;
    }
    if reservation.size == 0 {
        return Err(bad("The file is empty"));
    }
    file.flush().await.map_err(io)?;
    let id = URL_SAFE_NO_PAD.encode(uuid::Uuid::new_v4().as_bytes());
    let file = file.into_std().await;
    let reply = api::ok(json!({"id":id,"name":name,"size":reservation.size}));
    s.uploads.entries.lock().unwrap().insert(
        id,
        (
            Instant::now(),
            Arc::new(Upload {
                file,
                name,
                _reservation: reservation,
            }),
        ),
    );
    s.uploads
        .sweeper
        .get_or_init(|| async {
            let weak = Arc::downgrade(&s.uploads);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(300)).await;
                    let Some(uploads) = weak.upgrade() else { break };
                    uploads.entries.lock().unwrap().retain(|_, (used, file)| {
                        Arc::strong_count(file) > 1 || used.elapsed() < TTL
                    });
                }
            });
        })
        .await;
    Ok(reply)
}

pub(super) async fn remove(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    s.uploads.entries.lock().unwrap().remove(&id);
    Ok(api::ok(Value::Null))
}

impl Uploads {
    pub(super) fn hold(&self, id: &str) -> Option<Arc<Upload>> {
        let mut entries = self.entries.lock().unwrap();
        let (time, upload) = entries.get_mut(id)?;
        *time = Instant::now();
        Some(upload.clone())
    }
}
