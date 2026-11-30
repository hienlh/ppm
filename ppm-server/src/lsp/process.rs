use super::protocol;
use serde_json::{json, Value};
use std::{io, path::Path, process::Stdio, time::Duration};
use tokio::{io::BufReader, process::Command, sync::mpsc};

pub struct Session {
    pub lease: Option<super::catalog::Lease>,
    pub input: mpsc::Sender<Value>,
    pub capabilities: Value,
}

pub async fn start(
    mut command: Command,
    root: &Path,
    root_uri: &str,
    options: &Value,
    key: String,
    output: mpsc::Sender<(String, Option<Value>)>,
) -> io::Result<Session> {
    let mut child = command
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let (tx, mut rx) = mpsc::channel(64);
    let (ready, init) = tokio::sync::oneshot::channel();
    let initial = json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{
        "processId":std::process::id(),"rootPath":root,"rootUri":root_uri,"workspaceFolders":[{"uri":root_uri,"name":root.file_name()}],
        "clientInfo":{"name":"PPM","version":"1"},"locale":"en","capabilities":serde_json::from_str::<Value>(include_str!("capabilities.json"))?,"initializationOptions":options
    }});
    protocol::write(&mut stdin, &initial).await?;
    tokio::spawn(async move {
        let (incoming, mut frames) = mpsc::channel(32);
        let reader = tokio::spawn(async move {
            while let Ok(f) = protocol::read(&mut stdout).await {
                if incoming.send(f).await.is_err() {
                    break;
                }
            }
        });
        let mut ready = Some(ready);
        loop {
            let to_write = tokio::select! {
                msg=rx.recv()=>match msg{Some(v)=>v,None=>break},
                frame=frames.recv()=>{
                    let Some(f)=frame else{break};
                    if let Some(method)=f["method"].as_str().filter(|_|!f["id"].is_null()) {
                        let result=match method{
                            "workspace/configuration"=>json!(vec![Value::Null;f["params"]["items"].as_array().map_or(0,Vec::len)]),
                            "client/registerCapability"|"client/unregisterCapability"|"window/workDoneProgress/create"=>Value::Null,
                            _=>{if protocol::write(&mut stdin,&json!({"jsonrpc":"2.0","id":f["id"],"error":{"code":-32601,"message":format!("Unhandled server request: {method}")}})).await.is_err(){break;}continue;}
                        };
                        json!({"jsonrpc":"2.0","id":f["id"],"result":result})
                    }else if f["id"]==0 && ready.is_some(){
                        if f["error"].is_object(){break;}
                        if protocol::write(&mut stdin,&json!({"jsonrpc":"2.0","method":"initialized","params":{}})).await.is_err(){break;}
                        let _=ready.take().unwrap().send(f["result"]["capabilities"].clone());
                        json!({"jsonrpc":"2.0","method":"workspace/didChangeConfiguration","params":{"settings":{}}})
                    }else{
                        if output.send((key.clone(),Some(f))).await.is_err(){break;}
                        continue;
                    }
                }
            };
            if protocol::write(&mut stdin, &to_write).await.is_err() {
                break;
            }
        }
        reader.abort();
        drop(stdin);
        let _ = child.kill().await;
        let _ = child.wait().await;
        let _ = output.send((key, None)).await;
    });
    let capabilities = tokio::time::timeout(Duration::from_secs(15), init)
        .await
        .map_err(|_| io::Error::other("Language server initialize timed out"))?
        .map_err(|_| io::Error::other("Language server stopped during initialization"))?;
    Ok(Session {
        lease:None,
        input: tx,
        capabilities,
    })
}
