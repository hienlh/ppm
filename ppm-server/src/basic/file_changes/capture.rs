use super::{now,record_name};
use crate::{files::project::Project,Server};
use serde_json::{json,Value};
use sha2::{Digest,Sha256};
use std::{fs,io::{Read,Write},path::Path};

/// How long the CLI waits on a hook that may hold a card (`PERMISSION_HOOK_TIMEOUT_SECONDS` in TS):
/// the longest a timer can wait, i.e. until the person answers.
pub(crate) const PERMISSION_HOOK_TIMEOUT_SECONDS: u64 = 2_147_483_647 / 1000;

/// The CLI's hooks for a chat. `hard_limits`: Bypass's one check (`hardLimitHook`), installed last
/// and only while "Always-ask limits also in Bypass" is on when the CLI starts.
pub(crate) fn hooks(bypass:bool,hard_limits:bool)->Value {
    let matcher=json!({"matcher":"Write|Edit|MultiEdit|NotebookEdit","hookCallbackIds":["capture-write"]});
    let mut pre=vec![matcher.clone()];
    if bypass {
        pre.push(json!({
            "matcher":"Bash|PowerShell",
            "hookCallbackIds":["heavy-gate"],
            "timeout":crate::memory_guard::heavy_gate::SHELL_GATE_HOOK_TIMEOUT_SECONDS
        }));
        if hard_limits {
            pre.push(json!({"matcher":".*","hookCallbackIds":["hard-limit"],"timeout":PERMISSION_HOOK_TIMEOUT_SECONDS}));
        }
    } else {
        pre.push(json!({"hookCallbackIds":["approve-write"]}));
    }
    json!({"subtype":"initialize","hooks":{"PreToolUse":pre,"PostToolUse":[matcher],"PostToolUseFailure":[matcher]}})
}

pub(crate) fn observe(server:&Server,session:&str,cwd:&Path,input:&Value)->std::io::Result<()> {
    if !super::valid(session){return Ok(());}
    let event=input["hook_event_name"].as_str().unwrap_or("");
    if !matches!(event,"PreToolUse"|"PostToolUse"|"PostToolUseFailure"){return Ok(());}
    let key=match input["tool_name"].as_str(){Some("Write"|"Edit"|"MultiEdit")=>"file_path",Some("NotebookEdit")=>"notebook_path",_=>return Ok(())};
    let Some(raw)=input["tool_input"][key].as_str().filter(|s|!s.is_empty()) else{return Ok(())};
    let resolved=super::resolve_in(&cwd.to_string_lossy(),raw);
    let path=resolved.to_string_lossy();
    let reader=Project::system(&server.home,server.protected.clone()).map_err(|e|std::io::Error::other(e.1))?;
    const LIMIT:u64=5*1024*1024;
    let mut snapshot=json!({"path":path,"existed":true,"capturedAt":now()});
    let mut state=json!({});
    match reader.file(&path){
        Ok(f)=>{
            let m=f.metadata()?;
            if m.len()>LIMIT {snapshot["tooLarge"]=json!(true);state["k"]=json!("large");state["h"]=json!(format!("large:{}:{}",m.len(),m.modified()?.duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs_f64()*1000.0));}
            else {
                let mut b=Vec::new();f.take(LIMIT+1).read_to_end(&mut b)?;
                if b.len() as u64>LIMIT {return Ok(());}
                if b.iter().take(8000).any(|b|*b==0){snapshot["binary"]=json!(true);state["k"]=json!("binary");}
                else {let text=String::from_utf8_lossy(&b);snapshot["content"]=json!(text);state["f"]=json!(text);}
                state["h"]=json!(&format!("{:x}",Sha256::digest(&b))[..16]);
            }
        }
        Err(e) if e.0==axum::http::StatusCode::NOT_FOUND=>{snapshot["existed"]=json!(false);state["h"]=Value::Null;}
        Err(_)=>return Ok(()),
    }
    let dir=server.home.join("session-baselines").join(session);
    let name=record_name(&path);
    fs::create_dir_all(&dir)?;
    if event=="PreToolUse" && !dir.join(&name).exists(){
        let mut tmp=tempfile::NamedTempFile::new_in(&dir)?;
        serde_json::to_writer(&mut tmp,&snapshot)?;
        if let Err(e)=tmp.persist_noclobber(dir.join(&name)){if e.error.kind()!=std::io::ErrorKind::AlreadyExists{return Err(e.error);}}
    }
    let Some(call)=input["tool_use_id"].as_str().filter(|s|!s.is_empty()) else{return Ok(())};
    let folder=dir.join("history");
    fs::create_dir_all(&folder)?;
    let mut file=fs::OpenOptions::new().create(true).append(true).open(folder.join(name).with_extension("jsonl"))?;
    let size=file.metadata()?.len();
    let mut out=Vec::new();
    if size==0 {serde_json::to_writer(&mut out,&json!({"path":path}))?;out.push(b'\n');}
    if size>16*1024*1024 {state.as_object_mut().unwrap().remove("f");state["k"]=json!("cap");}
    state["c"]=json!(call);state["p"]=json!(if event=="PreToolUse"{"b"}else{"a"});state["t"]=json!(jiff::Timestamp::now().as_millisecond());
    serde_json::to_writer(&mut out,&state)?;out.push(b'\n');file.write_all(&out)
}
