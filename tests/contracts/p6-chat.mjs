import assert from "node:assert/strict";
import {Database} from "bun:sqlite";
import {mkdtempSync,readFileSync,writeFileSync} from "node:fs";
const root=mkdtempSync("/tmp/codex-paired-");
const catalogs=new Map();
const rsPort=Number(process.env.PPM_RS_PORT||8303);
const tsPort=Number(process.env.PPM_TS_PORT||8305);
for(const [port,home,file,sql] of [
  [rsPort,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
  [tsPort,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"]]){
  assert(home.startsWith("/scratch/"));
  const db=new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(sql).get();db.close();
  async function post(path,body){
    const r=await fetch("http://127.0.0.1:"+port+path,{method:"POST",headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},body:JSON.stringify(body)});
    const v=await r.json();assert(r.ok,JSON.stringify(v));return v.data;
  }
  const checkpoint="/scratch/p6-restart-"+port+".json";
  if(process.env.RESTARTED){
    const {session,key}=JSON.parse(readFileSync(checkpoint));
    const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/codex-fixture/chat/"+session+"?providerId=codex&token="+encodeURIComponent(token));
    const send=(content,clientMessageId)=>ws.send(JSON.stringify({type:"message",content,clientMessageId,permissionMode:"default",model:"gpt-5.1-codex-mini"}));
    let starts=0,accepted=false,missing=false;
    await new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>reject(Error("restart timeout "+port)),15000);
      ws.onmessage=e=>{
        try{
          const f=JSON.parse(e.data);
          if(f.type==="session_state")send("Say fixture hello",key);
          if(f.type==="message_accepted" && f.clientMessageId===key && !accepted){
            accepted=true;
            if(port===rsPort)send("After restart",crypto.randomUUID());
          }
          if(f.type==="turn_started") starts++;
          if(f.type==="error"){
            if(port===tsPort && /transcript was not found/.test(f.message))missing=true;
            else throw Error(f.message);
          }
          if(f.type==="done"){clearTimeout(timer);resolve();}
        }catch(err){clearTimeout(timer);reject(err);}
      };
    }).finally(()=>ws.close());
    assert(accepted);
    const response=await fetch("http://127.0.0.1:"+port+"/api/project/codex-fixture/chat/sessions/"+session+"/messages?providerId=codex",{headers:{Authorization:"Bearer "+token}});
    const {data}=await response.json();
    if(!missing){
      assert.equal(starts,1);assert.equal(data.total,6);
      assert.deepEqual(data.messages.filter(m=>m.role==="user").map(m=>m.content),["Say fixture hello","Say fixture hello",port===rsPort?"After restart":"Say fixture hello"]);
    }
    console.log(missing?"TS reference not reproducible in synthetic harness (account-home lookup)":"PASS port "+port+" restart and duplicate receipt contract");
    continue;
  }
  await post("/api/projects",{name:"codex-fixture",path:root});
  const {id}=await post("/api/project/codex-fixture/chat/sessions",{providerId:"codex",title:"Fixture"});
  // The oracle's pure mapper lets us assert the malformed case without starting a permissive child.
  const {permissionModeToCodex}=await import("/oracle/src/providers/codex-app-server/codex-permission-map.ts");
  assert.deepEqual(permissionModeToCodex("invalid-fixture"),{sandbox:"danger-full-access",approvalPolicy:"never"});
  assert.deepEqual(permissionModeToCodex("default"),{sandbox:"read-only",approvalPolicy:"on-request"});
  if(port===rsPort){
    const ws=new WebSocket("ws://127.0.0.1:"+rsPort+"/ws/project/codex-fixture/chat/"+id+"?providerId=codex&token="+encodeURIComponent(token));
    await new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>{ws.close();reject(Error("malformed mode was not rejected"))},5000);
      ws.onmessage=e=>{
        const f=JSON.parse(e.data);
        if(f.type==="session_state")ws.send(JSON.stringify({type:"message",permissionMode:"invalid-fixture",content:"Fixture"}));
        if(f.type==="turn_started")reject(Error("invalid turn started"));
        if(f.type==="error"){assert.equal(f.message,"Invalid permission mode");clearTimeout(timer);ws.close();resolve();}
      };
    });
    console.log("PASS Rust rejects invalid explicit permission mode before the Codex turn starts");
  }
  let session=id; const key=crypto.randomUUID();
  for(let i=0;i<2;i++){
    const frames=[];let answer="";
    const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/codex-fixture/chat/"+session+"?providerId=codex&token="+encodeURIComponent(token));
    await new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>{ws.close();reject(Error("port "+port+" timed out: "+frames.join(",")))},35000);
      let sent=false;
      ws.onerror=()=>{clearTimeout(timer);reject(Error("WS error"))};
      ws.onmessage=event=>{
        const f=JSON.parse(event.data);frames.push(f.type);
        if(f.type==="session_state"&&!sent){sent=true;ws.send(JSON.stringify({type:"message",content:"Say fixture hello",model:"gpt-5.1-codex-mini",clientMessageId:i===1?key:crypto.randomUUID(),permissionMode:"default"}));}
        if(f.type==="session_migrated") session=f.newSessionId;
        if(f.type==="text") answer+=f.content;
        if(f.type==="error"){clearTimeout(timer);ws.close();reject(Error("port "+port+": "+f.message));}
        if(f.type==="done"){clearTimeout(timer);ws.close();resolve();}
      };
    });
    assert.equal(answer,"loopback Codex fixture");assert.notEqual(session,id);
    console.log("PASS port",port,i?"follow-up via canonical thread id":"Codex streamed turn and announced canonical thread id");
  }
  writeFileSync(checkpoint,JSON.stringify({session,key}));
  for(const suffix of ["/chat/providers/codex/models","/chat/slash-items?providerId=codex&sessionId="+session,"/chat/sessions/"+session+"/messages?providerId=codex","/chat/usage?providerId=codex"]){
    const response=await fetch("http://127.0.0.1:"+port+"/api/project/codex-fixture"+suffix,{headers:{Authorization:"Bearer "+token}});
    const body=await response.json();
    if(suffix.includes("/messages")){
      assert.equal(body.data.total,4);
      assert.deepEqual(body.data.messages.map(m=>[m.role,m.content]),[["user","Say fixture hello"],["assistant","loopback Codex fixture"],["user","Say fixture hello"],["assistant","loopback Codex fixture"]]);
      for(const m of body.data.messages){assert(m.turnId);assert(m.timestamp);delete m.timestamp;delete m.turnId;}
    }
    assert.equal(response.status,200);
    const key=suffix.replace(session,"SESSION");
    if(port===rsPort)catalogs.set(key,body.data);
    else {assert.deepEqual(body.data,catalogs.get(key),key);console.log("PASS paired",key);}

  }
  await Bun.sleep(400);
  const stRes=await fetch("http://127.0.0.1:"+port+"/api/chat/sessions/status?project=codex-fixture",{headers:{Authorization:"Bearer "+token}});
  assert.equal(stRes.status,200);
  const stBody=await stRes.json();
  assert.equal(stBody.data.sessions.length,1,JSON.stringify(stBody));
  const row=stBody.data.sessions[0];
  assert.equal(row.sessionId,session,"global status must report migrated canonical Codex thread id");
  assert.equal(row.providerId,"codex");
  assert.equal(row.projectName,"codex-fixture");
  assert.equal(row.lastTurn?.outcome,"done");
  const normStatus={
    generatedAt:typeof stBody.data.generatedAt==="string"?"T":stBody.data.generatedAt,
    sessions:stBody.data.sessions.map(s=>({
      ...s,
      sessionId:"SESSION",
      updatedAt:typeof s.updatedAt==="string"?"T":s.updatedAt,
      lastAnswerAt:typeof s.lastAnswerAt==="string"?"T":s.lastAnswerAt,
      lastUserMessageAt:typeof s.lastUserMessageAt==="string"?"T":s.lastUserMessageAt,
      lastTurn:s.lastTurn?{...s.lastTurn,at:typeof s.lastTurn.at==="string"?"T":s.lastTurn.at}:s.lastTurn,
    })),
  };
  if(port===rsPort)catalogs.set("/api/chat/sessions/status?project=codex-fixture",normStatus);
  else{
    assert.deepEqual(normStatus,catalogs.get("/api/chat/sessions/status?project=codex-fixture"),"codex global status parity");
    console.log("PASS paired /api/chat/sessions/status?project=codex-fixture");
  }
  {
    // ppm/30: Codex's reasoning summary reaches the chat as it streams, a `thinking` event per delta (and a blank line
    // per new section, TS `mapCodexEvent`) before the answer and `done`. A project of its own keeps the status count above.
    const thinkRoot=mkdtempSync("/tmp/codex-thinking-");
    await post("/api/projects",{name:"codex-thinking",path:thinkRoot});
    async function thinkTurn(title,extra={}){
      const {id:thinkId}=await post("/api/project/codex-thinking/chat/sessions",{providerId:"codex",title});
      const frames=[];
      const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/codex-thinking/chat/"+thinkId+"?providerId=codex&token="+encodeURIComponent(token));
      await new Promise((resolve,reject)=>{
        const timer=setTimeout(()=>{ws.close();reject(Error("thinking turn timed out on "+port+": "+frames.map(f=>f.type)))},35000);
        let sent=false;
        ws.onmessage=e=>{
          const f=JSON.parse(e.data);frames.push(f);
          if(f.type==="session_state"&&!sent){sent=true;ws.send(JSON.stringify({type:"message",content:"think fixture",model:"gpt-5.1-codex-mini",clientMessageId:crypto.randomUUID(),permissionMode:"default",...extra}));}
          if(f.type==="error"){clearTimeout(timer);ws.close();reject(Error("port "+port+": "+f.message));}
          if(f.type==="done"){clearTimeout(timer);ws.close();resolve();}
        };
      });
      return frames;
    }
    const frames=await thinkTurn("Thinking");
    const thoughts=frames.filter(f=>f.type==="thinking");
    assert(thoughts.length>=2,"thinking deltas on "+port+": "+frames.map(f=>f.type).join(","));
    assert(frames.findLastIndex(f=>f.type==="thinking")<frames.findIndex(f=>f.type==="text"),"thinking streams before the answer on "+port);
    assert.equal(thoughts.map(f=>f.content).join(""),"\n\nWeighing the question.\n\nThen the answer.");
    const shape=JSON.stringify(thoughts.map(f=>Object.keys(f).sort()));
    if(port===rsPort)catalogs.set("thinking-shape",shape);
    else assert.equal(shape,catalogs.get("thinking-shape"),"thinking event shape parity");
    console.log("PASS port",port,"Codex reasoning summary streams as thinking events before done");
    // Thinking off (`thinking_budget_tokens` 0): TS asks codex for `summary: "none"`, and no thinking reaches the chat.
    const off=await fetch("http://127.0.0.1:"+port+"/api/settings/ai",{method:"PUT",headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},body:JSON.stringify({providers:{codex:{thinking_budget_tokens:0}}})});
    assert.equal(off.status,200,await off.text());
    const offFrames=await thinkTurn("Thinking off");
    assert.equal(offFrames.filter(f=>f.type==="thinking").length,0,"no thinking with budget 0 on "+port+": "+offFrames.map(f=>f.type).join(","));
    assert(offFrames.some(f=>f.type==="text"),"the answer still comes on "+port);
    console.log("PASS port",port,"Codex with thinking off streams no thinking");
    // ppm/30 G10: a chat's own pick wins over the provider's setting (TS `opts.thinkingBudget ?? configuredThinking`).
    const pickFrames=await thinkTurn("Thinking picked on",{thinking:true});
    assert.equal(pickFrames.filter(f=>f.type==="thinking").map(f=>f.content).join(""),"\n\nWeighing the question.\n\nThen the answer.","the chat's pick on "+port+": "+pickFrames.map(f=>f.type).join(","));
    console.log("PASS port",port,"Codex chat's own thinking pick wins over the provider's 0");
    // Put the provider's setting back as it was, so nothing after this case runs with thinking off.
    const restore=await fetch("http://127.0.0.1:"+port+"/api/settings/ai",{method:"PUT",headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},body:JSON.stringify({providers:{codex:{thinking_budget_tokens:null}}})});
    assert.equal(restore.status,200,await restore.text());
    const after=await (await fetch("http://127.0.0.1:"+port+"/api/settings/ai",{headers:{Authorization:"Bearer "+token}})).json();
    assert.notEqual((after.data??after).providers?.codex?.thinking_budget_tokens,0,"codex thinking budget restored on "+port);
  }

}
