use super::{
    document::{rewrite, Change, Document},
    process,
};
use crate::{api, Server};
use axum::{
    extract::{
        ws::{Message, WebSocket},
        Path, Query, State, WebSocketUpgrade,
    },
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io,
    path::{Path as FsPath, PathBuf},
    sync::LazyLock,
};
use tokio::{process::Command, sync::mpsc};

static REGISTRY: LazyLock<Vec<Value>> =
    LazyLock::new(|| serde_json::from_str(include_str!("servers.json")).unwrap());
fn language(path: &FsPath) -> Option<&'static str> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    Some(match name.as_str() {
        "dockerfile" => "dockerfile",
        "tsconfig.json" | "jsconfig.json" | ".eslintrc.json" => "jsonc",
        _ => match name.rsplit_once('.')? {
            ("", _) => return None,
            (_, ext) => match ext {
                "ts" | "mts" | "cts" => "typescript",
                "tsx" => "typescriptreact",
                "js" | "mjs" | "cjs" => "javascript",
                "jsx" => "javascriptreact",
                "py" | "pyi" => "python",
                "go" => "go",
                "rs" => "rust",
                "c" | "h" => "c",
                "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => "cpp",
                "json" => "json",
                "jsonc" => "jsonc",
                "html" | "htm" => "html",
                "css" => "css",
                "scss" => "scss",
                "less" => "less",
                "yaml" | "yml" => "yaml",
                "sh" | "bash" | "zsh" => "shellscript",
                "php" => "php",
                "rb" => "ruby",
                "lua" => "lua",
                "vue" => "vue",
                "svelte" => "svelte",
                _ => return None,
            },
        },
    })
}
fn uri(path: &FsPath) -> String {
    let mut uri = String::from("file://");
    for byte in path.as_os_str().as_encoded_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.!~*'()".contains(byte) {
            uri.push(*byte as char);
        } else {
            use std::fmt::Write;
            write!(uri, "%{byte:02X}").unwrap();
        }
    }
    uri
}
fn document_path(root: &FsPath, path: &str) -> io::Result<PathBuf> {
    if path.is_empty() || path.bytes().any(|b| b < 32) {
        return Err(io::Error::other(format!("Invalid document path: {path:?}")));
    }
    let mut result = PathBuf::new();
    for part in root.join(path).components() {
        use std::path::Component;
        match part {
            Component::ParentDir => {
                result.pop();
            }
            other => result.push(other.as_os_str()),
        }
    }
    if !result.starts_with(root) {
        return Err(io::Error::other(format!(
            "Document path escapes the project: {path}"
        )));
    }
    Ok(result)
}
fn command(d: &Value, dirs: &[&FsPath], home: &FsPath) -> Option<Command> {
    use std::os::unix::fs::PermissionsExt;
    let bin = d["command"].as_str()?;
    let path = dirs
        .iter()
        .map(|p| p.join("node_modules/.bin"))
        .chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ))
        .chain([
            home.join("lsp-servers/node_modules/.bin"),
            home.join("lsp-servers/bin"),
        ])
        .map(|p| p.join(bin))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        });
    let mut cmd = if let Some(path) = path {
        Command::new(path)
    } else {
        let pkg = d["bundledPackage"].as_str()?;
        let pkg = std::env::current_dir().ok()?.join("node_modules").join(pkg);
        let manifest: Value =
            serde_json::from_slice(&std::fs::read(pkg.join("package.json")).ok()?).ok()?;
        let entry = manifest["bin"]
            .as_str()
            .or_else(|| manifest["bin"][bin].as_str())?;
        let mut cmd = Command::new("bun");
        cmd.arg(pkg.join(entry));
        cmd
    };
    cmd.args(d["args"].as_array()?.iter().filter_map(Value::as_str));
    Some(cmd)
}
pub async fn upgrade(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> Response {
    if q.get("token") != Some(&*s.token) {
        return api::Failure(StatusCode::UNAUTHORIZED, "Unauthorized".into()).into_response();
    }
    ws.on_upgrade(move |ws| async move {
        let root = api::db(s.clone(), move |db| api::project_path(db, &name)).await;
        if let Ok(root) = root {
            let _ = serve(ws, PathBuf::from(root), s.home.as_path()).await;
        }
    })
}
struct Client {
    docs: HashMap<String, (String, Document)>,
    sessions: HashMap<String, process::Session>,
    pending: HashMap<i64, String>,
    output: mpsc::Sender<(String, Option<Value>)>,
}
impl Client {
    fn rewrite(&self, v: Value, to_model: bool) -> Value {
        let map = self
            .docs
            .values()
            .map(|(_, d)| {
                if to_model {
                    (d.file_uri.as_str(), d.model_uri.as_str())
                } else {
                    (d.model_uri.as_str(), d.file_uri.as_str())
                }
            })
            .collect();
        rewrite(v, &map)
    }
    async fn open(&mut self, msg: &Value, project: &FsPath, home: &FsPath) -> io::Result<Value> {
        let path = msg["path"].as_str().unwrap_or_default();
        let absolute = document_path(project, path)?;
        let lang = language(&absolute);
        let dirs: Vec<_> = absolute
            .ancestors()
            .skip(1)
            .take_while(|d| d.starts_with(project))
            .collect();
        let mut missing = Value::Null;
        for d in REGISTRY.iter().filter(|s| {
            s["languages"]
                .as_array()
                .is_some_and(|v| v.iter().any(|l| l.as_str() == lang))
        }) {
            let id = d["id"].as_str().unwrap();
            missing = json!({"id":id,"displayName":d["displayName"],"installHint":d["installHint"],"installWith":d["installWith"],"installable":false});
            let Some(cmd) = command(d, &dirs, home) else {
                continue;
            };
            let root = dirs
                .iter()
                .copied()
                .find(|dir| {
                    d["rootMarkers"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .any(|m| dir.join(m).exists())
                })
                .unwrap_or(project);
            let key = format!("{id} {}", root.display());
            if !self.sessions.contains_key(&key) {
                match process::start(
                    cmd,
                    root,
                    &uri(root),
                    &d["initializationOptions"],
                    key.clone(),
                    self.output.clone(),
                )
                .await
                {
                    Ok(s) => {
                        self.sessions.insert(key.clone(), s);
                    }
                    Err(e) => {
                        return Ok(
                            json!({"t":"unavailable","reason":"failed","path":path,"server":missing,"message":e.to_string()}),
                        )
                    }
                }
            }
            let session = &self.sessions[&key];
            let file = uri(&absolute);
            let version = msg["version"].as_i64().unwrap_or(1);
            session.input.send(json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":file,"languageId":lang,"version":version,"text":msg["text"]}}})).await.map_err(io::Error::other)?;
            self.docs.insert(
                path.to_owned(),
                (
                    key.clone(),
                    Document {
                        model_uri: msg["clientUri"].as_str().unwrap_or(&file).to_string(),
                        file_uri: file,
                        version,
                    },
                ),
            );
            return Ok(
                json!({"t":"ready","path":path,"languageId":lang,"server":{"id":id,"displayName":d["displayName"],"rootPath":root},"projectPath":project,"capabilities":session.capabilities}),
            );
        }
        if missing.is_null() {
            Ok(
                json!({"t":"unavailable","path":path,"reason":"no-language","server":null,"message":lang.map(|l|format!("No language server is registered for {l}.")).unwrap_or_else(||"No language server serves this file type.".into())}),
            )
        } else {
            Ok(
                json!({"t":"unavailable","path":path,"reason":"not-installed","message":format!("{} is not installed.",missing["displayName"].as_str().unwrap()),"server":missing}),
            )
        }
    }
    async fn input(
        &mut self,
        msg: Value,
        root: &FsPath,
        home: &FsPath,
    ) -> io::Result<Option<Value>> {
        let path = msg["path"].as_str().unwrap_or("");
        let action = msg["t"].as_str().unwrap_or("");
        if action == "open" {
            return self.open(&msg, root, home).await.map(Some);
        }
        let id = msg["id"].as_i64().unwrap_or(-1);
        if action == "cancel" {
            if let Some(key) = self.pending.remove(&id) {
                if let Some(s) = self.sessions.get(&key) {
                    let _ = s
                        .input
                        .send(
                            json!({"jsonrpc":"2.0","method":"$/cancelRequest","params":{"id":id}}),
                        )
                        .await;
                }
            }
            return Ok(None);
        }
        let Some((key, doc)) = self.docs.get_mut(path) else {
            return Ok((action=="request").then(||json!({"t":"error","id":id,"message":format!("No language server is open for {path}")})));
        };
        let key = key.clone();
        let method = match action {
            "change" => "textDocument/didChange",
            "close" => "textDocument/didClose",
            "save" => "textDocument/didSave",
            "request" => msg["method"].as_str().unwrap_or(""),
            _ => return Ok(None),
        };
        let params = match action {
            "change" => match doc.change(&msg) {
                Change::Resync => return Ok(Some(json!({"t":"resync","path":path}))),
                Change::Empty => return Ok(None),
                Change::Notify(v) => v,
            },
            "request" => {
                let uri = doc.file_uri.clone();
                let mut v = self.rewrite(msg["params"].clone(), false);
                if v["textDocument"].is_object() {
                    v["textDocument"]["uri"] = json!(uri);
                }
                v
            }
            _ => {
                let mut v = json!({"textDocument":{"uri":doc.file_uri}});
                if action == "save" && msg["text"].is_string() {
                    v["text"] = msg["text"].clone();
                }
                v
            }
        };
        let mut frame = json!({"jsonrpc":"2.0","method":method,"params":params});
        if action == "request" {
            self.pending.insert(id, key.clone());
            frame["id"] = json!(id);
        }
        if let Some(s) = self.sessions.get(&key) {
            s.input.send(frame).await.map_err(io::Error::other)?;
        }
        if action == "close" {
            self.docs.remove(path);
            if !self.docs.values().any(|(k, _)| k == &key) {
                self.sessions.remove(&key);
            }
        }
        Ok(None)
    }
}
async fn serve(mut ws: WebSocket, root: PathBuf, home: &FsPath) -> io::Result<()> {
    let (output, mut events) = mpsc::channel(64);
    let mut c = Client {
        docs: HashMap::new(),
        sessions: HashMap::new(),
        pending: HashMap::new(),
        output,
    };
    ws.send(Message::Text(json!({"t":"hello"}).to_string().into()))
        .await
        .map_err(io::Error::other)?;
    loop {
        let reply = tokio::select! {
            raw=ws.recv()=>{
                let Some(Ok(Message::Text(raw)))=raw else{break};
                let Ok(msg)=serde_json::from_str::<Value>(&raw)else{continue};
                let id=msg["id"].as_i64();
                match c.input(msg,&root,home).await{Ok(v)=>v,Err(e)=>Some(match id{Some(id)=>json!({"t":"error","id":id,"message":e.to_string()}),None=>json!({"t":"notice","message":e.to_string()})})}
            },
            Some((key,f))=events.recv()=>{
                let Some(f)=f else{if c.sessions.get(&key).is_some_and(|s|s.input.is_closed()){c.sessions.remove(&key);c.docs.retain(|_,(k,_)|k!=&key);for (id,_) in c.pending.extract_if(|_,k|k==&key){ws.send(Message::Text(json!({"t":"error","id":id,"message":"The language server is no longer running"}).to_string().into())).await.map_err(io::Error::other)?;}}continue};
                if let Some(id)=f["id"].as_i64(){
                    if c.pending.get(&id)!=Some(&key){continue;}
                    c.pending.remove(&id);
                    Some(if f["error"].is_object(){json!({"t":"error","id":id,"message":f["error"]["message"]})}else{json!({"t":"response","id":id,"result":c.rewrite(f["result"].clone(),true)})})
                }else{Some(json!({"t":"notification","method":f["method"],"params":c.rewrite(f["params"].clone(),true)}))}
            }
        };
        if let Some(reply) = reply {
            ws.send(Message::Text(reply.to_string().into()))
                .await
                .map_err(io::Error::other)?;
        }
    }
    Ok(())
}
