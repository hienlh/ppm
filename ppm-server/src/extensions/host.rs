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
    /// `None` is an event for the worker (TS `sendEvent`), which nobody answers.
    answer: Option<Answer>,
}

#[derive(Clone)]
pub struct Host {
    tx: mpsc::Sender<Request>,
    pub events: broadcast::Sender<Value>,
}

impl Host {
    pub fn spawn(root: &Path, server: super::notify::Context) -> io::Result<Self> {
        let mut child = Command::new(crate::install_parts::bun_program())
            .arg(root.join(crate::app_files::script("scripts/extension-host/main.ts")))
            .current_dir(root)
            .env(crate::storage::child_home_env().0, server.home.as_path())
            .env_remove(crate::storage::child_home_env().1)
            // The host and everything it starts belong to the user, not to the chat whose shell may have started the server.
            .env_remove(crate::chat_cli_token::SHELL_MARKS[0])
            .env_remove(crate::chat_cli_token::SHELL_MARKS[1])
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
                        let Some(answer)=request.answer else{
                            if write_frame(&mut stdin,&json!({"type":"event","event":request.method,"data":request.params})).await.is_err(){break;}
                            continue;
                        };
                        pending.retain(|_,answer| !answer.is_closed());
                        next+=1;
                        let frame=json!({"type":"request","id":next,"method":request.method,"params":request.params});
                        pending.insert(next,answer);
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
                            Some("event")=>{
                                // A rebuilt host starts with no zone; give it the one a browser already reported.
                                if frame["event"]=="worker:ready" {
                                    if let Some(zone)=server.server.upgrade().and_then(|s|s.ext_bridge.time_zone()){
                                        if write_frame(&mut stdin,&json!({"type":"event","event":"client:timezone","data":zone})).await.is_err(){break;}
                                    }
                                }
                            }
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
                                    let cwd=server.home.clone();let claude=crate::chat::claude_models::ids(&cwd);let runtime=server.server.upgrade();
                                    jobs.spawn(async move{
                                        let rows=match runtime{
                                            Some(s)=>tokio::time::timeout(Duration::from_secs(20),crate::chat::codex_catalog::model_rows(&s,&cwd)).await.unwrap_or_default(),
                                            None=>Vec::new(),
                                        };
                                        list_models_reply(&frame["id"],claude,&rows)
                                    });
                                    continue;
                                }
                                if frame["method"].as_str().is_some_and(|m|super::vscode_api::METHODS.contains(&m)) {
                                    let runtime=server.server.upgrade();
                                    let emit=emit.clone();
                                    jobs.spawn(async move{
                                        let method=frame["method"].as_str().unwrap_or("");
                                        let answer=match runtime{
                                            Some(s)=>super::vscode_api::request(&s,&emit,method,&frame["params"]).await,
                                            None=>Err("Server stopped".into()),
                                        };
                                        match answer{
                                            Ok(Some(v))=>json!({"type":"response","id":frame["id"],"result":v}),
                                            // TS's `undefined`: the worker reads a response with no result at all.
                                            Ok(None)=>json!({"type":"response","id":frame["id"]}),
                                            Err(e)=>json!({"type":"response","id":frame["id"],"error":e}),
                                        }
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
                    answer: Some(answer),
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
    /// TS `rpc.sendEvent`: a message the worker acts on with no reply; dropped when the host is gone or full.
    pub fn notify(&self, event: &str, data: Value) {
        let _ = self.tx.try_send(Request { method: event.into(), params: data, answer: None });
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
                if let Some(answer) = request.answer {
                    let _ = answer.send(reply(&request.method));
                }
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

/// The answer to `ai:listModels`: Claude's ids as the pickers offer them (table plus what the CLI reported) and Codex's.
fn list_models_reply(id: &Value, claude: Vec<String>, codex_rows: &[Value]) -> Value {
    let codex: Vec<&str> = codex_rows.iter().filter_map(|row| row["value"].as_str()).collect();
    json!({"type":"response","id":id,"result":{"claude":claude,"codex":codex}})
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
    let cli = crate::app_files::claude_cli();
    run_completion_with_clis(server, Path::new(&cli), None, request).await
}

/// `ppm.ai.complete` (TS `completeForExtension` → `run`): the account TS `pickOneShotAccount` picks (the named one
/// when it can serve now, else the least used; never a chat router's pick), then the provider's one-shot on it. The
/// shim (`scripts/extension-host/completions.ts`) has already validated the request, filled in its timeout and added
/// the schema instructions, and retries an answer that does not fit the schema.
async fn run_completion_with_clis(server: &crate::Server, claude_cli: &Path, codex_cli: Option<&std::ffi::OsStr>, request: &Value) -> Value {
    let cwd = server.home.join("one-shot");
    if let Err(e) = std::fs::create_dir_all(&cwd) { return failure("PROVIDER_ERROR",&e.to_string()); }

    let explicit = request["accountId"].as_str().map(str::to_owned);
    let (result, account_id) = if request["provider"]=="codex" { // provider-lint: allow(ppm.ai completions run on the Claude or Codex CLI only)
        let picked = match crate::accounts::codex_one_shot_pick(server.clone(), explicit).await {
            Ok(picked) => picked,
            Err(e) => return failure(e.code,&e.message),
        };
        let cli = match codex_cli.map(std::ffi::OsStr::to_owned).map_or_else(crate::codex::cli::cli, Ok) {
            Ok(cli) => cli,
            Err(e) => return failure("PROVIDER_ERROR",&e.to_string()),
        };
        let home = picked.as_ref().map(|(_, home)| Path::new(home));
        (crate::codex::extension_completion_with_cli(&cli,&cwd,home,request).await, picked.as_ref().map(|(id, _)| id.clone()))
    } else {
        let picked = match crate::accounts::claude_one_shot_pick_for(server.clone(), explicit, request["model"].as_str()).await {
            Ok(picked) => picked,
            Err(e) => return failure(e.code,&e.message),
        };
        let id = picked.as_ref().map(|(id, _)| id.clone());
        (crate::claude::one_shot_on_account(server,claude_cli,&cwd,picked,request).await, id)
    };
    match result {
        Ok(mut v) => {
            if let Some(id) = account_id { v["accountId"] = json!(id); }
            json!({"ok":true,"result":v})
        }
        Err(e) if e.kind()==io::ErrorKind::TimedOut => failure("TIMEOUT","The call ran out of time"),
        // Matched on the text too: a Codex error can be `InvalidData` (a serde error) without being a BAD_JSON.
        Err(e) if e.kind()==io::ErrorKind::InvalidData && e.to_string()==crate::claude::ONE_SHOT_BAD_JSON => failure("BAD_JSON",crate::claude::ONE_SHOT_BAD_JSON),
        Err(e) => failure("PROVIDER_ERROR",&e.to_string()),
    }
}

#[cfg(all(test, unix))]
mod completion_tests {
    use super::*;
    use crate::claude::one_shot_fake::FakeCli;

    fn request(extra: Value) -> Value {
        let mut r = json!({"provider":"claude","model":"claude-haiku-4-5","system":"s","prompt":"p","timeoutMs":10000});
        r.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        r
    }

    /// TS `pickClaude`: no `accountId` takes the least used account (not the router's round-robin first), names it
    /// in the answer, and leaves the chats' round-robin cursor where it was.
    #[tokio::test]
    async fn an_extension_claude_call_runs_on_the_least_used_account() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        crate::accounts::seed_claude_account(&server, "a1", "sk-ant-oat-test-a1");
        crate::accounts::seed_claude_account(&server, "a2", "sk-ant-oat-test-a2");
        crate::accounts::seed_claude_usage(&server, "a1", 0.5, 0.1);
        crate::accounts::seed_claude_usage(&server, "a2", 0.1, 0.1);
        let cli = FakeCli::new(dir.path());
        let answer = run_completion_with_clis(&server, &cli.path, None, &request(json!({}))).await;
        assert_eq!(answer["ok"], true, "{answer}");
        assert_eq!(answer["result"]["accountId"], "a2");
        assert_eq!(cli.oauth_token().as_deref(), Some("sk-ant-oat-test-a2"));
        assert_eq!(cli.flag("--model").as_deref(), Some("claude-haiku-4-5"));
        assert_eq!(crate::accounts::round_robin_cursor(&server), None);
    }

    /// TS `pickClaude` with `accountId`: the named account when it can serve, even if it is not the least used; an
    /// unknown one is `BAD_REQUEST` and runs nothing.
    #[tokio::test]
    async fn an_extension_claude_call_takes_a_named_account() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        crate::accounts::seed_claude_account(&server, "a1", "sk-ant-oat-test-a1");
        crate::accounts::seed_claude_account(&server, "a2", "sk-ant-oat-test-a2");
        crate::accounts::seed_claude_usage(&server, "a1", 0.5, 0.1);
        let cli = FakeCli::new(dir.path());
        let answer = run_completion_with_clis(&server, &cli.path, None, &request(json!({"accountId":"a1"}))).await;
        assert_eq!(answer["ok"], true, "{answer}");
        assert_eq!(answer["result"]["accountId"], "a1");
        assert_eq!(cli.oauth_token().as_deref(), Some("sk-ant-oat-test-a1"));

        let other = tempfile::tempdir().unwrap();
        let unused = FakeCli::new(other.path());
        let refused = run_completion_with_clis(&server, &unused.path, None, &request(json!({"accountId":"nope"}))).await;
        assert_eq!(refused["error"]["code"], "BAD_REQUEST", "{refused}");
        assert_eq!(refused["error"]["message"], "accountId does not name an active Claude account");
        assert!(!other.path().join("one-shot-fake.json").exists(), "a refused call must not start the CLI");
    }

    /// TS `readOneShotRun`: a CLI that gives up on the structured answer is `BAD_JSON` (which the shim retries once,
    /// as TS `runWithSchema`), not a provider error.
    #[tokio::test]
    async fn a_claude_call_whose_cli_gives_up_on_the_schema_is_bad_json() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let cli = FakeCli::answering(dir.path(), r#"{"type": "result", "subtype": "error_max_structured_output_retries", "is_error": true, "usage": {"input_tokens": 1, "output_tokens": 1}}"#);
        let answer = run_completion_with_clis(&server, &cli.path, None, &request(json!({"jsonSchema":{"type":"object"}}))).await;
        assert_eq!(answer["error"]["code"], "BAD_JSON", "{answer}");
        assert_eq!(answer["error"]["message"], "Claude gave no answer that fits the schema");
    }

    /// TS `pickCodex` with `accountId`: the named account's `CODEX_HOME` when it is not disabled or refused; an unknown
    /// one is `BAD_REQUEST`.
    #[tokio::test]
    async fn an_extension_codex_call_runs_in_the_picked_accounts_home() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        // c0 comes first, so the pick would take it; naming c1 must run in c1's home.
        let first = dir.path().join("codex-home-c0");
        std::fs::create_dir_all(&first).unwrap();
        crate::accounts::seed_codex_account(&server, "c0", &first);
        let home = dir.path().join("codex-home-c1");
        std::fs::create_dir_all(&home).unwrap();
        crate::accounts::seed_codex_account(&server, "c1", &home);
        let log = dir.path().join("codex-env");
        let fake = dir.path().join("fake-codex.sh");
        crate::test_fakes::write_fake(&fake, &format!("#!/bin/sh\nprintf '%s' \"$CODEX_HOME\" > {log:?}\nexit 1\n"));
        let codex = |extra: Value| { let mut r = request(extra); r["provider"] = json!("codex"); r["model"] = json!(""); r };

        let _ = run_completion_with_clis(&server, Path::new("/nonexistent-claude"), Some(fake.as_os_str()), &codex(json!({}))).await;
        assert_eq!(std::fs::read_to_string(&log).unwrap(), first.to_str().unwrap());
        let _ = run_completion_with_clis(&server, Path::new("/nonexistent-claude"), Some(fake.as_os_str()), &codex(json!({"accountId":"c1"}))).await;
        assert_eq!(std::fs::read_to_string(&log).unwrap(), home.to_str().unwrap());

        let refused = run_completion_with_clis(&server, Path::new("/nonexistent-claude"), Some(fake.as_os_str()), &codex(json!({"accountId":"nope"}))).await;
        assert_eq!(refused["error"]["code"], "BAD_REQUEST", "{refused}");
        assert_eq!(refused["error"]["message"], "accountId does not name an active Codex account");
    }
}

#[cfg(test)]
mod list_models_tests {
    use super::*;

    #[test]
    fn the_claude_ids_of_ai_list_models_carry_5_6_and_what_the_cli_reported() {
        let home = tempfile::tempdir().unwrap();
        crate::chat::claude_models::remember(home.path(), &json!([{"value": "claude-opus-5-7"}]));
        let reply = list_models_reply(&json!(7), crate::chat::claude_models::ids(home.path()), &[json!({"value": "gpt-x"}), json!({"nope": 1})]);
        let claude: Vec<&str> = reply["result"]["claude"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        for id in ["claude-opus-5-6", "claude-sonnet-5-6", "claude-opus-5-7"] {
            assert!(claude.contains(&id), "{id}");
        }
        assert_eq!((reply["id"].clone(), reply["result"]["codex"].clone()), (json!(7), json!(["gpt-x"])));
    }
}
