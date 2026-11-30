import assert from "node:assert/strict";
import {Database} from "bun:sqlite";
import {mkdtempSync,readFileSync,writeFileSync} from "node:fs";
const root=mkdtempSync("/tmp/codex-paired-");
const catalogs=new Map();
for(const [port,home,file,sql] of [
  [8303,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
  [8305,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"]]){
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
            if(port===8303)send("After restart",crypto.randomUUID());
          }
          if(f.type==="turn_started") starts++;
          if(f.type==="error"){
            if(port===8305 && /transcript was not found/.test(f.message))missing=true;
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
      assert.deepEqual(data.messages.filter(m=>m.role==="user").map(m=>m.content),["Say fixture hello","Say fixture hello",port===8303?"After restart":"Say fixture hello"]);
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
  if(port===8303){
    const ws=new WebSocket("ws://127.0.0.1:8303/ws/project/codex-fixture/chat/"+id+"?providerId=codex&token="+encodeURIComponent(token));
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
    if(port===8303)catalogs.set(key,body.data);
    else {assert.deepEqual(body.data,catalogs.get(key),key);console.log("PASS paired",key);}

  }

}
