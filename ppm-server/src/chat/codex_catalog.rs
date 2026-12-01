use crate::{api, codex::Client, Server};
use axum::{
    extract::{Path, State},
    routing::get,
    Router,
};
use serde_json::{json, Value};
use std::{collections::HashSet, path::Path as FsPath};
pub fn routes() -> Router<Server> {
    Router::new().route(
        "/api/project/{name}/chat/providers/codex/models",
        get(models),
    )
}
async fn models(State(s): State<Server>, Path(name): Path<String>) -> api::Reply {
    let home = s.home.clone();
    let path = api::db(s, move |db| api::chat_project_path(db, &home, &name)).await?;
    // A provider the server does not offer is not found, as for any other provider id.
    if !super::prepare::available().as_array().is_some_and(|rows| rows.iter().any(|r| r["id"] == "codex")) {
        return Err(api::Failure(axum::http::StatusCode::NOT_FOUND, "Provider \"codex\" not found".into()));
    }
    Ok(api::ok(json!(model_rows(path.as_ref()).await)))
}
pub(crate) async fn model_rows(path:&FsPath)->Vec<Value>{
    let result=async {
        let mut client=Client::open(path).await?;
        let mut out=vec![];let mut cursor=Value::Null;let mut seen=HashSet::new();
        loop{
            let page=client.request("model/list",json!({"cursor":cursor})).await?;
            for item in page["data"].as_array().into_iter().flatten(){
                let Some(id)=item["id"].as_str().filter(|s|!s.is_empty())else{continue};
                if item["hidden"]==true{continue;}
                let mut row=json!({"value":id,"label":item["displayName"].as_str().filter(|s|!s.is_empty()).unwrap_or(id)});
                if item["isDefault"]==true{row["isDefault"]=json!(true);}out.push(row);
            }
            let Some(next)=page["nextCursor"].as_str().filter(|v|!v.is_empty())else{break};
            if !seen.insert(next.to_owned()){break;}
            cursor=json!(next);
        }
        client.close().await;Ok::<_,std::io::Error>(out)
    }.await.unwrap_or_default();
    result
}
pub async fn skills(cwd: &FsPath, s: &Server) -> Vec<Value> {
    let Ok(mut client) = Client::open(cwd).await else {
        return vec![];
    };
    let result = client.request("skills/list", json!({})).await;
    client.close().await;
    let mut seen = HashSet::new();
    let mut out = vec![];
    if let Ok(data) = result {
        for group in data["data"].as_array().into_iter().flatten() {
            for row in group["skills"].as_array().into_iter().flatten() {
                let Some(name) = row["name"].as_str().filter(|v| !v.is_empty()) else {
                    continue;
                };
                if row["enabled"] == false || !seen.insert(name) {
                    continue;
                }
                let interface = &row["interface"];
                let desc = interface["shortDescription"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .or(row["description"].as_str())
                    .unwrap_or("");
                let mut item = json!({"type":"skill","name":name,"description":desc,"scope":if row["scope"]=="system"{"bundled"}else{"user"},"invokeSigil":"$"});
                if let Some(display) = interface["displayName"].as_str().filter(|v| !v.is_empty()) {
                    item["displayName"] = json!(display);
                }
                if let Some(path) = interface["iconSmall"].as_str() {
                    if let Some(uri) = icon(path.as_ref(), s) {
                        item["iconDataUri"] = json!(uri);
                    }
                }
                out.push(item);
            }
        }
    }
    out
}
fn icon(path: &FsPath, s: &Server) -> Option<String> {
    use base64::Engine;
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let mime = match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "webp" => "image/webp",
        "jpg" | "jpeg" => "image/jpeg",
        _ => return None,
    };
    let file = std::fs::File::options()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > 32768 || s.protected.refuses(&meta).unwrap_or(true) {
        return None;
    }
    let mut bytes = vec![];
    file.take(32769).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 32768 {
        return None;
    }
    Some(format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}
