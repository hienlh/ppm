use super::{
    accounts, clear_auth_failure,
    connection::{agy_command, has_oauth_token, stop_managed_language_server_wait},
    get_account, update_account_meta, usage,
};
use crate::{api, Server};
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Router,
};
#[cfg(not(windows))]
use crate::platform::{terminate_pid, ProcessId};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::PathBuf,
    process::Stdio,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, oneshot},
};

type Submit = (String, oneshot::Sender<Value>);

struct FlowInner {
    status: Value,
    submitting: bool,
    cancel_tx: Option<oneshot::Sender<()>>,
    #[cfg(not(windows))]
    pid: Option<u32>,
    #[cfg(windows)]
    tree: Option<Arc<Mutex<crate::win_proc_tree::CliProcessTree>>>,
    home: PathBuf,
    relogin: bool,
}

#[derive(Clone)]
struct Flow {
    submit: mpsc::Sender<Submit>,
    inner: Arc<Mutex<FlowInner>>,
}

type Key = (PathBuf, String);
static FLOWS: LazyLock<Mutex<HashMap<Key, Flow>>> = LazyLock::new(Default::default);

#[cfg(test)]
#[path = "login-tests.rs"]
mod tests;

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

fn no_store(mut res: Response) -> Response {
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

fn error(msg: &str) -> Value {
    json!({"state":"error","error":msg})
}

fn truncate_login_error(raw: &str) -> String {
    let clean = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = clean.chars();
    let head: String = chars.by_ref().take(240).collect();
    if chars.next().is_some() {
        let short: String = head.chars().take(237).collect();
        format!("{short}...")
    } else {
        head
    }
}

/// Relative names of the files agy left under an account's `.gemini` folder (at most 3 levels deep, 40 names).
/// Only names: a token file's contents must never reach a log or an error message.
fn home_file_names(home: &std::path::Path) -> Vec<String> {
    fn walk(root: &std::path::Path, dir: &std::path::Path, depth: usize, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            if out.len() >= 40 {
                return;
            }
            let path = e.path();
            let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir {
                if depth < 3 {
                    walk(root, &path, depth + 1, out);
                }
            } else if let Ok(rel) = path.strip_prefix(root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let mut out = Vec::new();
    walk(home, &home.join(".gemini"), 1, &mut out);
    out
}

fn no_token_message(names: &[String]) -> String {
    if names.is_empty() {
        "Login finished but no OAuth token was saved (agy wrote no files).".into()
    } else {
        let shown: Vec<&str> = names.iter().take(8).map(String::as_str).collect();
        truncate_login_error(&format!(
            "Login finished but no OAuth token was saved. agy wrote: {}",
            shown.join(", ")
        ))
    }
}

fn tail_chars(s: &str, max: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    chars[chars.len().saturating_sub(max)..].iter().collect()
}

fn flow(s: &Server, id: &str) -> Option<Flow> {
    FLOWS
        .lock()
        .unwrap()
        .get(&(s.home.to_path_buf(), id.to_owned()))
        .cloned()
}

#[cfg(not(windows))]
fn kill_pid(pid: Option<u32>) {
    if let Some(p) = pid.and_then(ProcessId::from_u32) {
        let _ = terminate_pid(p);
    }
}

async fn status(State(s): State<Server>, Path(id): Path<String>) -> Response {
    let payload = flow(&s, &id)
        .map(|f| f.inner.lock().unwrap().status.clone())
        .unwrap_or_else(|| error("No pending login for that id"));
    no_store(api::ok(payload).into_response())
}

async fn cancel(State(s): State<Server>, Path(id): Path<String>) -> api::Reply {
    let key = (s.home.to_path_buf(), id);
    let mut map = FLOWS.lock().unwrap();
    if let Some(entry) = map.get(&key) {
        let mut inner = entry.inner.lock().unwrap();
        if inner.submitting {
            return Ok(api::ok(json!({"cancelled":true})));
        }
        #[cfg(not(windows))]
        let pid = inner.pid.take();
        #[cfg(windows)]
        let tree = inner.tree.take();
        let cancel_tx = inner.cancel_tx.take();
        let remove_home = inner.status["state"] != "done"
            && !inner.relogin
            && !inner.home.as_os_str().is_empty();
        let home = inner.home.clone();
        drop(inner);
        map.remove(&key);
        drop(map);
        if let Some(tx) = cancel_tx {
            let _ = tx.send(());
        }
        #[cfg(windows)]
        if let Some(t) = tree {
            t.lock().unwrap().terminate();
        }
        #[cfg(not(windows))]
        kill_pid(pid);
        if remove_home {
            let _ = std::fs::remove_dir_all(home);
        }
    }
    Ok(api::ok(json!({"cancelled":true})))
}

async fn callback(State(s): State<Server>, Path(id): Path<String>, body: Bytes) -> Response {
    let data: Value = serde_json::from_slice(&body).unwrap_or_default();
    let Some(code) = data["code"]
        .as_str()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    else {
        return no_store(api::bad("code is required").into_response());
    };
    let Some(f) = flow(&s, &id) else {
        return no_store(
            api::bad("No pending Antigravity login found. Start a new login.").into_response(),
        );
    };

    let rx = {
        let mut inner = f.inner.lock().unwrap();
        if inner.status["state"] != "pending" {
            let settled = inner.status.clone();
            return no_store(callback_response(settled));
        }
        if inner.submitting {
            return no_store(
                api::Failure(
                    StatusCode::CONFLICT,
                    "Login code submission is still pending".into(),
                )
                .into_response(),
            );
        }
        inner.submitting = true;
        let (tx, rx) = oneshot::channel();
        if f.submit.try_send((code.to_owned(), tx)).is_err() {
            inner.submitting = false;
            let settled = inner.status.clone();
            return no_store(callback_response(settled));
        }
        rx
    };

    let result = rx
        .await
        .unwrap_or_else(|_| f.inner.lock().unwrap().status.clone());
    no_store(callback_response(result))
}

fn callback_response(result: Value) -> Response {
    match result["state"].as_str() {
        Some("done") => api::ok(result).into_response(),
        Some("error") => api::bad(result["error"].as_str().unwrap_or_default()).into_response(),
        _ => api::Failure(
            StatusCode::CONFLICT,
            "Login code submission is still pending".into(),
        )
        .into_response(),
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

async fn start(State(s): State<Server>, body: Bytes) -> Response {
    let data: Value = serde_json::from_slice(&body).unwrap_or_default();
    for key in ["label", "accountId"] {
        if data.get(key).is_some_and(|v| !v.is_string()) {
            return api::bad(format!("{key} must be a string")).into_response();
        }
    }
    if data["accountId"].as_str() == Some("default") {
        return api::bad("Cannot re-login the default ambient account (~/.gemini). Sign in via Antigravity Desktop or add a new account.").into_response();
    }

    let reply = start_inner(s, data).await;
    no_store(match reply {
        Ok(ok) => ok.into_response(),
        Err(err) => err.into_response(),
    })
}

async fn start_inner(s: Server, data: Value) -> api::Reply {
    let id = uuid::Uuid::new_v4().to_string();
    let mut account = id.clone();
    let mut home = s.home.join("antigravity-accounts").join(&account);
    let mut prior = None;
    if let Some(existing) = data["accountId"].as_str().filter(|v| !v.is_empty()) {
        account = existing.to_owned();
        let wanted = account.clone();
        let row = api::db(s.clone(), move |db| {
            accounts(db)?
                .into_iter()
                .find(|v| v["id"] == wanted)
                .ok_or_else(|| api::bad("Account not found"))
        })
        .await?;
        let existing_home = row["home"]
            .as_str()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                api::bad("Cannot sign in again on an ambient account without an isolated home directory.")
            })?;
        home = PathBuf::from(existing_home);
        prior = Some(row);
    }
    let label = data["label"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(String::from);

    let mut cmd = agy_command(Some(&home), true).ok_or_else(|| {
        api::bad("Antigravity CLI (agy) not found. Install Antigravity CLI first.")
    })?;

    crate::platform::create_dir_all_private_0700(&home)
        .map_err(|e| api::bad(e.to_string()))?;

    let spawn_res = cmd
        .args(["acp", "--login"])
        .env("BROWSER", "echo")
        .env("DISPLAY", "")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawn_res {
        Ok(c) => c,
        Err(e) => {
            if prior.is_none() {
                let _ = std::fs::remove_dir_all(&home);
            }
            return Err(api::bad(e.to_string()));
        }
    };
    #[cfg(windows)]
    let cli_tree = Arc::new(Mutex::new(crate::win_proc_tree::CliProcessTree::attach(
        child.id(),
    )));

    let (tx, mut output) = mpsc::channel(16);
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
        let exit_code = child.wait().await.ok().and_then(|st| st.code());
        let text = String::from_utf8_lossy(&buffer);
        let trimmed = text.trim();
        let msg = if trimmed.is_empty() {
            format!(
                "agy acp --login exited with code {}",
                exit_code.map_or_else(|| "null".into(), |c| c.to_string())
            )
        } else {
            tail_chars(trimmed, 240)
        };
        Err(api::bad(msg))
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
            #[cfg(windows)]
            cli_tree.lock().unwrap().terminate();
            #[cfg(not(windows))]
            kill_pid(child.id());
            let _ = child.start_kill();
            if prior.is_none() {
                let _ = std::fs::remove_dir_all(&home);
            }
            return Err(e);
        }
    };

    let (submit, mut submissions) = mpsc::channel::<Submit>(1);
    let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();
    let is_relogin = prior.is_some();
    let inner = Arc::new(Mutex::new(FlowInner {
        status: json!({"state":"pending"}),
        submitting: false,
        cancel_tx: Some(cancel_tx),
        #[cfg(not(windows))]
        pid: child.id(),
        #[cfg(windows)]
        tree: Some(cli_tree.clone()),
        home: home.clone(),
        relogin: is_relogin,
    }));

    let key = (s.home.to_path_buf(), id.clone());
    let flow_entry = Flow {
        submit,
        inner: inner.clone(),
    };
    FLOWS.lock().unwrap().insert(key.clone(), flow_entry);

    tokio::spawn(async move {
        let submission = tokio::select! {
            _ = &mut cancel_rx => {
                #[cfg(windows)]
                cli_tree.lock().unwrap().terminate();
                #[cfg(not(windows))]
                kill_pid(child.id());
                let _ = child.start_kill();
                let _ = child.wait().await;
                return;
            }
            res = tokio::time::timeout(Duration::from_secs(600), submissions.recv()) => res,
        };
        submissions.close();

        let is_new = prior.is_none();
        let mut keep_home = false;
        let mut reply = None;
        let result = if let Ok(Some((code, tx))) = submission {
            reply = Some(tx);
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(format!("{code}\n").as_bytes()).await;
                drop(stdin);
            }
            let drain_output = async {
                while let Some(chunk) = output.recv().await {
                    buffer.extend(chunk);
                    if buffer.len() > 65536 {
                        buffer.drain(..buffer.len() - 65536);
                    }
                }
                child.wait().await
            };
            match tokio::time::timeout(Duration::from_secs(30), drain_output).await {
                Ok(Ok(status))
                    if status.success()
                        && has_oauth_token(&home) =>
                {
                    if is_relogin {
                        stop_managed_language_server_wait(&home).await;
                    }
                    let info = usage::fetch_account_status(Some(&home)).await;
                    let resolved_label = label
                        .or(info.name.clone())
                        .or(info.email.clone())
                        .or_else(|| {
                            prior
                                .as_ref()
                                .and_then(|r| r["label"].as_str())
                                .map(String::from)
                        })
                        .unwrap_or_else(|| "Google Account".into());

                    let path = home.to_string_lossy().into_owned();
                    let email = info.email.clone();
                    let plan = info.plan_name.clone();
                    let acct_id = account.clone();
                    let db_res = if is_relogin {
                        api::db(s.clone(), move |db| {
                            update_account_meta(
                                db,
                                &acct_id,
                                Some(&resolved_label),
                                email.as_deref(),
                                plan.as_deref(),
                            )?;
                            get_account(db, &acct_id)?
                                .ok_or_else(|| api::bad("Account not found"))
                        })
                        .await
                    } else {
                        api::db(s.clone(), move |db| {
                            accounts(db)?;
                            db.execute(
                                "INSERT INTO antigravity_accounts(id,label,email,plan_type,home,status) VALUES(?,?,?,?,?,'active')",
                                rusqlite::params![acct_id, resolved_label, email, plan, path],
                            )?;
                            get_account(db, &acct_id)?
                                .ok_or_else(|| api::bad("Account not found"))
                        })
                        .await
                    };
                    match db_res {
                        Ok(row) => {
                            clear_auth_failure(&s.home, &account);
                            usage::invalidate_usage(&s.home, Some(&account));
                            let s_bg = s.clone();
                            let acct_bg = account.clone();
                            tokio::spawn(async move {
                                usage::refresh_usage(&s_bg, &acct_bg).await;
                            });
                            json!({"state":"done","account":row})
                        }
                        Err(e) => error(&truncate_login_error(&e.1)),
                    }
                }
                Ok(Ok(status)) if status.success() => {
                    // agy exited cleanly but left none of the token files we know. Keep the folder so the files
                    // agy did write can be looked at, and name them (names only, never contents).
                    keep_home = true;
                    let names = home_file_names(&home);
                    eprintln!(
                        "[antigravity] login finished but no OAuth token was found in {}; files written: {}",
                        home.display(),
                        if names.is_empty() { "(none)".to_owned() } else { names.join(", ") }
                    );
                    error(&no_token_message(&names))
                }
                Ok(_) => {
                    let text = String::from_utf8_lossy(&buffer);
                    let raw_msg = if text.contains("Couldn't sign in") {
                        text.split("Couldn't sign in:")
                            .nth(1)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .unwrap_or_else(|| "Google OAuth code exchange failed.".into())
                    } else {
                        let trimmed = text.trim();
                        if trimmed.is_empty() {
                            "Google OAuth code exchange failed.".into()
                        } else {
                            tail_chars(trimmed, 240)
                        }
                    };
                    error(&truncate_login_error(&raw_msg))
                }
                Err(_) => error("Timed out waiting for token exchange"),
            }
        } else {
            error("Login timed out")
        };

        #[cfg(windows)]
        cli_tree.lock().unwrap().terminate();
        #[cfg(not(windows))]
        kill_pid(child.id());
        let _ = child.start_kill();
        drop(child);

        if is_new && result["state"] != "done" && !keep_home {
            let _ = std::fs::remove_dir_all(&home);
        }

        {
            let mut st = inner.lock().unwrap();
            st.status = result.clone();
            st.submitting = false;
            #[cfg(not(windows))]
            {
                st.pid = None;
            }
            #[cfg(windows)]
            {
                st.tree = None;
            }
            st.cancel_tx = None;
        }
        if let Some(tx) = reply {
            let _ = tx.send(result);
        }

        tokio::time::sleep(Duration::from_secs(120)).await;
        let mut map = FLOWS.lock().unwrap();
        if map
            .get(&key)
            .is_some_and(|existing| Arc::ptr_eq(&existing.inner, &inner))
        {
            map.remove(&key);
        }
    });

    Ok(api::ok(json!({"id":id,"authUrl":url})))
}
