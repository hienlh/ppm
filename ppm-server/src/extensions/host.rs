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
            .arg(root.join(crate::app_files::script("scripts/extension-host/main.ts")))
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
            let mut completions = HashMap::<String,(String,oneshot::Sender<()>)>::new();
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
                                if matches!(frame["method"].as_str(),Some("ai:complete"|"ai:cancel")) {
                                    completions.retain(|_,(_,cancel)| !cancel.is_closed());
                                    let p = &frame["params"][0];
                                    let call = p["callId"].as_str().unwrap_or("");
                                    let extension = p["extensionId"].as_str().unwrap_or("");
                                    let result = if frame["method"] == "ai:cancel" {
                                        let owned = completions.get(call).is_some_and(|(id,_)|id==extension);
                                        if owned {
                                            if let Some((_,cancel)) = completions.remove(call) { let _ = cancel.send(()); }
                                        }
                                        json!({"cancelled":owned})
                                    } else if uuid::Uuid::parse_str(call).is_err() || completions.contains_key(call) {
                                        failure("BAD_REQUEST","Invalid or duplicate callId")
                                    } else if !known_extension(&server,extension) {
                                        failure("BAD_REQUEST","extensionId does not name an installed, enabled extension")
                                    } else if p["request"]["accountId"].is_string() {
                                        let name = if p["request"]["provider"]=="codex" { "Codex" } else { "Claude" };
                                        failure("BAD_REQUEST",&format!("accountId does not name an active {name} account"))
                                    } else if completions.len()>=8 || completions.values().filter(|(id,_)|id==extension).count()>=4 {
                                        failure("QUEUE_FULL","No completion slot is available")
                                    } else {
                                        let (cancel, cancelled) = oneshot::channel();
                                        completions.insert(call.to_owned(),(extension.to_owned(),cancel));
                                        let runtime = server.server.upgrade();
                                        jobs.spawn(async move {
                                            let result = tokio::select! {
                                                _ = cancelled => failure("ABORTED","The extension cancelled the call"),
                                                result = async {
                                                    match runtime {
                                                        Some(s) => run_completion(&s,&frame["params"][0]["request"]).await,
                                                        None => failure("PROVIDER_ERROR","Server stopped"),
                                                    }
                                                } => result,
                                            };
                                            json!({"type":"response","id":frame["id"],"result":result})
                                        });
                                        continue;
                                    };
                                    if write_frame(&mut stdin,&json!({"type":"response","id":frame["id"],"result":result})).await.is_err(){break;}
                                    continue;
                                }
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
                                if frame["method"]=="notify:send" {
                                    let id=frame["id"].clone();
                                    let wire=|v:Value|json!({"type":"response","id":id.clone(),"result":v});
                                    let refused=|code:&str,message:&str|json!({"ok":false,"error":{"code":code,"message":message}});
                                    if jobs.len()>=32 {
                                        if write_frame(&mut stdin,&wire(refused("RATE_LIMITED","Too many notifications are waiting to be sent"))).await.is_err(){break;}
                                        continue;
                                    }
                                    match super::worker_api::notify_prepare(&server,&frame["params"][0]){
                                        Ok(Ok(payload))=>{
                                            let runtime=server.server.upgrade();
                                            let extension=frame["params"][0]["extensionId"].as_str().unwrap_or("").to_owned();
                                            jobs.spawn(async move{
                                                let result=match runtime{
                                                    Some(s)=>super::notify::dispatch(&s,&extension,payload).await,
                                                    None=>json!({"ok":false,"error":{"code":"BAD_REQUEST","message":"Server stopped"}}),
                                                };
                                                json!({"type":"response","id":id,"result":result})
                                            });
                                        }
                                        Ok(Err(answer))=>{if write_frame(&mut stdin,&wire(answer)).await.is_err(){break;}}
                                        Err(e)=>{if write_frame(&mut stdin,&json!({"type":"response","id":frame["id"],"error":e.to_string()})).await.is_err(){break;}}
                                    }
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
    /// A host that answers every request with `reply(method)`, for tests of what a route does with a host's answers.
    #[cfg(test)]
    pub(crate) fn answering(reply: impl Fn(&str) -> io::Result<Value> + Send + 'static) -> Self {
        let (tx, mut requests) = mpsc::channel::<Request>(8);
        let (events, _) = broadcast::channel(8);
        tokio::spawn(async move {
            while let Some(request) = requests.recv().await {
                let _ = request.answer.send(reply(&request.method));
            }
        });
        Self { tx, events }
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

fn failure(code: &str, message: &str) -> Value {
    json!({"ok":false,"error":{"code":code,"message":message}})
}

fn known_extension(ctx: &super::notify::Context, id: &str) -> bool {
    crate::storage::open_known(&ctx.home,Some(ctx.db_id)).ok().and_then(|db|
        db.query_row("SELECT EXISTS(SELECT 1 FROM extension_catalog WHERE id=? AND enabled=1)",[id],|row|row.get(0)).ok()
    ).unwrap_or(false)
}

async fn run_completion(server: &crate::Server, request: &Value) -> Value {
    let cli = std::env::var_os("PPM_RS_CLAUDE_CLI").unwrap_or_else(||"claude".into());
    run_completion_with_cli(server, Path::new(&cli), request).await
}

/// `ppm.ai.complete`. A Claude call runs on the account the router picks next, as TS `pickOneShotAccount` does.
async fn run_completion_with_cli(server: &crate::Server, cli: &Path, request: &Value) -> Value {
    let cwd = server.home.join("one-shot");
    if let Err(e) = std::fs::create_dir_all(&cwd) { return failure("PROVIDER_ERROR",&e.to_string()); }

    let result = if request["provider"]=="codex" { crate::codex::extension_completion(&cwd,request).await }
        else { crate::claude::one_shot_on_picked_account(server,cli,&cwd,request).await };
    match result {
        Ok(v) => json!({"ok":true,"result":v}),
        Err(e) if e.kind()==io::ErrorKind::TimedOut => failure("TIMEOUT","The call ran out of time"),
        Err(e) => failure("PROVIDER_ERROR",&e.to_string()),
    }
}

#[cfg(all(test, unix))]
mod completion_tests {
    use super::*;
    use crate::claude::one_shot_fake::FakeCli;

    /// TS `completeOnce` with no `accountId` runs on the account the router picks next (`pickOneShotAccount`).
    #[tokio::test]
    async fn an_extension_claude_call_runs_on_the_routers_account() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        crate::accounts::seed_claude_account(&server, "a1", "sk-ant-oat-test-token-p26");
        let cli = FakeCli::new(dir.path());
        let request = json!({"provider":"claude","model":"claude-haiku-4-5","system":"s","prompt":"p","timeoutMs":10000});
        let answer = run_completion_with_cli(&server, &cli.path, &request).await;
        assert_eq!(answer["ok"], true, "{answer}");
        assert_eq!(cli.oauth_token().as_deref(), Some("sk-ant-oat-test-token-p26"));
        assert_eq!(cli.flag("--model").as_deref(), Some("claude-haiku-4-5"));
    }
}
