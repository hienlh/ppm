import assert from "node:assert/strict";
import {Database} from "bun:sqlite";
import {mkdtempSync,readFileSync,existsSync,writeFileSync} from "node:fs";
let footer,turnUsage;
for(const [port,home,file,sql] of [
  [8303,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
  [8305,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"]]){
  assert(home.startsWith("/scratch/"));
  const db=new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(sql).get();db.close();
  const root=mkdtempSync("/tmp/paired-controls-");
  async function post(path,body){const r=await fetch("http://127.0.0.1:"+port+path,{method:"POST",headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},body:JSON.stringify(body)});assert(r.ok);return (await r.json()).data;}
  await post("/api/projects",{name:"controls",path:root});
  const other=mkdtempSync("/tmp/other-controls-");
  await post("/api/projects",{name:"other-controls",path:other});
  const foreign=await post("/api/project/other-controls/chat/sessions",{providerId:"codex",title:"Private fixture"});
  writeFileSync(root+"/foreign-peer",foreign.id);
  const assistantPeer=await post("/api/project/__assistant__/chat/sessions",{providerId:"codex",title:"Assistant peer",assistant:true});
  writeFileSync(root+"/assistant-peer",assistantPeer.id);
  const settings=await fetch("http://127.0.0.1:"+port+"/api/settings/ai",{method:"PUT",headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},body:JSON.stringify({ppm_tools:{session_status:true,send_to_session:true,create_session:true}})});
  assert.equal(settings.status,200);
  for(const scenario of ["decline","allow","routing","specs","steer","cancel","queue","death"]){
    const {id}=await post("/api/project/controls/chat/sessions",{providerId:"codex",title:scenario});
    const addr="ws://127.0.0.1:"+port+"/ws/project/controls/chat/"+id+"?providerId=codex&token="+encodeURIComponent(token);
    const sockets=[new WebSocket(addr),new WebSocket(addr)];
    const seen=[[],[]];const approvals=[];
    await new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>{reject(Error(port+" "+scenario+" timeout "+JSON.stringify(seen.map(s=>s.map(f=>f.type==="phase_changed" ? f.type+"/"+f.phase : f.type)))));},18000);
      let ready=0,acted=false, recovering=false; let thread;
      for(const [i,ws] of sockets.entries()){
        ws.onmessage=async e=>{
          const f=JSON.parse(e.data);seen[i].push(f);
          if(f.type==="session_migrated") thread=f.newSessionId;
          const send=(type,values)=>ws.send(JSON.stringify({type,...values}));
          if(f.type==="session_state" && ++ready===2)sockets[0].send(JSON.stringify({type:"message",content:scenario==="allow"||scenario==="decline"?"approval fixture":scenario+" fixture",permissionMode:scenario==="specs"?"plan":"default",model:"fixture",clientMessageId:crypto.randomUUID()}));
          if(f.type==="approval_request" && f.tool==="ppm:session_collab"){
            if(i)return;
            try {
              if(f.input.kind==="org"){
                assert.equal(f.input.action,"create_agent");
                assert.equal(f.input.summary.body.text,"paired role child\n\n--- Rules for this agent ---\nCheck fixtures.");
                assert(f.input.summary.facts.some(x=>x.label==="Reports to" && x.value==="Team lead"));
                await post("/api/sessions-collab/approvals/"+f.requestId,{answer:"allow_once"});
                return;
              }
              if(f.input.kind==="create"){
                assert.equal(f.input.title,"Fixture child");
                const setting=await fetch("http://127.0.0.1:"+port+"/api/org/settings",{method:"PUT",headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},body:JSON.stringify({enabled:true})});
                assert.equal(setting.status,200);
                await post("/api/org/members",{project:"controls",sessionId:thread,title:"Team lead",providerId:"codex"});
                assert.equal(f.input.depth,1);
                assert.equal(f.input.providerId,"codex");
                await post("/api/sessions-collab/approvals/"+f.requestId,{answer:"allow_once"});
                return;
              }
              assert.equal(f.input.kind,"escalation");
              assert.equal(f.input.senderMode,"plan");
              assert.equal(f.input.targetMode,"default");
              const refuse=f.input.message==="do not deliver this fixture message";
              const resolved=await post("/api/sessions-collab/approvals/"+f.requestId,{answer:refuse?"deny":"allow_once"});
              assert.equal(resolved.answer,refuse?"deny":"allow_once");
            }catch(error){clearTimeout(timer);reject(error)}
            return;
          }
          if(f.type==="approval_request"){
            approvals.push(f.requestId);
            if(approvals.length===2)send("approval_response",{requestId:f.requestId,approved:scenario==="allow"});
          }
          if(!i && !acted && f.type==="text" && f.content==="open turn"){
            acted=true;
            if(scenario==="steer")send("message",{content:"follow up",queued:true,sendNow:true,permissionMode:"default",clientMessageId:crypto.randomUUID()});
            if(scenario==="cancel")send("cancel",{});
          }
          if(scenario==="queue"){
            if(!i && f.content==="queue open" && !acted){
              acted=true;
              send("message",{content:"queued followup",permissionMode:"default",clientMessageId:crypto.randomUUID()});
            }
            if(!i && f.type==="done" && seen[0].some(x=>x.content==="queued answer")){
              const frames=seen[0];
              assert(frames.some(x=>x.type==="queue_state" && x.queue.some(y=>y.content==="queued followup")));
              assert(frames.findIndex(x=>x.type==="done")<frames.findIndex(x=>x.content==="queued answer"));
              clearTimeout(timer);resolve();
            }
            return;
          }
          if(scenario==="death"){
            if(!i && f.content==="waiting for kill" && !acted){
              acted=true;
              const pid=Number(readFileSync(root+"/child.pid","utf8"));
              assert(pid>1);
              process.kill(pid,"SIGKILL");
            }
            if(!i && acted && (f.type==="done" || (f.type==="phase_changed" && f.phase==="idle")) && !recovering){
              assert.equal(seen[0].filter(item=>item.type==="error").length,port===8303?1:0,"child exit visibility");
              if(port===8305){
                console.log("TS reference not reproducible in synthetic harness (account-home lookup)");
                clearTimeout(timer);resolve();return;
              }
              recovering=true;
              send("message",{content:"recovered fixture",clientMessageId:crypto.randomUUID()});
            }else if(!i && f.type==="done" && recovering){
              assert(seen[0].some(item=>item.content==="recovered"),JSON.stringify(seen[0].map(({type,message,resultSubtype})=>({type,message,resultSubtype}))));
              assert(!existsSync("/proc/"+readFileSync(root+"/child.pid","utf8")));
              assert.equal(readFileSync(root+"/resumed-thread","utf8"),thread);
              fetch("http://127.0.0.1:"+port+"/api/project/controls/chat/sessions/"+thread+"/messages?providerId=codex",{headers:{Authorization:"Bearer "+token}})
                .then(r=>r.json()).then(body=>{
                  assert.deepEqual(body.data.messages.slice(0,2).map(m=>m.content),["death fixture","waiting for kill"]);
                  clearTimeout(timer);resolve();
                }).catch(reject);
            }
            return;
          }
          if(f.type==="done" || (scenario==="cancel" && acted && f.type==="phase_changed" && f.phase==="idle")){
            clearTimeout(timer);resolve();
          }
        };
      }
    }).finally(()=>sockets.forEach(s=>s.close()));
    if(["decline","allow"].includes(scenario)){
      assert.equal(approvals.length,2);assert.equal(approvals[0],approvals[1]);
      assert.equal(existsSync(root+"/fixture-marker"),scenario==="allow");
      if(scenario==="allow")assert.equal(readFileSync(root+"/fixture-marker","utf8"),"x");
    }
    if(scenario==="allow")writeFileSync(root+"/status-peer",seen[0].find(f=>f.type==="session_migrated").newSessionId);
    if(scenario==="specs")assert(seen.flat().some(f=>f.type==="text" && f.content==="spec tools verified"),JSON.stringify(seen.flat().filter(f=>f.type==="text").map(f=>f.content)));
    if(scenario==="routing"){
      const response=await fetch("http://127.0.0.1:"+port+"/api/project/controls/chat/usage?providerId=codex&refresh=1",{headers:{Authorization:"Bearer "+token}});
      const {data}=await response.json();assert.equal(data.fiveHour,0.25);assert.equal(data.sevenDay,0.5);
      const usage=seen.flat().find(f=>f.type==="done")?.usage;
      assert.equal(usage.inputTokens,40);assert.equal(usage.cacheReadTokens,60);
      if(port===8303){footer=data;turnUsage=usage;}else{assert.deepEqual(data,footer);assert.deepEqual(usage,turnUsage);console.log("PASS paired populated Codex footer and turn usage");}
      const frames=seen.flat();assert(!frames.some(f=>f.content==="foreign-thread"&&!f.parentToolUseId));
      assert(frames.some(f=>f.type==="status_update" && f.phase==="retrying"));
      assert(frames.some(f=>f.type==="tool_use" && f.tool==="Agent"));
      assert(frames.some(f=>f.type==="tool_result" && f.toolUseId?.startsWith("subagent-")));
    }
    if(scenario==="steer")assert(seen.flat().some(f=>f.type==="text"&&f.content.includes("steered")));
    console.log("PASS port",port,scenario);
  }
  // Assistant sessions collaboration integration:
  // - default session_status lists project managers
  // - refuses targeting another Assistant session
  // - send_to_session to a project's manager goes without an approval card
  // - send_to_session to an ordinary chat requires approval (deny + allow with wait + Assistant envelope)
  // - create_session requires registered project (rejects missing & __assistant__), creates ordinary & manager chats behind cards
  {
    const mgr=await post("/api/assistant/managers/controls/create",{title:"QL controls"});
    const assistant=await post("/api/project/__assistant__/chat/sessions",{providerId:"codex",title:"Assistant collab",assistant:true});
    const peerId=readFileSync(root+"/status-peer","utf8");
    writeFileSync(home+"/assistant/ppm/assistant-collab-targets.json",JSON.stringify({
      managerId:mgr.sessionId,
      peerId,
      otherAssistantId:assistantPeer.id,
    }));
    const addr="ws://127.0.0.1:"+port+"/ws/project/__assistant__/chat/"+assistant.id+"?providerId=codex&token="+encodeURIComponent(token);
    const ws=new WebSocket(addr);
    const frames=[];
    const cards=[];
    let thread=null;
    await new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>reject(Error(port+" assistant-collab timeout "+JSON.stringify(frames.map(f=>f.type==="text"?f.content:f.type)))),25000);
      ws.onerror=e=>{clearTimeout(timer);reject(e);};
      ws.onmessage=async e=>{
        const f=JSON.parse(e.data);frames.push(f);
        if(f.type==="session_migrated")thread=f.newSessionId;
        if(f.type==="session_state"){
          ws.send(JSON.stringify({type:"message",content:"assistant collab fixture",clientMessageId:crypto.randomUUID()}));
          return;
        }
        if(f.type==="approval_request" && f.tool==="ppm:session_collab"){
          cards.push(f.input);
          try{
            if(f.input.kind==="message"){
              assert.equal(f.input.projectName,"controls");
              assert.ok(f.input.permissionMode && f.input.modeSource);
              const deny=f.input.message==="assistant to ordinary denied" || f.input.message.includes("sk-fixture");
              await post("/api/sessions-collab/approvals/"+f.requestId,{answer:deny?"deny":"allow_once"});
              return;
            }
            if(f.input.kind==="create" && !f.input.manager){
              assert.equal(f.input.askedBy,"assistant");
              assert.equal(f.input.projectName,"other-controls");
              assert.equal(f.input.depth,0);
              await post("/api/sessions-collab/approvals/"+f.requestId,{answer:"allow_once"});
              return;
            }
            if(f.input.kind==="create" && f.input.manager===true){
              assert.equal(f.input.askedBy,"assistant");
              assert.equal(f.input.projectName,"other-controls");
              assert.equal(f.input.providerId,"claude");
              await post("/api/sessions-collab/approvals/"+f.requestId,{answer:"allow_once"});
              return;
            }
            if(f.input.kind==="org" && f.input.action==="create_agent"){
              const facts=Object.fromEntries(f.input.summary.facts.map(x=>[x.label,x.value]));
              assert.equal(facts["Project"],"other-controls");
              assert.equal(facts["Asked by"],"PPM Assistant");
              assert.equal(facts["Reports to"],"The project's manager chat");
              await post("/api/sessions-collab/approvals/"+f.requestId,{answer:"allow_once"});
              return;
            }
            throw Error("Unexpected assistant collab approval card: "+JSON.stringify(f.input));
          }catch(err){clearTimeout(timer);reject(err);}
          return;
        }
        if(f.type==="done"){clearTimeout(timer);resolve();}
      };
    }).finally(()=>ws.close());
    assert.ok(frames.some(f=>f.type==="text" && f.content==="assistant collab verified"),JSON.stringify(frames.filter(f=>f.type==="text").map(f=>f.content)));
    assert.equal(cards.length,6,"expected 6 cards (secret manager deny, deny ordinary, allow ordinary, create ordinary, create manager, create role); plain manager send took 0 cards");
    assert.ok(thread,"Assistant Codex session migrated");
    const delivery=JSON.parse(readFileSync(root+"/assistant-delivery.json","utf8"));
    assert.deepEqual(delivery,{kind:"assistant",projectName:"__assistant__",sessionId:thread});
    assert.ok(existsSync(other+"/assistant-created-thread"));
    const mgrs=(await (await fetch("http://127.0.0.1:"+port+"/api/assistant/managers",{headers:{Authorization:"Bearer "+token}})).json()).data.managers;
    assert.deepEqual(mgrs.map(m=>m.projectName).sort(),["controls","other-controls"]);
    console.log("PASS port",port,"assistant-collab");
  }
}
