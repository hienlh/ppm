use serde_json::{json, Value};
use std::{collections::HashMap, io, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{ChildStdout, Command},
    sync::{broadcast, mpsc, oneshot},
};

const MAX_FRAME: usize = 64 * 1024 * 1024;
type Answer = oneshot::Sender<io::Result<Value>>;
struct Request {
    method: String,
    params: Value,
    answer: Answer,
}

#[derive(Clone)]
pub struct Host {
    tx: mpsc::Sender<Request>,
    pub events: broadcast::Sender<Value>,
}

impl Host {
    pub fn spawn(root: &Path, server: super::notify::Context) -> io::Result<Self> {
        let mut child = Command::new("bun")
            .arg(root.join("scripts/extension-host/main.ts"))
            .current_dir(root)
            .env("PPM_RS_HOME", server.home.as_path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, mut rx) = mpsc::channel::<Request>(64);
        let (events, _) = broadcast::channel(128);
        let emit = events.clone();
        tokio::spawn(async move {
            let (frames, mut received) = mpsc::channel(16);
            let reader = tokio::spawn(read_frames(stdout, frames));
            let mut next = 0u64;
            let mut pending = HashMap::<u64, Answer>::new();
            let mut jobs=tokio::task::JoinSet::<Value>::new();
            loop {
                tokio::select! {
                    Some(Ok(reply))=jobs.join_next(),if !jobs.is_empty()=>{
                        if write_frame(&mut stdin,&reply).await.is_err(){break;}
                    }
                    request=rx.recv()=>{
                        let Some(request)=request else{break};
                        pending.retain(|_,answer| !answer.is_closed());
                        next+=1;
                        let frame=json!({"type":"request","id":next,"method":request.method,"params":request.params});
                        pending.insert(next,request.answer);
                        if write_frame(&mut stdin,&frame).await.is_err(){break;}
                    },
                    frame=received.recv()=>{
                        let Some(frame)=frame else{break};
                        match frame["type"].as_str(){
                            Some("response")=>{
                                if let Some(answer)=frame["id"].as_u64().and_then(|id|pending.remove(&id)){
                                    let result=match frame["error"].as_str(){Some(e)=>Err(io::Error::other(e.to_owned())),None=>Ok(frame["result"].clone())};
                                    let _=answer.send(result);
                                }
                            }
                            Some("event")=>{}
                            Some("request")=>{
                                if frame["method"]=="chat:send" && jobs.len()<32 {
                                    let runtime=server.server.upgrade();
                                    jobs.spawn(async move{
                                        let result=match runtime{
                                            Some(s)=>crate::chat::headless::send((*s).clone(),&frame["params"][0]).await,
                                            None=>Err("Server stopped".into()),
                                        };
                                        match result{Ok(v)=>json!({"type":"response","id":frame["id"],"result":v}),Err(e)=>json!({"type":"response","id":frame["id"],"error":e.to_string()})}
                                    });
                                    continue;
                                }
                                if frame["method"]=="ai:listModels" && jobs.len()<16 {
                                    let cwd=server.home.clone();
                                    jobs.spawn(async move{
                                        let rows=tokio::time::timeout(Duration::from_secs(20),crate::chat::codex_catalog::model_rows(&cwd)).await.unwrap_or_default();
                                        let codex:Vec<_>=rows.iter().filter_map(|row|row["value"].as_str()).collect();
                                        json!({"type":"response","id":frame["id"],"result":{"claude":crate::chat::prepare::CLAUDE_MODELS,"codex":codex}})
                                    });
                                    continue;
                                }
                                let result=if let Some(event)=super::browser_event(&frame){
                                    let _=emit.send(event);Ok(json!({"ok":true}))
                                }else{super::worker_api::call(&server,frame["method"].as_str().unwrap_or(""),&frame["params"])};
                                let reply=match result{Ok(v)=>json!({"type":"response","id":frame["id"],"result":v}),Err(e)=>json!({"type":"response","id":frame["id"],"error":e.to_string()})};
                                if write_frame(&mut stdin,&reply).await.is_err(){break;}
                            }
                            _=>{}
                        }
                    }
                }
            }
            rx.close();
            drop(pending);
            reader.abort();
            let _ = child.kill().await;
            let _ = child.wait().await;
        });
        Ok(Self { tx, events })
    }
    pub async fn call(&self, method: &str, params: Value) -> io::Result<Value> {
        self.call_with_timeout(method,params,Duration::from_secs(30)).await
    }
    pub async fn call_with_timeout(&self,method:&str,params:Value,timeout:Duration)->io::Result<Value>{
        let (answer, result) = oneshot::channel();
        tokio::time::timeout(timeout, async {
            self.tx
                .send(Request {
                    method: method.into(),
                    params,
                    answer,
                })
                .await
                .map_err(|_| io::Error::other("Extension host stopped"))?;
            result
                .await
                .map_err(|_| io::Error::other("Extension host stopped"))?
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Extension request timed out"))?
    }
    pub fn stopped(&self) -> bool {
        self.tx.is_closed()
    }
}

async fn write_frame(input: &mut tokio::process::ChildStdin, message: &Value) -> io::Result<()> {
    let bytes = serde_json::to_vec(&json!({"message":message,"binary":[]}))?;
    if bytes.len() > MAX_FRAME {
        return Err(io::Error::other("Extension frame too large"));
    }
    input.write_u32(bytes.len() as u32).await?;
    input.write_all(&bytes).await
}
async fn read_frames(mut output: ChildStdout, frames: mpsc::Sender<Value>) -> io::Result<()> {
    loop {
        let size = output.read_u32().await? as usize;
        if size == 0 || size > MAX_FRAME {
            return Err(io::Error::other("Invalid extension frame length"));
        }
        let mut bytes = vec![0; size];
        output.read_exact(&mut bytes).await?;
        let frame: Value = serde_json::from_slice(&bytes)?;
        if !frame["message"].is_object() {
            return Err(io::Error::other("Invalid extension RPC envelope"));
        }
        if frames.send(frame["message"].clone()).await.is_err() {
            return Ok(());
        }
    }
}
