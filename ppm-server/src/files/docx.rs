use super::*;
use std::{fs::File, process::Stdio, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
const MAX_BYTES: u64 = 50 * 1024 * 1024;

pub(super) fn routes() -> Router<Server> {
    Router::new()
        .route("/api/fs/docx-html", get(disk))
        .route("/api/project/{name}/files/docx-html", get(project))
}
async fn project(
    State(s): State<Server>,
    Path(project): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let name = q
        .get("path")
        .filter(|v| !v.is_empty())
        .cloned()
        .ok_or_else(|| bad("Missing query parameter: path"))?;
    let file = in_project(s, project, name.clone(), move |root, _| root.file(&name))
        .await
        .map_err(missing)?;
    convert(file).await
}
async fn disk(State(s): State<Server>, Query(q): Query<Params>) -> Reply {
    let name = q
        .get("path")
        .filter(|v| !v.is_empty())
        .cloned()
        .ok_or_else(|| bad("path is required"))?;
    let file = system::with_path(s, name, |root, path| root.file(&path.to_string_lossy()))
        .await
        .map_err(missing)?;
    convert(file).await
}
fn missing(e: Failure) -> Failure {
    if e.0 == StatusCode::NOT_FOUND {
        Failure(e.0, "File not found".into())
    } else {
        e
    }
}
fn failed(e: impl ToString) -> Failure {
    Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}
fn oversized() -> Failure {
    Failure(
        StatusCode::PAYLOAD_TOO_LARGE,
        "File too large to preview.".into(),
    )
}
async fn convert(file: File) -> Reply {
    if file.metadata().map_err(failed)?.len() > MAX_BYTES {
        return Err(oversized());
    }
    let mut bytes = Vec::new();
    tokio::fs::File::from_std(file)
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(failed)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(oversized());
    }
    let mut child = tokio::process::Command::new(crate::install_parts::bun_program())
        .arg("--no-install")
        .arg(crate::app_files::script("scripts/converters/docx.mjs"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(failed)?;
    let mut stdin = child.stdin.take().unwrap();
    let output = tokio::time::timeout(Duration::from_secs(30), async move {
        let (write, output) = tokio::join!(
            async move { stdin.write_all(&bytes).await },
            child.wait_with_output()
        );
        let output = output.map_err(failed)?;
        if !output.status.success() {
            return Err(failed(String::from_utf8_lossy(&output.stderr)));
        }
        write.map_err(failed)?;
        Ok(output.stdout)
    })
    .await
    .map_err(|_| {
        Failure(
            StatusCode::GATEWAY_TIMEOUT,
            "Document conversion timed out".into(),
        )
    })??;
    let result: Value = serde_json::from_slice(&output).map_err(failed)?;
    Ok(api::ok(
        json!({"html":result["html"],"warnings":result["messages"]}),
    ))
}
