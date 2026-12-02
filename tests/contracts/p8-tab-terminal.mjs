// Paired contract for the AI's terminal tools on /api/tab-tools-mcp (`read_terminal`, `run_in_terminal`) against the pinned
// TypeScript, through the real Claude CLI scripted by the fake Anthropic API (`TABTOOL: [[name,input],…]`). Every shell is a scratch
// bash (`SHELL=/bin/bash`, HOME the suite's disposable home, prompt `$ `); no user terminal is involved.
//  - run_in_terminal refused before any shell starts: no command, two lines, a hidden character, too long, a cwd that is no folder;
//  - the device's side: refused (the shell is killed), confirmed, never answered (the command is typed anyway), no device at all;
//  - the shell's side: a start-up question on its last line (nothing typed), a shell that exits at once;
//  - the typed command waits for Enter, carries the AI-chat mark, and is read back after the "user" ran it in a tab resized to 30
//    columns (wrapped rows joined) — as a single terminal, a terminal picked by id, and the overview of several, the most recent
//    output first, with a terminal the user opened in the project folder and not one opened elsewhere.
import assert from "node:assert/strict";
import {mkdirSync,writeFileSync,rmSync} from "node:fs";
import {runPaired,toolText} from "./p8-assistant-tools-lib.mjs";

const H=process.env.HOME;
const root=H+"/tabterm";

await runPaired("AI terminal tools",async kit=>{
  const {call,rec,label,port,token}=kit;
  rmSync(root,{recursive:true,force:true});
  mkdirSync(root+"/app/sub",{recursive:true});mkdirSync(root+"/elsewhere",{recursive:true});
  writeFileSync(root+"/app/notes.txt","x\n");
  // A login bash with a fixed prompt; marker files make the next shell ask a question or exit as it starts.
  writeFileSync(H+"/.bash_profile",[
    "PS1='$ '","PROMPT_COMMAND=","unset HISTFILE",
    "[ -f ~/tabterm/ask ] && { printf 'Update the plugins now? [y/N] '; read -r answer; }",
    "[ -f ~/tabterm/exit ] && exit 0",""].join("\n"));
  assert.equal((await call("POST","/api/projects",{path:root+"/app",name:"app"}))[0],201);
  const chat=(await call("POST","/api/project/app/chat/sessions",{providerId:"claude",title:"Terminal tools"}))[1].data.id;

  // Terminal ids are random on both servers: each is named by the order it first appeared.
  const ids=[];
  const name=id=>{if(!ids.includes(id))ids.push(id);return "T"+(ids.indexOf(id)+1);};
  const shown=text=>{
    let out=text;
    for(const id of ids)out=out.replace(new RegExp(id+"|"+id.slice(0,8),"gi"),name(id));
    return out.replace(/last output (just now|\d+ (s|min|h) ago|\d+ days ago)/g,"last output AGO");
  };

  // One turn; `answer(request)` answers each `tab_open` (null: never answered).
  async function turn(items,answer=()=>({opened:true}),query=""){
    const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/app/chat/"+chat+"?providerId=claude&token="+encodeURIComponent(token)+query);
    const out={asked:[],results:[],errors:[],cards:[]};
    let sent=false;
    try{
      await new Promise((resolve,reject)=>{
        const timer=setTimeout(()=>reject(Error(label+" terminal tools turn timed out")),90000);
        ws.onmessage=e=>{
          const f=JSON.parse(e.data);
          if(f.type==="session_state"&&!sent){sent=true;ws.send(JSON.stringify({type:"message",content:"TABTOOL: "+JSON.stringify(items),permissionMode:"bypassPermissions",clientMessageId:crypto.randomUUID()}));}
          if(f.type==="tab_open"){
            const {type,requestId,...request}=f;
            if(request.terminalId)name(request.terminalId);
            out.asked.push(request);
            const a=answer(request);
            if(a)ws.send(JSON.stringify({type:"tab_open_result",requestId,...a}));
          }
          if(f.type==="approval_request")out.cards.push(f.tool);
          if(f.type==="tool_result"){out.results.push(toolText(f.output));out.errors.push(f.isError===true);}
          if(f.type==="done"){clearTimeout(timer);resolve();}
        };
      });
    }finally{ws.close();}
    return out;
  }
  const run=async(step,items,answer,query)=>{
    const out=await turn(items,answer,query);
    assert.deepEqual(out.cards,[],step+": a card was shown");
    assert.equal(out.results.length,items.length,step+": every call answers: "+JSON.stringify(out.results));
    rec(step,JSON.parse(shown(JSON.stringify({calls:items.map(([tool,input],i)=>[tool,input,out.results[i],out.errors[i]]),asked:out.asked}))));
    return out;
  };

  // A terminal tab on the "user's device": opens (or attaches to) a terminal, types, and collects what it prints.
  function tab(id,cwd){
    const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/app/terminal/"+id+"?token="+encodeURIComponent(token)+(cwd?"&cwd="+encodeURIComponent(cwd):""));
    let text="",session=null,notify;
    ws.onmessage=({data})=>{
      const s=String(data);
      try{const f=JSON.parse(s);if(f.type==="session"){session=f.id;notify?.();return;}if(f.type)return;}catch{}
      text+=s;notify?.();
    };
    const until=async(test,what)=>{
      const deadline=Date.now()+10000;
      while(!test()){
        if(Date.now()>deadline)throw Error(label+" terminal tab: "+what+"; printed "+JSON.stringify(text.slice(-300)));
        await new Promise(r=>{notify=r;setTimeout(r,80);});
      }
    };
    return {ws,until,send:s=>ws.send(s),text:()=>text,session:()=>session};
  }

  await run("nothing to read yet",[["read_terminal",{}]]);
  await run("run_in_terminal refused before any shell starts",[
    ["run_in_terminal",{}],["run_in_terminal",{command:"  "}],["run_in_terminal",{command:"echo a\necho b"}],
    ["run_in_terminal",{command:"echo\ta"}],["run_in_terminal",{command:"echo ‮evil"}],["run_in_terminal",{command:"echo a"}],
    ["run_in_terminal",{command:"x".repeat(4001)}],["run_in_terminal",{command:"ls",cwd:"missing"}],
    ["run_in_terminal",{command:"ls",cwd:"notes.txt"}],["run_in_terminal",{command:"ls",cwd:5}]]);
  await run("read_terminal refused",[["read_terminal",{lines:0}],["read_terminal",{lines:1001}],["read_terminal",{lines:2.5}],["read_terminal",{lines:"5"}]]);

  // The device cannot open the tab: the shell goes, nothing was typed.
  await run("the device refuses",[["run_in_terminal",{command:"echo refused"}]],()=>({opened:false,error:"no room\nin the dock"}));
  // A chat whose only socket is no screen has no device to ask.
  await run("no device",[["run_in_terminal",{command:"echo nobody"}]],undefined,"&viewer=0");
  await run("nothing was left open",[["read_terminal",{}]]);

  // The device confirms: the command waits at the prompt of a shell started in `sub`, with the AI-chat mark on.
  const typed=await run("the command is typed",[["run_in_terminal",{command:"printf '%s\\n' alpha beta \"mark=$PPM_AI_CHAT\" "+"z".repeat(50),cwd:"sub"}]]);
  const first=typed.asked[0].terminalId;
  await run("typed, not run",[["read_terminal",{}]]);

  // The user opens it in a tab 30 columns wide and presses Enter.
  const user=tab(first);
  await user.until(()=>user.session()===first,"attached");
  user.send("\x01RESIZE:30,12");
  await Bun.sleep(300);
  user.send("\r");
  await user.until(()=>user.text().includes("mark=1")&&user.text().slice(user.text().indexOf("mark=1")).includes("z".repeat(50)),"the command ran");
  await Bun.sleep(600);
  await run("what the command printed",[["read_terminal",{}],["read_terminal",{lines:2}],["read_terminal",{terminal:first.slice(0,8).toUpperCase(),lines:3}]]);
  user.ws.close();

  // A device that never answers: the command is still typed, for a tab that may or may not show it.
  await run("the device never answers",[["run_in_terminal",{command:"echo late"}]],()=>null);

  // A shell that asks a question as it starts gets nothing typed; one that exits at once is gone.
  writeFileSync(root+"/ask","");
  await run("a start-up question",[["run_in_terminal",{command:"echo asked"}]]);
  rmSync(root+"/ask");

  // Terminals the user opened: one in the project folder is readable, one elsewhere is not.
  const own=tab("new");
  await own.until(()=>own.session()&&own.text().includes("$ "),"user terminal started");
  name(own.session());
  const away=tab("new",root+"/elsewhere");
  await away.until(()=>away.session()&&away.text().includes("$ "),"elsewhere terminal started");
  name(away.session());
  away.send("echo far-away\r");
  await away.until(()=>away.text().includes("far-away\r\n"),"elsewhere printed");
  await Bun.sleep(300);
  own.send("echo user-terminal\r");
  await own.until(()=>own.text().includes("user-terminal\r\n"),"user terminal printed");
  await Bun.sleep(600);
  await run("several terminals",[["read_terminal",{}],["read_terminal",{lines:1}]]);
  await run("a terminal that is not this chat's",[["read_terminal",{terminal:away.session()}],["read_terminal",{terminal:"abc"}],["read_terminal",{terminal:7}]]);
  own.ws.close();away.ws.close();

  // Switched off in Settings → Tools: run_in_terminal no longer points at read_terminal, and read_terminal itself refuses.
  assert.equal((await call("PUT","/api/settings/ai",{ppm_tools:{read_terminal:false}}))[0],200);
  const after=await run("read_terminal off",[["run_in_terminal",{command:"echo hint"}]]);
  assert.equal(after.asked.length,1);

  // A shell that exits as it starts (deviation, docs/deviations.md): the reference's Bun terminal never reads as closed when its
  // shell exits, so it waits the full 8 s, types into the dead terminal and answers success; ppm-rs sees the exit and says so.
  // Both ask the device the same way; the answers are checked per server and only the request is compared.
  writeFileSync(root+"/exit","");
  const gone=await turn([["run_in_terminal",{command:"echo gone",cwd:root+"/elsewhere"}]]);
  rmSync(root+"/exit");
  assert.deepEqual(gone.cards,[]);
  const goneText=shown(gone.results[0]??"");
  if(label==="rust")assert.equal(goneText,"The shell exited before the command could be typed; give the user the command to run instead.");
  else assert.match(goneText,/^Typed the command into a new terminal \(T\d+, started in ~\/tabterm\/elsewhere\)/);
  rec("the shell exits: the device is asked",JSON.parse(shown(JSON.stringify(gone.asked))));
  rmSync(H+"/.bash_profile");
  return kit.log;
},{scrub:s=>s.replaceAll(root,"<ROOT>")});
