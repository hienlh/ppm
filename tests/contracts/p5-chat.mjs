import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { Database } from "bun:sqlite";

for (const [port, home, file, sql] of [
  [8305, process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
  [8303, process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
]) {
  assert(home.startsWith("/scratch/"));
  const db = new Database(home + "/" + file, { readonly: true });
  const { token } = db.query(sql).get();
  db.close();
  const restarting=process.env.RESTARTED==="1";
  const record="/scratch/resume-"+port;
  const root = mkdtempSync("/tmp/git-contract-");
  const request = async (path, body, method) => {
    const res = await fetch("http://127.0.0.1:" + port + path, {
      method: method ?? (body ? "POST" : "GET"),
      headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
      body: body && JSON.stringify(body),
    });
    return [res.status, await res.json()];
  };
  let id;
  if(restarting){id=readFileSync(record,"utf8")}else{
  assert.equal((await request("/api/projects", {name:"review",path:root}))[0], 201);
  const [status,body]=await request("/api/project/review/chat/sessions",{providerId:"claude",title:"Fixture"});
  assert.equal(status,201);
  id=body.data.id; writeFileSync(record,id);
  }
  for(const variant of restarting?[]:(port===8303?["queue","now","change-mode"]:["queue","now"])){
    const now=variant!=="queue";
    const [,other]=await request("/api/project/review/chat/sessions",{providerId:"claude",title:"Queued follow-up"});
    const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/review/chat/"+other.data.id+"?providerId=claude&token="+encodeURIComponent(token));
    await new Promise((resolve,reject)=>{
      const frames=[]; let sent=false;
      const timer=setTimeout(()=>reject(Error("Claude queue timeout "+port+" "+frames.map(x=>x.type).join(","))),20000);
      const send=(content,following=false)=>ws.send(JSON.stringify({type:"message",content,queued:following,sendNow:following&&now,permissionMode:following && variant==="change-mode"?"plan":"default",clientMessageId:crypto.randomUUID()}));
      ws.onmessage=e=>{
        const f=JSON.parse(e.data);frames.push(f);
        if(f.type==="session_state")send("slow fixture answer");
        if(f.type==="text" && !sent){sent=true;send("queued followup",true);}
        if(f.type==="done" && frames.filter(x=>x.type==="done").length===2){
          try{
            assert(frames.some(x=>x.type==="queue_state" && x.queue.some(y=>y.content==="queued followup")));
            assert(!frames.some(f=>f.type==="error"||f.type==="turn_stop"));
            if(now){
              const queuedAt=frames.findIndex(f=>f.type==="queue_state" && f.queue.length);
              const clearAt=frames.findIndex((f,i)=>i>queuedAt && f.type==="queue_state" && !f.queue.length);
              assert(clearAt>frames.findIndex(f=>f.type==="done"),"steered message must stay queued while the interrupted turn is running");
            }
            if(now) assert.equal(frames.find(f=>f.type==="done").resultSubtype,"error_during_execution");
            const first=frames.slice(0,frames.findIndex(x=>x.type==="done")).filter(x=>x.type==="text").map(x=>x.content).join("");
            assert.equal(first.includes("eight, done."),!now,"Send now must interrupt the slow answer, plain send must finish it");
            const after=frames.slice(frames.findIndex(x=>x.type==="done")+1);
            assert(after.filter(x=>x.type==="text").map(x=>x.content).join("").includes("queued followup"));
            clearTimeout(timer);resolve();
          }catch(error){clearTimeout(timer);reject(error);}
        }
      };
    }).finally(()=>ws.close());
    if(now){
      const reopen=new WebSocket(ws.url);
      try{
        const state=await new Promise((resolve,reject)=>{
          const timeout=setTimeout(()=>reject(Error("No session state after Send now")),5000);
          reopen.onmessage=e=>{const f=JSON.parse(e.data);if(f.type==="session_state"){clearTimeout(timeout);resolve(f);}};
        });
        assert.equal(state.turnStop,null);
        if(variant==="change-mode") assert.equal(state.permissionMode,"plan");
      }finally{reopen.close();}
    }
    console.log("PASS port",port,now?"Claude explicit Send now delivers the follow-up":"Claude plain send runs after the active turn");
  }
  if(!restarting){
    // ppm/30: the thinking the model streams reaches the chat as it streams, a `thinking` event per delta before `done`.
    // The fake API sends text in each delta only when the CLI asks for `display: "summarized"`, as the real one does.
    const [,thinkingChat]=await request("/api/project/review/chat/sessions",{providerId:"claude",title:"Thinking"});
    const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/review/chat/"+thinkingChat.data.id+"?providerId=claude&token="+encodeURIComponent(token));
    const frames=[];
    await new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>{ws.close();reject(Error("thinking turn timed out on "+port+": "+frames.map(f=>f.type)))},20000);
      ws.onmessage=e=>{
        const f=JSON.parse(e.data);frames.push(f);
        if(f.type==="session_state" && frames.filter(x=>x.type==="session_state").length===1)ws.send(JSON.stringify({type:"message",content:"think fixture",permissionMode:"default",clientMessageId:crypto.randomUUID()}));
        if(f.type==="done"){clearTimeout(timer);ws.close();resolve();}
      };
    });
    // ppm/319: ppm-rs closes a thinking block with an empty mark the reference does not send.
    const thoughts=frames.filter(f=>f.type==="thinking"&&!(f.end===true&&f.content===""));
    assert(thoughts.length>=2,"thinking deltas on "+port+": "+frames.map(f=>f.type).join(","));
    assert(frames.findLastIndex(f=>f.type==="thinking")<frames.findIndex(f=>f.type==="text"),"thinking streams before the answer on "+port);
    assert.equal(thoughts.map(f=>f.content).join(""),"Weighing the question, then the answer.");
    const shape=JSON.stringify(thoughts.map(f=>Object.keys(f).sort()));
    if(port===8305)globalThis.tsThinkingShape=shape;
    else assert.equal(shape,globalThis.tsThinkingShape,"thinking event shape parity");
    assert.equal(frames.filter(f=>f.type==="text").map(f=>f.content).join(""),"Reply to: think fixture");
    console.log("PASS port",port,"Claude thinking streams as thinking events before done");
    // Thinking off (`thinking_budget_tokens` 0): the CLI is started with `--thinking=disabled`, the fake API is asked for
    // no thinking and sends none. Put back afterwards (null reads as unset on both servers).
    const setBudget=async budget=>{
      const r=await fetch("http://127.0.0.1:"+port+"/api/settings/ai",{method:"PUT",headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},body:JSON.stringify({providers:{claude:{thinking_budget_tokens:budget}}})});
      assert.equal(r.status,200,await r.text());
    };
    await setBudget(0);
    const [,offChat]=await request("/api/project/review/chat/sessions",{providerId:"claude",title:"Thinking off"});
    const offWs=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/review/chat/"+offChat.data.id+"?providerId=claude&token="+encodeURIComponent(token));
    const offFrames=[];
    await new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>{offWs.close();reject(Error("thinking-off turn timed out on "+port+": "+offFrames.map(f=>f.type)))},20000);
      offWs.onmessage=e=>{
        const f=JSON.parse(e.data);offFrames.push(f);
        if(f.type==="session_state" && offFrames.filter(x=>x.type==="session_state").length===1)offWs.send(JSON.stringify({type:"message",content:"think fixture",permissionMode:"default",clientMessageId:crypto.randomUUID()}));
        if(f.type==="done"){clearTimeout(timer);offWs.close();resolve();}
      };
    });
    await setBudget(null);
    assert.equal(offFrames.filter(f=>f.type==="thinking").length,0,"no thinking with budget 0 on "+port+": "+offFrames.map(f=>f.type).join(","));
    assert.equal(offFrames.filter(f=>f.type==="text").map(f=>f.content).join(""),"Reply to: think fixture");
    console.log("PASS port",port,"Claude with thinking off streams no thinking");
  }
  const url="ws://127.0.0.1:"+port+"/ws/project/review/chat/"+id+"?providerId=claude&token="+encodeURIComponent(token);
  for(const [content,cancel] of restarting?[["fixture after restart",false]]:[["fixture hello",false],["slow fixture answer",true],["fixture followup",false]]) {
    const frames=[];
    const clientMessageId=crypto.randomUUID();
    if(content==="fixture hello")writeFileSync(record+"-client",clientMessageId);
    const ws=new WebSocket(url);
    await new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>{ws.close();reject(new Error("chat timed out: "+frames.map(f=>f.type)))},20000);
      ws.onerror=()=>{clearTimeout(timer);reject(new Error("websocket failed"))};
      let interrupted=false;
      ws.onmessage=event=>{
        const frame=JSON.parse(event.data);frames.push(frame);
        if(frame.type==="session_state") ws.send(JSON.stringify({type:"message",content,permissionMode:"default",clientMessageId}));
        if(frame.type==="text" && cancel && !interrupted){interrupted=true;ws.send(JSON.stringify({type:"cancel"}))}
        if(frame.type==="phase_changed" && frame.phase==="idle" && (interrupted || frames.some(f=>f.type==="done"))){clearTimeout(timer);ws.close();resolve()}
      };
    });
    assert(frames.some(f=>f.type==="message_accepted"&&f.clientMessageId===clientMessageId));
    assert(frames.some(f=>f.type==="turn_started"&&f.clientMessageId===clientMessageId));
    assert(frames.some(f=>f.type==="mcp_status" && Array.isArray(f.needsAuth)));
    const text=frames.filter(f=>f.type==="text").map(f=>f.content).join("");
    if(cancel)assert(!text.includes("eight, done."),"turn kept streaming after cancellation");
    else assert.equal(text,"Reply to: "+content);
    console.log("PASS port",port,cancel?"cancel a streaming turn":content);
  }
  if(restarting){
    const clientMessageId=readFileSync(record+"-client","utf8");
    const ws=new WebSocket(url);
    const frames=[];
    await new Promise((resolve,reject)=>{
      const timeout=setTimeout(()=>{ws.close();reject(Error("duplicate-send fixture timed out on "+port))},20000);
      ws.onmessage=e=>{
        const f=JSON.parse(e.data);frames.push(f);
        if(f.type==="session_state")ws.send(JSON.stringify({type:"message",content:"fixture hello",clientMessageId,permissionMode:"default"}));
        if(f.type==="done" || (port===8303 && f.type==="message_accepted")){
          clearTimeout(timeout);setTimeout(()=>{ws.close();resolve()},250);
        }
      };
    });
    assert(frames.some(f=>f.type==="message_accepted"));
    assert.equal(frames.some(f=>f.type==="turn_started"),port===8305,"repeat start on "+port);
    console.log("PASS port",port,"duplicate send after restart follows expected receipt behavior");
  }
  const [usageStatus,usage]=await request("/api/project/review/chat/usage?providerId=claude&session="+id);
  assert.equal(usageStatus,200);
  assert(usage.data.totalCostUsd>0);
  const historyUrl="/api/project/review/chat/sessions/"+id+"/messages?providerId=claude";
  const [code,history]=await request(historyUrl);
  assert.equal(code,200);
  const users=history.data.messages.filter(m=>m.role==="user");
  assert.deepEqual(users.map(m=>m.content),restarting?["fixture hello","slow fixture answer","fixture followup","fixture after restart",...(port===8305?["fixture hello"]:[])]:["fixture hello","slow fixture answer","fixture followup"]);
  assert.deepEqual(users.map(m=>m.turnN),users.map((_,i)=>i+1));
  const [,page]=await request(historyUrl+"&limit=1");
  assert.equal(page.data.messages[0].id,users.at(-1).id);
  assert.equal(page.data.messages.at(-1).content,"Reply to: "+users.at(-1).content);
  assert.equal(page.data.total,history.data.messages.length);
  console.log("PASS port",port,"transcript history retains user turns and paginates whole turns");
}
