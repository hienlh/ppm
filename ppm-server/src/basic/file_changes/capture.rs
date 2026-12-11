use super::{now,record_name};
use crate::{files::project::Project,Server};
use serde_json::{json,Value};
use sha2::{Digest,Sha256};
use std::{fs,io::{Read,Write},path::Path};

/// How long the CLI waits on a hook that may hold a card (`PERMISSION_HOOK_TIMEOUT_SECONDS` in TS):
/// the longest a timer can wait, i.e. until the person answers.
pub(crate) const PERMISSION_HOOK_TIMEOUT_SECONDS: u64 = 2_147_483_647 / 1000;

const LIMIT:u64=5*1024*1024;

/// What a file held before a change (`BaselineSource`): its bytes, nothing (it did not exist), or too much to keep.
#[derive(Clone,Debug,PartialEq)]
pub(crate) enum Source { Bytes(Vec<u8>), Absent, TooLarge }

/// The CLI's hooks for a chat. A switchable chat's mode can change while its CLI runs (`chat/live_mode.rs`), and the
/// CLI's hooks are fixed when it starts, so it gets every PreToolUse hook either mode uses and each stands aside in the
/// mode it is not for, read per call (TS `buildToolHooks`' `bypass()`): Bypass's heavy-command gate and its hard-limit
/// check (`hardLimitHook`, which also stands aside while "Always-ask limits also in Bypass" is off), and every other
/// mode's permission hook (`approve-write`). A PPM Assistant chat or an extension-bound one never runs in Bypass and gets
/// the permission hook alone. A shell call's bracket (`shell.rs`) starts from the hook that answers its PreToolUse and
/// ends at `capture-shell`.
pub(crate) fn hooks(switchable:bool)->Value {
    let matcher=json!({"matcher":"Write|Edit|MultiEdit|NotebookEdit","hookCallbackIds":["capture-write"]});
    let shell=json!({"matcher":super::shell::SHELL_TOOLS_MATCHER,"hookCallbackIds":[super::shell::END_CALLBACK]});
    let mut pre=vec![matcher.clone()];
    if switchable {
        pre.push(json!({
            "matcher":super::shell::SHELL_TOOLS_MATCHER,
            "hookCallbackIds":["heavy-gate"],
            "timeout":crate::memory_guard::heavy_gate::SHELL_GATE_HOOK_TIMEOUT_SECONDS
        }));
        pre.push(json!({"matcher":".*","hookCallbackIds":["hard-limit"],"timeout":PERMISSION_HOOK_TIMEOUT_SECONDS}));
    }
    pre.push(json!({"hookCallbackIds":["approve-write"]}));
    json!({"subtype":"initialize","hooks":{"PreToolUse":pre,"PostToolUse":[shell.clone(),matcher.clone()],"PostToolUseFailure":[shell,matcher]}})
}

/// A baseline record and a history state for bytes (`recordFrom` / `stateOf`).
fn of_bytes(path:&str,b:&[u8])->(Value,Value){
    let mut snapshot=json!({"path":path,"existed":true,"capturedAt":now()});
    let mut state=json!({});
    if b.iter().take(8000).any(|b|*b==0){snapshot["binary"]=json!(true);state["k"]=json!("binary");}
    else {let text=String::from_utf8_lossy(b);snapshot["content"]=json!(text);state["f"]=json!(text);}
    state["h"]=json!(&format!("{:x}",Sha256::digest(b))[..16]);
    (snapshot,state)
}

/// The same for a state read earlier or worked out (a shell command's "before").
fn of_source(path:&str,source:&Source)->(Value,Value){
    match source {
        Source::Bytes(b) if b.len() as u64<=LIMIT=>of_bytes(path,b),
        Source::Bytes(_)|Source::TooLarge=>(json!({"path":path,"existed":true,"tooLarge":true,"capturedAt":now()}),json!({"h":"large","k":"large"})),
        Source::Absent=>(json!({"path":path,"existed":false,"capturedAt":now()}),json!({"h":null})),
    }
}

/// The file on disk now as a baseline record and a history state; None when it cannot be read (not a file, guarded).
fn read_now(server:&Server,path:&str)->std::io::Result<Option<(Value,Value)>>{
    let reader=Project::system(&server.home,server.protected.clone()).map_err(|e|std::io::Error::other(e.1))?;
    match reader.file(path){
        Ok(f)=>{
            let m=f.metadata()?;
            if m.len()>LIMIT {
                let h=format!("large:{}:{}",m.len(),m.modified()?.duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs_f64()*1000.0);
                return Ok(Some((json!({"path":path,"existed":true,"tooLarge":true,"capturedAt":now()}),json!({"k":"large","h":h}))));
            }
            let mut b=Vec::new();f.take(LIMIT+1).read_to_end(&mut b)?;
            if b.len() as u64>LIMIT {return Ok(None);}
            Ok(Some(of_bytes(path,&b)))
        }
        Err(e) if e.0==axum::http::StatusCode::NOT_FOUND=>Ok(Some(of_source(path,&Source::Absent))),
        Err(_)=>Ok(None),
    }
}

/// Keeps `snapshot` as the session's "before" unless one is kept already (the first capture wins); true when kept now.
fn persist(dir:&Path,name:&str,snapshot:&Value)->std::io::Result<bool>{
    if dir.join(name).exists(){return Ok(false);}
    fs::create_dir_all(dir)?;
    let mut tmp=tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut tmp,snapshot)?;
    match tmp.persist_noclobber(dir.join(name)){
        Ok(_)=>Ok(true),
        Err(e) if e.error.kind()==std::io::ErrorKind::AlreadyExists=>Ok(false),
        Err(e)=>Err(e.error),
    }
}

/// One state of `path` in the session's history, just before (`b`) or after (`a`) `call`.
fn append(dir:&Path,name:&str,path:&str,call:&str,before:bool,mut state:Value)->std::io::Result<()>{
    let folder=dir.join("history");
    fs::create_dir_all(&folder)?;
    let mut file=fs::OpenOptions::new().create(true).append(true).open(folder.join(name).with_extension("jsonl"))?;
    let size=file.metadata()?.len();
    let mut out=Vec::new();
    if size==0 {serde_json::to_writer(&mut out,&json!({"path":path}))?;out.push(b'\n');}
    if size>16*1024*1024 {state.as_object_mut().unwrap().remove("f");state["k"]=json!("cap");}
    state["c"]=json!(call);state["p"]=json!(if before{"b"}else{"a"});state["t"]=json!(jiff::Timestamp::now().as_millisecond());
    serde_json::to_writer(&mut out,&state)?;out.push(b'\n');file.write_all(&out)
}

/// Whether the session already keeps a "before" for `path` (`hasBaseline`).
pub(crate) fn has_baseline(home:&Path,session:&str,path:&str)->bool {
    super::valid(session) && home.join("session-baselines").join(session).join(record_name(path)).exists()
}

/// Keeps a "before" that was not read just ahead of the change (`recordBaseline`); true when this call kept it.
pub(crate) fn record_baseline(home:&Path,session:&str,path:&str,source:&Source)->bool {
    if !super::valid(session){return false;}
    let dir=home.join("session-baselines").join(session);
    persist(&dir,&record_name(path),&of_source(path,source).0).unwrap_or_else(|e|{
        log_warn!("session-baselines", "record failed for {path}: {e}");
        false
    })
}

/// Records `path` as it is just before or after `call` changes it (`observeFile`): read from disk, or given as `source`
/// when it was read earlier. Never fails.
pub(crate) fn observe_state(server:&Server,session:&str,path:&str,call:&str,before:bool,source:Option<&Source>){
    if !super::valid(session)||call.is_empty(){return;}
    let state=match source {
        Some(source)=>of_source(path,source).1,
        None=>match read_now(server,path){Ok(Some((_,state)))=>state,_=>return},
    };
    let dir=server.home.join("session-baselines").join(session);
    if let Err(e)=append(&dir,&record_name(path),path,call,before,state){
        log_warn!("session-history", "observation failed: {e}");
    }
}

pub(crate) fn observe(server:&Server,session:&str,cwd:&Path,input:&Value)->std::io::Result<()> {
    if !super::valid(session){return Ok(());}
    let event=input["hook_event_name"].as_str().unwrap_or("");
    if !matches!(event,"PreToolUse"|"PostToolUse"|"PostToolUseFailure"){return Ok(());}
    let key=match input["tool_name"].as_str(){Some("Write"|"Edit"|"MultiEdit")=>"file_path",Some("NotebookEdit")=>"notebook_path",_=>return Ok(())};
    let Some(raw)=input["tool_input"][key].as_str().filter(|s|!s.is_empty()) else{return Ok(())};
    let resolved=super::resolve_in(&cwd.to_string_lossy(),raw);
    let path=resolved.to_string_lossy();
    let Some((snapshot,state))=read_now(server,&path)? else{return Ok(())};
    let dir=server.home.join("session-baselines").join(session);
    let name=record_name(&path);
    fs::create_dir_all(&dir)?;
    if event=="PreToolUse"{persist(&dir,&name,&snapshot)?;}
    let Some(call)=input["tool_use_id"].as_str().filter(|s|!s.is_empty()) else{return Ok(())};
    append(&dir,&name,&path,call,event=="PreToolUse",state)
}
