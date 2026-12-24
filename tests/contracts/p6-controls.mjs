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
  for(const scenario of ["decline","allow","routing","specs","steer","cancel","queue","takeback","death"]){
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
              // ppm/49: two messages held behind the turn go out together when it ends (TS `dispatchQueued`); the
              // fixture answers only a turn whose input ends with the second, so one turn per message never finishes.
              send("message",{content:"queued first",permissionMode:"default",clientMessageId:crypto.randomUUID()});
              send("message",{content:"queued followup",permissionMode:"default",clientMessageId:crypto.randomUUID()});
            }
            if(!i && f.type==="done" && seen[0].some(x=>x.content==="queued answer")){
              clearTimeout(timer);
              // Both sockets have the second turn's end by now.
              setTimeout(()=>{
                try{
                  const frames=seen[0];
                  assert(frames.some(x=>x.type==="queue_state" && x.queue.length===2 && x.queue.some(y=>y.content==="queued followup")),port+" both held");
                  assert(frames.findIndex(x=>x.type==="done")<frames.findIndex(x=>x.content==="queued answer"));
                  assert(!frames.some(x=>x.content==="open turn"),port+" no message ran on its own");
                  // ppm/49 (1): every open tab hears idle right after each Codex turn's done.
                  for(const s of seen){
                    const ends=s.flatMap((x,k)=>x.type==="done"?[k]:[]);
                    assert.equal(ends.length,2,port+" two turns: "+JSON.stringify(s.map(x=>x.type==="phase_changed"?"phase/"+x.phase:x.type)));
                    for(const k of ends){
                      const next=s.slice(k+1).find(x=>x.type==="phase_changed");
                      assert.equal(next?.phase,"idle",port+" idle after done "+JSON.stringify(s.slice(k,k+4).map(x=>x.type+"/"+(x.phase??""))));
                    }
                  }
                  console.log(`PASS ${port} codex: two held messages go out as one turn, and every tab hears idle after done`);
                  resolve();
                }catch(error){reject(error)}
              },500);
            }
            return;
          }
          if(scenario==="takeback"){
            // ppm/48: Codex holds a queued message itself (TS: not native), so it comes back at once, to the asking
            // socket alone, and leaves every socket's queue; an id the queue does not hold is refused; it never runs.
            if(!i && f.content==="takeback open" && !acted){
              acted=true;
              send("message",{content:"takeback followup",queued:true,permissionMode:"default",clientMessageId:crypto.randomUUID()});
            }
            if(!i && f.type==="queue_state" && f.queue.some(y=>y.content==="takeback followup")){
              const queued=f.queue.find(y=>y.content==="takeback followup");
              send("queue_take_back",{id:queued.id});
              send("queue_take_back",{id:"eeeeeeee-0000-4000-8000-eeeeeeeeeeee"});
            }
            if(!i && f.type==="done"){
              setTimeout(()=>{
                try{
                  const taken=seen[0].filter(x=>x.type==="queue_taken_back");
                  const id=seen[0].find(x=>x.type==="queue_state" && x.queue.length)?.queue[0].id;
                  assert.deepEqual(taken,[
                    {type:"queue_taken_back",id,content:"takeback followup",imageCount:0},
                    {type:"queue_taken_back",id:"eeeeeeee-0000-4000-8000-eeeeeeeeeeee",error:"The AI has already started reading it"}],port+" "+JSON.stringify(taken));
                  assert.equal(seen[1].filter(x=>x.type==="queue_taken_back").length,0,port+" the other socket gets no queue_taken_back");
                  for(const s of seen) assert.deepEqual(s.filter(x=>x.type==="queue_state").at(-1).queue,[],port+" queue emptied");
                  assert(!seen[0].some(x=>x.content==="taken answer"),port+" a message taken back never runs");
                  console.log(`PASS ${port} codex: a queued message is taken back to the asker alone and never runs`);
                  clearTimeout(timer);resolve();
                }catch(error){clearTimeout(timer);reject(error)}
              },800);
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
      // ppm/30: a spawned thread's text and thinking reach the chat as its Agent card's, and leave the phase alone
      // (TS ws/chat.ts sends a parentToolUseId event on before its phase transitions).
      const phaseSeq=frames.filter(f=>["phase_changed","text","thinking"].includes(f.type))
        // ppm/319: ppm-rs closes a thinking block with an empty mark the reference does not send.
        .filter(f=>!(f.type==="thinking"&&f.end===true&&f.content===""))
        .map(f=>f.type==="phase_changed"?"phase:"+f.phase:f.type+":"+f.content+(f.parentToolUseId?"@sub":""));
      const childAt=phaseSeq.indexOf("text:foreign-thread@sub");
      assert.deepEqual(phaseSeq.slice(childAt,childAt+2),["text:foreign-thread@sub","thinking:foreign-think@sub"],JSON.stringify(seen.map(s=>s.map(f=>f.type))));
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
    const nowUtc=new Date();
    const hhmm=d=>String(d.getUTCHours()).padStart(2,"0")+":"+String(d.getUTCMinutes()).padStart(2,"0");
    const quietStart=hhmm(new Date(nowUtc.getTime()-3600_000));
    const quietEnd=hhmm(new Date(nowUtc.getTime()+3600_000));
    writeFileSync(home+"/assistant/ppm/assistant-collab-targets.json",JSON.stringify({
      managerId:mgr.sessionId,
      peerId,
      otherAssistantId:assistantPeer.id,
      apiBase:"http://127.0.0.1:"+port,
      apiToken:token,
      quietStart,
      quietEnd,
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
            throw Error("Unexpected assistant collab approval card: "+JSON.stringify(f.input));
          }catch(err){clearTimeout(timer);reject(err);}
          return;
        }
        if(f.type==="done"){clearTimeout(timer);resolve();}
      };
    }).finally(()=>ws.close());
    assert.ok(frames.some(f=>f.type==="text" && f.content==="assistant collab verified"),JSON.stringify(frames.filter(f=>f.type==="text").map(f=>f.content)));
    assert.equal(cards.length,5,"expected 5 cards (secret manager deny, deny ordinary, allow ordinary, create ordinary, create manager); plain manager send and create-with-role took 0 cards (an agent made by an AI needs no card since 76b70b9d1: the user gets a note after); got "+JSON.stringify(cards.map(c=>[c.kind,c.action,c.manager,c.message])));
    assert.ok(thread,"Assistant Codex session migrated");
    const delivery=JSON.parse(readFileSync(root+"/assistant-delivery.json","utf8"));
    assert.deepEqual(delivery,{kind:"assistant",projectName:"__assistant__",sessionId:thread});
    assert.ok(existsSync(other+"/assistant-created-thread"));
    // ppm/82: a Codex agent an AI created is named in codex itself (`thread/name/set`), however short its first turn was.
    // TS names it on the app-server it keeps warm; ppm-rs opens one per turn and holds a name no running turn can take
    // until the next turn starts. So the time it is named differs, and this case compares what is true once the agent's
    // next turn has run: its thread was named, once, with the title it was created under.
    {
      const created=readFileSync(other+"/assistant-created-thread","utf8").trim();
      await new Promise((resolve,reject)=>{
        const s=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/other-controls/chat/"+created+"?providerId=codex&token="+encodeURIComponent(token));
        const t=setTimeout(()=>{s.close();reject(Error(port+" naming follow-up timeout"));},15000);
        s.onerror=e=>{clearTimeout(t);reject(e);};
        s.onmessage=e=>{
          const f=JSON.parse(e.data);
          if(f.type==="session_state")s.send(JSON.stringify({type:"message",content:"naming fixture takeback followup",clientMessageId:crypto.randomUUID()}));
          if(f.type==="done"){clearTimeout(t);s.close();resolve();}
        };
      });
      let named=[];
      for(let i=0;i<150;i++){
        named=existsSync(other+"/names.jsonl")?readFileSync(other+"/names.jsonl","utf8").trim().split("\n").filter(Boolean).map(l=>JSON.parse(l)).filter(n=>n.threadId===created):[];
        if(named.length)break;
        await new Promise(r=>setTimeout(r,100));
      }
      assert.equal(named.length,1,port+" the created agent's thread is named once: "+JSON.stringify(named));
      assert.ok(["Assistant opened","Assistant Scout"].includes(named[0].name),port+" named with its title: "+JSON.stringify(named));
    }
    const mgrs=(await (await fetch("http://127.0.0.1:"+port+"/api/assistant/managers",{headers:{Authorization:"Bearer "+token}})).json()).data.managers;
    assert.deepEqual(mgrs.map(m=>m.projectName).sort(),["controls","other-controls"]);

    // Unattended (background watch-origin) vs attended Assistant->manager send guards:
    // - quiet hours holds background send without delivery or pause
    // - secret-looking background send refuses without opening a card or delivering
    // - non-manager background send & create_session refuse without cards
    // - budget exhaustion (pair limit = 2) pauses Assistant, persists assistant_budget_state, and opens a budget card
    // - user message lifts pause, resolves budget card, and attended sends succeed during quiet hours (secret opens card)
    const authHeaders={Authorization:"Bearer "+token,"Content-Type":"application/json"};
    const aiCur=(await (await fetch("http://127.0.0.1:"+port+"/api/settings/ai",{headers:authHeaders})).json()).data;
    const setPairLimit=async n=>{
      const r=await fetch("http://127.0.0.1:"+port+"/api/settings/ai",{method:"PUT",headers:authHeaders,body:JSON.stringify({...aiCur,session_collab:{...(aiCur.session_collab??{}),maxAutoMessagesPerPair:n}})});
      assert.equal(r.status,200);
    };
    await setPairLimit(2);
    // Create & prime a watched Codex chat so we know its canonical thread id before seeding assistant_watches.
    const watched=await post("/api/project/controls/chat/sessions",{providerId:"codex",title:"Watch trigger"});
    let watchedThread=null;
    const runCodexOnce=(proj,sid,content)=>new Promise((resolve,reject)=>{
      const s=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/"+proj+"/chat/"+sid+"?providerId=codex&token="+encodeURIComponent(token));
      const t=setTimeout(()=>{s.close();reject(Error(port+" codex turn timeout "+content));},15000);
      let migrated=null;
      s.onerror=e=>{clearTimeout(t);reject(e);};
      s.onmessage=e=>{
        const f=JSON.parse(e.data);
        if(f.type==="session_migrated")migrated=f.newSessionId;
        if(f.type==="session_state")s.send(JSON.stringify({type:"message",content,clientMessageId:crypto.randomUUID()}));
        if(f.type==="done"){clearTimeout(t);s.close();resolve(migrated);}
      };
    });
    watchedThread=await runCodexOnce("controls",watched.id,"watch prime");
    assert.ok(watchedThread,"watched Codex session migrated");
    const probesBefore=await (await fetch("http://127.0.0.1:8295")).json();
    const wdb=new Database(home+"/"+file);
    wdb.exec("PRAGMA busy_timeout=5000");
    wdb.exec(`CREATE TABLE IF NOT EXISTS assistant_watches (
      id TEXT PRIMARY KEY, assistant_session_id TEXT NOT NULL, target_session_id TEXT NOT NULL, target_project TEXT NOT NULL,
      target_provider TEXT NOT NULL, created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL, armed_running INTEGER NOT NULL DEFAULT 0,
      status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'fired', 'cancelled', 'expired')),
      last_event TEXT, fired_at INTEGER, delivered_at INTEGER, event_json TEXT)`);
    const nowMs=Date.now();
    wdb.query("INSERT INTO assistant_watches (id,assistant_session_id,target_session_id,target_project,target_provider,created_at,expires_at,armed_running,status) VALUES(?,?,?,?,?,?,?,0,'active')")
      .run(crypto.randomUUID(),thread,watchedThread,"controls","codex",nowMs,nowMs+6*3600_000);
    wdb.close();
    // Attach WS to the Assistant chat to observe the real watch-origin wake turn (must produce 0 approval cards).
    const bgWs=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/__assistant__/chat/"+thread+"?providerId=codex&token="+encodeURIComponent(token));
    const bgFrames=[];
    const bgCards=[];
    const bgDone=new Promise((resolve,reject)=>{
      const t=setTimeout(()=>reject(Error(port+" unattended watch turn timeout "+JSON.stringify(bgFrames.map(f=>f.type==="text"?f.content:f.type)))),25000);
      bgWs.onerror=e=>{clearTimeout(t);reject(e);};
      bgWs.onmessage=e=>{
        const f=JSON.parse(e.data);
        bgFrames.push(f);
        if(f.type==="approval_request")bgCards.push(f);
        // Only the watch turn's end: another wake turn (a manager's late reply) may end on this socket first.
        if(f.type==="done" && bgFrames.some(x=>x.type==="text" && x.content.startsWith("assistant unattended"))){clearTimeout(t);resolve();}
      };
    });
    await new Promise((resolve,reject)=>{bgWs.onopen=resolve;bgWs.onerror=reject;});
    await runCodexOnce("controls",watchedThread,"watch fire");
    await bgDone;
    assert.ok(bgFrames.some(f=>f.type==="text" && f.content==="assistant unattended verified"),JSON.stringify(bgFrames.filter(f=>f.type==="text").map(f=>f.content)));
    assert.equal(bgCards.length,0,"unattended turn must open 0 approval cards: "+JSON.stringify(bgCards));
    // Budget pause persisted in assistant_budget_state and open budget card exists.
    const bdb=new Database(home+"/"+file,{readonly:true});
    bdb.exec("PRAGMA busy_timeout=5000");
    const budgetRow=bdb.query("SELECT value FROM "+(file==="ppm.db"?"config":"settings")+" WHERE key='assistant_budget_state'").get();
    bdb.close();
    assert.ok(budgetRow,"assistant_budget_state row persisted");
    const budgetState=JSON.parse(budgetRow.value);
    assert.ok(budgetState.paused.includes(thread),"assistant paused in persisted state: "+budgetRow.value);
    assert.equal(budgetState.sends[thread]?.length,2,"2 unattended sends recorded: "+budgetRow.value);
    const openBudget=(await (await fetch("http://127.0.0.1:"+port+"/api/assistant/cards/open",{headers:authHeaders})).json()).data.cards.filter(c=>c.kind==="budget");
    assert.equal(openBudget.length,1,"open budget card created on pause");
    assert.equal(openBudget[0].payload.assistantSessionId,thread);
    // Now send an attended WS message on the SAME chat while quiet hours are still enabled:
    // pause lifts, budget card resolves, plain send succeeds during quiet hours, secret opens card and delivers once allowed.
    const attFrames=[];
    const attCards=[];
    await new Promise((resolve,reject)=>{
      const t=setTimeout(()=>reject(Error(port+" attended quiet turn timeout "+JSON.stringify(attFrames.map(f=>f.type==="text"?f.content:f.type)))),20000);
      bgWs.onerror=e=>{clearTimeout(t);reject(e);};
      bgWs.onmessage=async e=>{
        const f=JSON.parse(e.data);
        attFrames.push(f);
        if(f.type==="approval_request" && f.tool==="ppm:session_collab"){
          attCards.push(f.input);
          try{
            assert.equal(f.input.kind,"message");
            assert.ok(f.input.message.includes("attended-secret-approved"));
            await post("/api/sessions-collab/approvals/"+f.requestId,{answer:"allow_once"});
          }catch(err){clearTimeout(t);reject(err);}
        }
        if(f.type==="done"){clearTimeout(t);resolve();}
      };
      bgWs.send(JSON.stringify({type:"message",content:"assistant attended quiet fixture",clientMessageId:crypto.randomUUID()}));
    }).finally(()=>bgWs.close());
    assert.ok(attFrames.some(f=>f.type==="text" && f.content==="assistant attended verified"),JSON.stringify(attFrames.filter(f=>f.type==="text").map(f=>f.content)));
    assert.equal(attCards.length,1,"expected 1 approval card for attended secret send (0 for attended quiet send)");
    // Budget card resolves when the user wrote.
    let remainingBudget=1;
    for(let i=0;i<40 && remainingBudget>0;i++){
      remainingBudget=(await (await fetch("http://127.0.0.1:"+port+"/api/assistant/cards/open",{headers:authHeaders})).json()).data.cards.filter(c=>c.kind==="budget").length;
      if(remainingBudget>0)await Bun.sleep(50);
    }
    assert.equal(remainingBudget,0,"budget card resolved after user wrote");
    // Wait briefly for delivered Claude manager turns to hit the fake API, then verify 0 blocked deliveries and >=1 attended deliveries.
    let probesAfter=probesBefore;
    for(let i=0;i<60;i++){
      probesAfter=await (await fetch("http://127.0.0.1:8295")).json();
      if(probesAfter.attendedQuietHits>probesBefore.attendedQuietHits && probesAfter.attendedSecretHits>probesBefore.attendedSecretHits)break;
      await Bun.sleep(100);
    }
    assert.equal(probesAfter.bgBlockedHits,0,"refused background sends must never be delivered to manager");
    assert.ok(probesAfter.attendedQuietHits>probesBefore.attendedQuietHits,"attended send during quiet hours delivered");
    assert.ok(probesAfter.attendedSecretHits>probesBefore.attendedSecretHits,"attended secret send delivered after approval");
    await fetch("http://127.0.0.1:"+port+"/api/assistant/settings",{method:"PUT",headers:authHeaders,body:JSON.stringify({timezone:"UTC",quiet_hours:{enabled:false,start:"22:00",end:"07:00"}})});
    await setPairLimit(20);
    console.log("PASS port",port,"assistant-collab");
  }
}
