use crate::{
    api::{self, Failure, Reply},
    Server,
};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::watch;

const TTL: Duration = Duration::from_secs(3600);
const GONE: &str =
    "This job is gone: a job is kept for an hour after it ends, and not past a restart of PPM";

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(crate) struct Output {
    pub name: String,
    pub size: u64,
    pub path: PathBuf,
    pub content_type: &'static str,
}

pub(crate) struct Job {
    id: String,
    kind: &'static str,
    pub items: Vec<Value>,
    state: &'static str,
    messages: Vec<Value>,
    omitted: usize,
    pub files: Vec<Output>,
    pub directory: Option<tempfile::TempDir>,
    pub stop: watch::Sender<bool>,
    started: u64,
    ended: Option<u64>,
}

impl Job {
    pub fn message(&mut self, level: &str, text: &str) {
        if self.messages.len() < 2000 {
            self.messages
                .push(json!({"level":level,"text":text,"time":now()}));
        } else {
            self.omitted += 1;
        }
    }
    fn status(&self, since: usize) -> Value {
        json!({"id":self.id,"kind":self.kind,"state":self.state,"items":self.items,
            "messages":self.messages[since.min(self.messages.len())..],"messageCount":self.messages.len(),
            "files":self.files.iter().map(|f|json!({"name":f.name,"size":f.size})).collect::<Vec<_>>(),
            "startedAt":self.started,"endedAt":self.ended})
    }
}

type Handle = Arc<Mutex<Job>>;

#[derive(Default)]
pub(crate) struct Jobs(Mutex<HashMap<String, Handle>>);

impl Jobs {
    pub fn start(
        &self,
        kind: &'static str,
        pairs: &[(String, String)],
    ) -> Result<(String, Handle), Failure> {
        let mut map = self.0.lock().unwrap();
        if map
            .values()
            .filter(|job| job.lock().unwrap().ended.is_none())
            .count()
            >= 4
        {
            return Err(Failure(
                StatusCode::TOO_MANY_REQUESTS,
                "4 import/export jobs are already running. Run again once one has finished.".into(),
            ));
        }
        let mut bytes = [0; 16];
        SystemRandom::new()
            .fill(&mut bytes)
            .expect("system randomness");
        let id = URL_SAFE_NO_PAD.encode(bytes);
        let job = Arc::new(Mutex::new(Job {
            id:id.clone(),kind,items:pairs.iter().map(|(source,target)|json!({"source":source,"target":target,"state":"queued","rowsRead":0,"rowsWritten":0})).collect(),
            state:"running",messages:vec![],omitted:0,files:vec![],directory:None,stop:watch::channel(false).0,started:now(),ended:None,
        }));
        map.insert(id.clone(), job.clone());
        Ok((id, job))
    }
    fn get(&self, id: &str) -> Result<Handle, Failure> {
        self.0
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| Failure(StatusCode::NOT_FOUND, GONE.into()))
    }
    pub fn finish(self: &Arc<Self>, handle: &Handle, state: &'static str) {
        let id = {
            let mut j = handle.lock().unwrap();
            if j.ended.is_some() {
                return;
            }
            if j.omitted > 0 {
                let n = j.omitted.to_string();
                let number = n
                    .as_bytes()
                    .rchunks(3)
                    .rev()
                    .map(|c| std::str::from_utf8(c).unwrap())
                    .collect::<Vec<_>>()
                    .join(",");
                j.messages.push(json!({"level":"warning","text":format!("{number} more messages were left out"),"time":now()}));
            }
            j.state = state;
            j.ended = Some(now());
            j.id.clone()
        };
        let jobs = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep(TTL).await;
            if let Some(jobs) = jobs.upgrade() {
                jobs.0.lock().unwrap().remove(&id);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn jobs_limit_concurrency_and_page_final_messages() {
        let jobs = Arc::new(Jobs::default());
        let items = vec![("source".into(), "target".into())];
        let mut handles = Vec::new();
        for _ in 0..4 {
            handles.push(jobs.start("import", &items).ok().unwrap().1);
        }
        assert_eq!(
            jobs.start("export", &items).err().unwrap().0,
            StatusCode::TOO_MANY_REQUESTS
        );
        let job = &handles[0];
        {
            let mut state = job.lock().unwrap();
            assert_eq!(state.status(0)["items"][0]["state"], "queued");
            for _ in 0..3001 {
                state.message("info", "row");
            }
        }
        jobs.finish(job, "done");
        jobs.finish(job, "stopped");
        let result = job.lock().unwrap().status(2000);
        assert_eq!(result["state"], "done");
        assert_eq!(result["messageCount"], 2001);
        assert_eq!(
            result["messages"][0]["text"],
            "1,001 more messages were left out"
        );
        assert!(jobs.start("export", &items).is_ok());
    }
}

pub(crate) async fn status(
    State(s): State<Server>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Reply {
    let job = s.impexp_jobs.get(&id)?;
    let since = q
        .get("since")
        .and_then(|s| s.trim().parse::<f64>().ok())
        .unwrap_or(0.) as usize;
    let data = job.lock().unwrap().status(since);
    Ok(api::ok(data))
}
pub(crate) async fn stop(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    let job = s.impexp_jobs.get(&id)?;
    let j = job.lock().unwrap();
    if j.ended.is_none() {
        j.stop.send_replace(true);
    }
    Ok(api::ok(j.status(0)))
}
pub(crate) async fn download(
    State(s): State<Server>,
    Path(id): Path<String>,
    body: Bytes,
) -> Reply {
    let job = s.impexp_jobs.get(&id)?;
    let body: Value =
        serde_json::from_slice(&body).map_err(|_| api::bad("Request body must be JSON"))?;
    let (path, name, content_type) = {
        let j = job.lock().unwrap();
        let f = j
            .files
            .iter()
            .find(|f| Some(f.name.as_str()) == body["name"].as_str())
            .ok_or_else(|| Failure(StatusCode::NOT_FOUND, "This job wrote no such file".into()))?;
        (f.path.clone(), f.name.clone(), f.content_type)
    };
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let ticket = super::super::export_routes::file_ticket(file, name.clone(), content_type);
    Ok(api::ok(json!({"ticket":ticket,"fileName":name})))
}
