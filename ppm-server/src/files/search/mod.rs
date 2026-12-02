use super::*;
use axum::{
    http::HeaderMap,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use std::{process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, sync::Semaphore};
pub(crate) mod host;
#[derive(Serialize, Deserialize)]
struct Request {
    root: PathBuf,
    options: Params,
    replace: Option<Value>,
    gzip: bool,
    identities: Vec<crate::protected::Identity>,
}
static SLOTS: Semaphore = Semaphore::const_new(4);
async fn request(
    s: Server,
    name: String,
    options: Params,
    replace: Option<Value>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let _permit = SLOTS.acquire().await.map_err(|e| bad(e.to_string()))?;
    let identities = s.protected.snapshot().map_err(|e| bad(e.to_string()))?;
    let root = api::db(s, move |db| api::project_path(db, &name))
        .await?
        .into();
    let gzip = headers
        .get("accept-encoding")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("gzip"));
    let timeout = Duration::from_secs(if replace.is_some() { 300 } else { 35 });
    let req = Request {
        root,
        options,
        replace,
        gzip,
        identities,
    };
    let input = tokio::task::spawn_blocking(move || serde_json::to_vec(&req))
        .await
        .map_err(|e| bad(e.to_string()))??;
    let mut cmd =
        tokio::process::Command::new(std::env::current_exe().map_err(|e| bad(e.to_string()))?);
    let mut child = cmd
        .arg("__search__")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| Failure(StatusCode::SERVICE_UNAVAILABLE, e.to_string()))?;
    let mut stdin = child.stdin.take().unwrap();
    let output = tokio::time::timeout(timeout, async move {
        let (write, wait) = tokio::join!(
            async move { stdin.write_all(&input).await },
            child.wait_with_output()
        );
        write?;
        wait
    })
    .await
    .map_err(|_| Failure(StatusCode::GATEWAY_TIMEOUT, "Search host timed out".into()))?
    .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !output.status.success() || output.stdout.len() < 2 {
        return Err(Failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Search host exited".into(),
        ));
    }
    let status = StatusCode::from_u16(u16::from_be_bytes([output.stdout[0], output.stdout[1]]))
        .map_err(|_| bad("Invalid search host status"))?;
    let body = axum::body::Bytes::from(output.stdout).slice(2..);
    let mut response = (status, [("content-type", "application/json")], body).into_response();
    if gzip {
        response
            .headers_mut()
            .insert("content-encoding", "gzip".parse().unwrap());
        response
            .headers_mut()
            .insert("vary", "Accept-Encoding".parse().unwrap());
    }
    Ok(response)
}
pub(super) async fn search(
    State(s): State<Server>,
    Path(project): Path<String>,
    Query(q): Query<Params>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    if q.get("q").is_none_or(|v| v.is_empty()) {
        return Ok(api::ok(
            json!({"results":[],"total":0,"files":0,"limitHit":false,"engine":"rg"}),
        )
        .into_response());
    }
    request(s, project, q, None, headers).await
}
pub(super) async fn replace(
    State(s): State<Server>,
    Path(project): Path<String>,
    headers: HeaderMap,
    crate::body::Body(body, _): crate::body::Body<Value, crate::body::Malformed400>,
) -> Result<Response, Failure> {
    request(s, project, Params::new(), Some(body), headers).await
}
