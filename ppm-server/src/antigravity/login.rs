use super::{accounts, command};
use crate::{api, Server};
use axum::{
    body::Bytes,
    extract::{Path, State},
    routing::{delete, get, post},
    Router,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::PathBuf,
    process::Stdio,
    sync::{LazyLock, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, oneshot, watch},
};

type Submit = (String, oneshot::Sender<Value>);
#[derive(Clone)]
struct Flow {
    submit: mpsc::Sender<Submit>,
    status: watch::Receiver<Value>,
}
type Key = (PathBuf, String);
static FLOWS: LazyLock<Mutex<HashMap<Key, Flow>>> = LazyLock::new(Default::default);

pub(super) fn routes() -> Router<Server> {
    Router::new()
        .route("/api/antigravity-accounts/login", post(start))
        .route("/api/antigravity-accounts/login/{id}/status", get(status))
        .route(
            "/api/antigravity-accounts/login/{id}/callback",
            post(callback),
        )
        .route("/api/antigravity-accounts/login/{id}", delete(cancel))
}

fn flow(s: &Server, id: String) -> Option<Flow> {
    FLOWS
        .lock()
        .unwrap()
        .get(&(s.home.to_path_buf(), id))
        .cloned()
}
async fn status(State(s): State<Server>, Path(id): Path<String>) -> api::Reply {
    Ok(api::ok(
        flow(&s, id)
            .map(|f| f.status.borrow().clone())
            .unwrap_or_else(|| error("No pending login for that id")),
    ))
}
async fn cancel(State(s): State<Server>, Path(id): Path<String>) -> api::Reply {
    FLOWS.lock().unwrap().remove(&(s.home.to_path_buf(), id));
    Ok(api::ok(json!({"cancelled":true})))
}
fn error(msg: &str) -> Value {
    json!({"state":"error","error":msg})
}
async fn callback(State(s): State<Server>, Path(id): Path<String>, body: Bytes) -> api::Reply {
    let data: Value = serde_json::from_slice(&body).unwrap_or_default();
    let code = data["code"]
        .as_str()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| api::bad("code is required"))?;
    let f = flow(&s, id)
        .ok_or_else(|| api::bad("No pending Antigravity login found. Start a new login."))?;
    let mut result = f.status.borrow().clone();
    if result["state"] == "pending" {
        let (tx, rx) = oneshot::channel();
        if f.submit.try_send((code.to_owned(), tx)).is_ok() {
            result = rx.await.unwrap_or_else(|_| f.status.borrow().clone());
        }
    }
    match result["state"].as_str() {
        Some("done") => Ok(api::ok(result)),
        Some("error") => Err(api::bad(result["error"].as_str().unwrap_or_default())),
        _ => Err(api::Failure(
            axum::http::StatusCode::CONFLICT,
            "Login code submission is still pending".into(),
        )),
    }
}

async fn drain(mut stream: impl AsyncRead + Unpin, tx: mpsc::Sender<Vec<u8>>) {
    let mut buf = [0; 4096];
    while let Ok(n) = stream.read(&mut buf).await {
        if n == 0 || tx.send(buf[..n].to_vec()).await.is_err() {
            break;
        }
    }
}
async fn start(State(s): State<Server>, body: Bytes) -> api::Reply {
    let data: Value = serde_json::from_slice(&body).unwrap_or_default();
    for key in ["label", "accountId"] {
        if data.get(key).is_some_and(|v| !v.is_string()) {
            return Err(api::bad(format!("{key} must be a string")));
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    let mut account = id.clone();
    let mut home = s.home.join("antigravity-accounts").join(&account);
    let mut prior = None;
    if let Some(existing) = data["accountId"].as_str().filter(|v| !v.is_empty()) {
        if existing == "default" {
            return Err(api::bad("Cannot re-login the default ambient account (~/.gemini). Sign in via Antigravity Desktop or add a new account."));
        }
        account = existing.to_owned();
        let wanted = account.clone();
        let row = api::db(s.clone(), move |db| {
            accounts(db)?
                .into_iter()
                .find(|v| v["id"] == wanted)
                .ok_or_else(|| api::bad("Account not found"))
        })
        .await?;
        home=PathBuf::from(row["home"].as_str().filter(|v|!v.is_empty()).ok_or_else(||api::bad("Cannot sign in again on an ambient account without an isolated home directory."))?);
        prior = Some(row);
    }
    let label = data["label"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(String::from);
    let mut cmd = command(home.to_str().unwrap_or_default()).ok_or_else(|| {
        api::bad("Antigravity CLI (agy) not found. Install Antigravity CLI first.")
    })?;
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&home)
        .map_err(|e| api::bad(e.to_string()))?;
    let mut child = cmd
        .args(["acp", "--login"])
        .env("BROWSER", "echo")
        .env("DISPLAY", "")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| api::bad(e.to_string()))?;
    let (tx, mut output) = mpsc::channel(8);
    tokio::spawn(drain(child.stdout.take().unwrap(), tx.clone()));
    tokio::spawn(drain(child.stderr.take().unwrap(), tx));
    let mut buffer = Vec::new();
    let url = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(chunk) = output.recv().await {
            buffer.extend(chunk);
            if buffer.len() > 65536 {
                buffer.drain(..buffer.len() - 65536);
            }
            let text = String::from_utf8_lossy(&buffer);
            if let Some(i) = text.find("https://accounts.google.com/o/oauth2/") {
                return Ok(text[i..].split_whitespace().next().unwrap().to_owned());
            }
        }
        Err(api::bad(
            String::from_utf8_lossy(&buffer).trim().to_string(),
        ))
    })
    .await
    .unwrap_or_else(|_| {
        Err(api::bad(
            "Timed out waiting for Google OAuth URL from agy acp --login.",
        ))
    });
    let url = match url {
        Ok(url) => url,
        Err(e) => {
            if prior.is_none() {
                let _ = std::fs::remove_dir_all(home);
            }
            return Err(e);
        }
    };
    let (submit, mut submissions) = mpsc::channel::<Submit>(1);
    let (updates, status) = watch::channel(json!({"state":"pending"}));
    let key = (s.home.to_path_buf(), id.clone());
    FLOWS
        .lock()
        .unwrap()
        .insert(key.clone(), Flow { submit, status });
    tokio::spawn(async move {
        let submitted = tokio::time::timeout(Duration::from_secs(600), submissions.recv()).await;
        submissions.close();
        let is_new = prior.is_none();
        let mut reply = None;
        let result = if let Ok(Some((code, tx))) = submitted {
            reply = Some(tx);
            let mut stdin = child.stdin.take().unwrap();
            let _ = stdin.write_all(format!("{code}\n").as_bytes()).await;
            drop(stdin);
            let drain_output = async {
                while let Some(chunk) = output.recv().await {
                    buffer.extend(chunk);
                    if buffer.len() > 4096 {
                        buffer.drain(..buffer.len() - 4096);
                    }
                }
                child.wait().await
            };
            match tokio::time::timeout(Duration::from_secs(30), drain_output).await {
                Ok(Ok(status))
                    if status.success()
                        && home.join(".gemini/jetski-standalone-oauth-token").is_file() =>
                {
                    let title = label
                        .or_else(|| prior.as_ref()?.get("label")?.as_str().map(String::from))
                        .unwrap_or_else(|| "Google Account".into());
                    let path = home.to_string_lossy().into_owned();
                    match api::db(s,move|db|{
                        accounts(db)?;
                        db.execute("INSERT INTO antigravity_accounts(id,label,home) VALUES(?,?,?) ON CONFLICT(id) DO UPDATE SET label=excluded.label",rusqlite::params![account,title,path])?;
                        Ok(accounts(db)?.into_iter().find(|v|v["id"]==account).unwrap())
                    }).await {Ok(row)=>json!({"state":"done","account":row}),Err(e)=>error(&e.1)}
                }
                Ok(Ok(status)) if status.success() => {
                    error("Login finished but no OAuth token was saved.")
                }
                Ok(_) => {
                    let text = String::from_utf8_lossy(&buffer);
                    error(
                        text.split("Couldn't sign in:")
                            .last()
                            .unwrap_or_default()
                            .trim(),
                    )
                }
                Err(_) => error("Timed out waiting for token exchange"),
            }
        } else {
            error("Login timed out")
        };
        drop(child);
        if is_new && result["state"] != "done" {
            let _ = std::fs::remove_dir_all(home);
        }
        updates.send_replace(result.clone());
        if let Some(tx) = reply {
            let _ = tx.send(result);
        }
        tokio::time::sleep(Duration::from_secs(120)).await;
        FLOWS.lock().unwrap().remove(&key);
    });
    Ok(api::ok(json!({"id":id,"authUrl":url})))
}
