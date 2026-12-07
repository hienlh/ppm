import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { Database } from "bun:sqlite";

// ppm/36 G12(a): what each server numbers (`streamSeq`) and replays on `resync` while a card is held, per port.
const g12a = {};

const rsPort = Number(process.env.PPM_RS_PORT || 8303);
const tsPort = Number(process.env.PPM_TS_PORT || 8305);
for (const [port, home, file, sql] of [
  [tsPort, process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
  [rsPort, process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
]) {
  assert(home.startsWith("/scratch/"));
  const db = new Database(home + "/" + file, { readonly: true });
  const { token } = db.query(sql).get();
  db.close();
  const root = mkdtempSync("/tmp/git-contract-");
  const request = async (path, body, method) => {
    const res = await fetch("http://127.0.0.1:" + port + path, {
      method: method ?? (body ? "POST" : "GET"),
      headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
      body: body && JSON.stringify(body),
    });
    return [res.status, await res.json()];
  };
  assert.equal((await request("/api/projects", {name:"review",path:root}))[0], 201);
  for(const [mode,approved] of [["default",false],["default",true],["acceptEdits",true],["plan",true],["bypassPermissions",true],[undefined,true],["configured",true]]){
    if(mode==="configured")assert.equal((await request("/api/settings/ai",{providers:{claude:{permission_mode:"default"}}},"PUT"))[0],200);
    const [status,body]=await request("/api/project/review/chat/sessions",{providerId:"claude",title:"Approval fixture"});
    assert.equal(status,201);
    const url="ws://127.0.0.1:"+port+"/ws/project/review/chat/"+body.data.id+"?providerId=claude&token="+encodeURIComponent(token);
    const ws=new WebSocket(url);
    const observer=new WebSocket(url);
    const marker="approval-"+mode+approved;
    const cards=new Set();
    let requestId;
    const frames=[];
    const clientMessageId=crypto.randomUUID();
    const numbered=[];
    let replay;
    await new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>reject(new Error("approval timed out: "+frames.join(","))),20000);
      const ready=new Set();
      for(const [index,socket] of [ws,observer].entries()){
        socket.onmessage=event=>{
          const f=JSON.parse(event.data);frames.push(index+":"+f.type);
          if(index===0 && typeof f.streamSeq==="number")numbered.push(f.type);
          if(index===1 && f.type==="turn_events")replay=f.events.map(e=>e.type);
          if(f.type==="session_state"){
            ready.add(index);
            if(ready.size===2)ws.send(JSON.stringify({type:"message",content:"RUN: printf x >> "+marker,permissionMode:mode==="configured"?undefined:mode,clientMessageId}));
          }
          if(f.type==="approval_request"){
            cards.add(index);
            assert.equal(f.tool,"Bash");
            if(requestId)assert.equal(f.requestId,requestId);
            requestId=f.requestId;
            if(cards.size===2){
              if(mode==="default" && !approved){
                (async()=>{
                  // The status list is built from trace rows, which both servers write a moment after the card goes out: poll briefly instead of racing it.
                  let st1,row1;
                  for(let tries=0;tries<50;tries++){
                    [,st1]=await request("/api/chat/sessions/status?project=review");
                    row1=st1.data.sessions.find(s=>s.sessionId===body.data.id);
                    if(row1?.pending)break;
                    await Bun.sleep(100);
                  }
                  assert(row1?.pending,"global status must expose pending approval while held; chat "+body.data.id+" sessions "+JSON.stringify(st1.data.sessions.map(s=>({id:s.sessionId,waiting:s.waitingFor,pending:s.pending,phase:s.phase}))));
                  assert.equal(row1.pending.kind,"approval");
                  assert.equal(row1.pending.tool,"Bash");
                  assert.equal(row1.pending.requestId,requestId);
                  assert.equal(typeof row1.pending.since,"string");
                  await Bun.sleep(60);
                  const [,st2]=await request("/api/chat/sessions/status?project=review");
                  const row2=st2.data.sessions.find(s=>s.sessionId===body.data.id);
                  assert.equal(row2?.pending?.since,row1.pending.since,"pending.since must remain stable across polls");
                  console.log("PASS port",port,"GET /api/chat/sessions/status pending.since stays stable while card is held");
                  observer.send(JSON.stringify({type:"resync"}));
                  for(let tries=0;tries<100 && !replay;tries++)await Bun.sleep(50);
                  observer.send(JSON.stringify({type:"approval_response",requestId,approved}));
                })().catch(err=>{clearTimeout(timer);reject(err);});
              }else{
                observer.send(JSON.stringify({type:"approval_response",requestId,approved}));
              }
            }
          }
          if(index===0 && !approved && f.type==="tool_result") assert.equal(f.isError,true);
          if(index===0 && f.type==="done"){clearTimeout(timer);resolve();}
        };
        socket.onerror=()=>{clearTimeout(timer);reject(new Error("socket failed"))};
      }
    }).finally(()=>{ws.close();observer.close()});
    assert.equal(cards.size,mode==="bypassPermissions"?0:2,frames.join(","));
    if(mode==="default" && !approved)g12a[port]={numbered,replay:replay??null};
    if(mode==="default" && !approved){
      const second=new WebSocket(url);
      let asked=false;
      try{
        await new Promise((resolve,reject)=>{
          const timer=setTimeout(()=>reject(Error("no completion after reconnect")),20000);
          second.onmessage=e=>{
            const f=JSON.parse(e.data);
            if(f.type==="session_state"){
              assert.equal(f.permissionMode,"default");
              second.send(JSON.stringify({type:"message",content:"RUN: printf x >> reopen",clientMessageId:crypto.randomUUID()}));
            }
            if(f.type==="approval_request"){asked=true;second.send(JSON.stringify({type:"approval_response",requestId:f.requestId,approved:false}));}
            if(f.type==="done"){clearTimeout(timer);resolve();}
          };
        });
      }finally{second.close();}
      assert(asked,"omitting the mode must preserve Ask on reconnect");
      console.log("PASS port",port,"reconnect restores Ask and the next tool requires approval");
    }
    const file=Bun.file(root+"/"+marker);
    if(approved && mode!=="plan")assert.equal(await file.text(),"x");
    else assert.equal(await file.exists(),false);
    console.log("PASS port",port,"Bash approvals",mode,cards.size,"decision",approved,"matches filesystem");
  }
  const [,background]=await request("/api/project/review/chat/sessions",{providerId:"claude",title:"Backgrounded Bash"});
  const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/review/chat/"+background.data.id+"?providerId=claude&token="+encodeURIComponent(token));
  const frames=[];
  ws.onmessage=e=>frames.push(JSON.parse(e.data));
  async function waitFor(test){
    for(let n=0;n<250;n++){const value=frames.find(test);if(value)return value;await Bun.sleep(80);}
    throw Error("Background fixture timeout "+port+" "+frames.map(f=>f.type+(f.resultSubtype?":"+f.resultSubtype:"")).join(","));
  }
  function send(content,now=false){ws.send(JSON.stringify({type:"message",content,queued:now,sendNow:now,permissionMode:"bypassPermissions",clientMessageId:crypto.randomUUID()}));}
  try{
    await waitFor(f=>f.type==="session_state");
    send("RUN: sleep 8 && printf completed > sleep.finished");
    await waitFor(f=>f.type==="tool_use" && f.tool==="Bash");
    await Bun.sleep(4000);
    send("fixture background follow-up",true);
    await waitFor(f=>f.type==="tool_result" && JSON.stringify(f).includes("manually backgrounded"));
    const done=await waitFor(f=>f.type==="done");
    assert.equal(done.resultSubtype,"success");
    assert(frames.slice(0,frames.indexOf(done)).filter(f=>f.type==="text").map(f=>f.content).join("").includes("FOLLOW-UP RECEIVED"),"the model must read the queued message before the first done");
    const notification=await waitFor(f=>f.type==="subagent_status" && f.status==="completed");
    assert(frames.indexOf(notification)>frames.indexOf(done));
    await waitFor(f=>frames.indexOf(f)>frames.indexOf(notification) && f.type==="text" && f.content);
    await waitFor(f=>frames.indexOf(f)>frames.indexOf(notification) && f.type==="done");
    assert.equal(await Bun.file(root+"/sleep.finished").text(),"completed");
    assert(!frames.some(f=>f.type==="error"||f.type==="turn_stop"));
    console.log("PASS port",port,"Send now backgrounds live Bash, succeeds, and receives its completion");
  }finally{ws.close();}

  if(port===8303){
    const [,session]=await request("/api/project/review/chat/sessions",{providerId:"claude",title:"Switch to Ask"});
    const client=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/review/chat/"+session.data.id+"?providerId=claude&token="+encodeURIComponent(token));
    const events=[];
    client.onmessage=e=>events.push(JSON.parse(e.data));
    const wait=async predicate=>{
      for(let n=0;n<200;n++){const frame=events.find(predicate);if(frame)return frame;await Bun.sleep(50);}
      throw Error("Permission change timeout: "+events.map(f=>f.type).join(","));
    };
    const send=(content,permissionMode,now=false)=>client.send(JSON.stringify({type:"message",content,permissionMode,queued:now,sendNow:now,clientMessageId:crypto.randomUUID()}));
    try{
      await wait(f=>f.type==="session_state");
      send("RUN: sleep 8 && printf x > should-not-finish","bypassPermissions");
      await wait(f=>f.type==="tool_use" && f.tool==="Bash");
      await Bun.sleep(1000);
      send("RUN: printf x > should-ask","default",true);
      await wait(f=>f.type==="tool_result" && f.isError===true);
      const approval=await wait(f=>f.type==="approval_request");
      client.send(JSON.stringify({type:"approval_response",requestId:approval.requestId,approved:false}));
      await wait(f=>f.type==="done" && f.resultSubtype==="success");
      assert(!await Bun.file(root+"/should-not-finish").exists());
      assert(!await Bun.file(root+"/should-ask").exists());
      console.log("PASS Rust Send now interrupts Bash, marks its result as an error, and asks in the new mode");
    }finally{client.close();}
  }

}

// TS `BUFFERABLE_TYPES`: a provider's card is numbered and kept in the turn's replay like the text around it.
assert.deepEqual(g12a[rsPort],g12a[tsPort],"numbered and replayed frames: rs "+JSON.stringify(g12a[rsPort])+" vs ts "+JSON.stringify(g12a[tsPort]));
assert(g12a[tsPort].replay?.includes("approval_request"),"TS replays the held card: "+JSON.stringify(g12a[tsPort]));
console.log("PASS a held card is numbered and replayed alike on both servers "+JSON.stringify(g12a[tsPort]));
