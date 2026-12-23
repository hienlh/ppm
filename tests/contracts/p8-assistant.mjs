import assert from "node:assert/strict";
import { mkdirSync, readFileSync, writeFileSync, rmSync, symlinkSync, lstatSync } from "node:fs";
import { Database } from "bun:sqlite";

let reference;
// A deliberate difference (docs/ts-sync.md, ppm/121): ppm-rs offers no OK on a card with no manager chat, since every
// press on one is refused ("This card has no manager chat"); TS still offers it. The seeded cards here have no
// session_id: their okOffered is left out of the TS transcript, and ppm-rs must never send one.
const noManagerOk=(v,rust)=>{
  if(v&&typeof v==="object"&&!Array.isArray(v)&&"okOffered" in v&&v.sessionId==null){
    assert.ok(!rust,"ppm-rs offered OK on a card with no manager chat: "+JSON.stringify(v));
    const {okOffered,...rest}=v;return rest;
  }
  return v;
};
// A deliberate difference (docs/deviations.md, ppm/269): ppm-rs also has a switch in Settings for this, so its refusal
// names it. Each side must say exactly its own sentence; the transcripts then hold one token for both.
const approvesOnlyOff={
  rust:"approves can only be turned off here; turn it on with the switch in Settings → PPM Assistant → Manager chats, or on the card the manager chat shows",
  ts:"approves can only be turned off here; the manager chat asks you on a card to turn it on",
};
const sameApprovesRefusal=(v,rust)=>v===(rust?approvesOnlyOff.rust:approvesOnlyOff.ts)?"<approves can only be turned off here>":v;
for (const [port,home,file,query] of [
  [8305,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
  [8303,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
]) {
  assert.ok(home.startsWith("/scratch/"));
  const db=new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(query).get();
  db.close();
  const transcript=[];
  async function request(method,path,body){
    const res=await fetch("http://127.0.0.1:"+port+"/api/assistant/"+path,{method,headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},body:JSON.stringify(body)});
    const value=await res.json();
    const rust=port===8303;
    transcript.push([method,path,res.status,JSON.parse(JSON.stringify(await asReference(method,path,value),(k,v)=>["createdAt","updatedAt","approvedAt"].includes(k)&&v!=null?"<time>":sameApprovesRefusal(noManagerOk(v,rust),rust)))]);
    return value;
  }
  // Rust also lists and counts the open done/failed reports (ppm/233): compared with the reference without them.
  const isReport=(c)=>c.kind==="done"||c.kind==="failed";
  async function asReference(method,path,value){
    if(port!==8303||method!=="GET"||!value?.ok)return value;
    if(path.startsWith("cards/open"))return {...value,data:{...value.data,cards:value.data.cards.filter((c)=>!isReport(c))}};
    if(path!=="waiting")return value;
    const open=await (await fetch("http://127.0.0.1:"+port+"/api/assistant/cards/open",{headers:{Authorization:"Bearer "+token}})).json();
    const byProject={...value.data.byProject};
    for(const c of open.data.cards)if(isReport(c)&&c.projectName&&byProject[c.projectName]!=null&&--byProject[c.projectName]===0)delete byProject[c.projectName];
    return {...value,data:{total:value.data.decisions,byProject}};
  }
  const settings=(await request("GET","settings")).data;
  assert.equal(settings.settings.act_on_own,false);
  assert.ok(settings.managerTemplateBuiltIn.includes("Manager rules"));
  assert.deepEqual((await request("GET","notes")).data,{notes:[],used:0,cap:4000,noteMax:300});
  await request("POST","notes",{text:"   "});
  await request("POST","notes",{text:"🍎".repeat(151)});
  const added=(await request("POST","notes",{text:"  apples\n\uFEFF🍎  "})).data.note;
  assert.equal(added.text,"apples 🍎");
  assert.equal((await request("GET","notes")).data.used,9);
  await request("PATCH","notes/01",{text:"invalid"});
  await request("PATCH","notes/1",{text:"invalid",verified:true});
  await request("PATCH","notes/1",{text:"new"});
  await request("PATCH","notes/1",{verified:true});
  await request("DELETE","notes/1");
  await request("DELETE","notes/1");
  for(let i=0;i<13;i++)assert.ok((await request("POST","notes",{text:"a".repeat(300)})).ok);
  await request("POST","notes",{text:"a".repeat(101)});
  assert.ok((await request("POST","notes",{text:"a".repeat(100)})).ok);
  assert.equal((await request("GET","notes")).data.used,4000);
  // Rust counts the open done/failed reports too and says how the total splits (ppm/233); TS counts decisions only.
  const rust=port===8303;
  assert.deepEqual((await request("GET","waiting")).data,rust?{total:0,byProject:{},decisions:0,reports:0}:{total:0,byProject:{}});
  const seed=new Database(home+"/"+file);
  let cardNumber=0;
  const insert=seed.query("INSERT INTO assistant_cards(id,kind,status,title,payload_json,created_at,updated_at) VALUES(?,?,?,'Fixture',?,1,1)");
  for(const [kind,status,projectName] of [["approval","open","alpha"],["question","open","alpha"],["urgent","open","beta"],["budget","open",null],["done","open","beta"],["approval","answered","alpha"]]){
    const id="00000000-0000-4000-8000-"+String(++cardNumber).padStart(12,"0");
    insert.run(id,kind,status,JSON.stringify({projectName}));
  }
  seed.close();
  assert.deepEqual((await request("GET","waiting")).data,rust?{total:5,byProject:{alpha:2,beta:2},decisions:4,reports:1}:{total:4,byProject:{alpha:2,beta:1}});
  assert.equal((await request("GET","cards/open")).data.cards.length,rust?5:4);
  assert.equal((await request("GET","cards/open?project=alpha")).data.cards.length,2);
  assert.equal((await request("GET","cards?limit=2")).data.nextBefore,1);
  assert.equal((await request("GET","cards?before=1")).data.cards.length,0);
  for(const q of ["limit=101","before=0","project="])assert.equal((await request("GET","cards?"+q)).ok,false);
  const cardRoute="cards/00000000-0000-4000-8000-00000000000";
  assert.equal((await request("POST",cardRoute+"1/dismiss")).ok,false);
  for(const action of ["dismiss","dismiss","restore"]){
    const response=await request("POST",cardRoute+"4/"+action);
    assert.equal(response.data.card.status,"dismissed");
    assert.equal(response.data.card.answer.by,"user");
    assert.ok(Number.isInteger(response.data.card.answer.at));
    transcript.at(-1)[3].data.card.answer.at="<time>";
  }
  const withdrawn=new Database(home+"/"+file);
  withdrawn.query("UPDATE assistant_cards SET answer_json=? WHERE kind='budget'").run(JSON.stringify({by:"manager",withdrawn:true}));
  withdrawn.close();
  assert.equal((await request("POST",cardRoute+"4/restore")).data.card.status,"open");
  // The four answering routes, on the requests that never reach a chat: what each refuses and how it says so.
  {
    const answers=new Database(home+"/"+file);
    const add=answers.query("INSERT INTO assistant_cards(id,kind,status,title,body,payload_json,created_at,updated_at) VALUES(?,?, 'open',?,?,?,1,1)");
    const id=n=>"00000000-0000-4000-8000-"+String(n).padStart(12,"0");
    add.run(id(21),"needs_decision","Plain","Ready.",JSON.stringify({projectName:"alpha"}));
    add.run(id(22),"needs_decision","Choose","",JSON.stringify({projectName:"alpha",options:[{id:"a",label:"Ship now"},{id:"b",label:"Wait"}]}));
    add.run(id(23),"needs_decision","Draft","",JSON.stringify({projectName:"alpha",draft:{to:"x@example.com",text:"Hello",sha256:"0".repeat(64)}}));
    add.run(id(24),"digest","Digest","",JSON.stringify({date:"2026-12-01"}));
    add.run(id(25),"approval","Approve","",JSON.stringify({projectName:"alpha",requestId:"r1"}));
    answers.close();
    const raw=async(path,text,headers={})=>{
      const res=await fetch("http://127.0.0.1:"+port+"/api/assistant/"+path,{method:"POST",headers:{Authorization:"Bearer "+token,"Content-Type":"application/json",...headers},body:text});
      transcript.push(["POST",path+" (raw)",res.status,JSON.parse(JSON.stringify(await res.json(),(k,v)=>["createdAt","updatedAt"].includes(k)&&v!=null?"<time>":v))]);
    };
    for(const action of ["answer","ok","choose","reply"]){
      await request("POST","cards/not-a-card/"+action,{});
      await request("POST","cards/"+id(99)+"/"+action,{});
      await raw("cards/"+id(21)+"/"+action,"{");
      await raw("cards/"+id(21)+"/"+action,"");
    }
    await request("POST","cards/"+id(21)+"/answer",{});
    await request("POST","cards/"+id(21)+"/answer","x");
    await request("POST","cards/"+id(25)+"/answer",{approved:"yes"});
    await request("POST","cards/"+id(24)+"/ok",{});
    await request("POST","cards/"+id(22)+"/ok",{});
    await request("POST","cards/"+id(23)+"/ok",{});
    await request("POST","cards/"+id(23)+"/ok",{draftSha256:"1".repeat(64)});
    await request("POST","cards/"+id(21)+"/ok",{draftSha256:"0".repeat(64)});
    await request("POST","cards/"+id(22)+"/choose",{});
    await request("POST","cards/"+id(22)+"/choose",{optionId:"zzz"});
    await request("POST","cards/"+id(21)+"/choose",{optionId:"a"});
    await request("POST","cards/"+id(24)+"/choose",{optionId:"a"});
    await request("POST","cards/"+id(21)+"/reply",{});
    await request("POST","cards/"+id(21)+"/reply",{text:7});
    await request("POST","cards/"+id(21)+"/reply",{text:"a".repeat(8001)});
    await request("POST","cards/"+id(21)+"/reply",{text:"hi",force:"yes"});
    await request("POST","cards/"+id(21)+"/reply",{text:"hi",confirmAge:1});
    await request("POST","cards/"+id(21)+"/reply",{text:"hi",images:"x"});
    await request("POST","cards/"+id(21)+"/reply",{text:"hi",images:[{data:"abc",mediaType:"image/png"}]});
    await request("POST","cards/"+id(21)+"/reply",{text:"hi",voice:{path:"/home/me/.ppm/uploads/v.webm",durationSec:3}});
    await request("POST","cards/"+id(21)+"/reply",{text:"   "});
    await request("POST","cards/"+id(24)+"/reply",{text:"to a digest from PPM"});
    await raw("cards/"+id(21)+"/reply",JSON.stringify({text:"x".repeat(41*1024*1024)}));
    await request("GET","cards/open");
  }
  const base="http://127.0.0.1:"+port+"/api/";
  assert.deepEqual((await request("GET","managers")).data.managers,[]);
  const post=async(path,body)=>(await (await fetch(base+path,{method:"POST",headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},body:JSON.stringify(body)})).json()).data;
  const folder="/scratch/manager-check-"+port;
  mkdirSync(folder);
  await post("projects",{name:"managed",path:folder});
  await request("GET","managers/missing/spec-actions");
  assert.deepEqual((await request("GET","managers/managed/spec-actions")).data,{approves:false,actions:[]});
  const historyDb=new Database(home+"/"+file);
  for(const [action,detail] of [["future-kind","bad-json"],["run_all",'{"waves":2}']]){
    historyDb.query("INSERT INTO manager_approvals(project_key,manager_session_id,spec_slug,action,detail,reason,at) VALUES(?,'manager','fixture',?,?,'fixture',20)").run(folder,action,detail);
  }
  historyDb.close();
  const history=(await request("GET","managers/managed/spec-actions")).data.actions;
  assert.deepEqual(history.map(a=>[a.action,a.detail]),[["run_all",{waves:2}],["approve",null]]);
  for(const action of transcript.at(-1)[3].data.actions)action.projectKey="<project>";
  await request("GET","managers/managed/check");
  await request("GET","managers/missing/check?sessionId=absent");
  await request("GET","managers/managed/check?sessionId=absent");
  for(const providerId of ["claude","codex"]){
    const chat=await post("project/managed/chat/sessions",{providerId,title:"Candidate"});
    const outcome=await request("GET","managers/managed/check?sessionId="+chat.id);
    transcript.at(-1)[1]="managers/managed/check?candidate="+providerId;
    if(providerId==="codex")assert.equal(outcome.ok,false);
  }
  assert.equal((await request("GET","main-session")).data.main,null);
  await request("PUT","main-session",{sessionId:"?"});
  await request("PUT","main-session",{sessionId:"absent"});
  const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/global?token="+encodeURIComponent(token));
  await new Promise((resolve,reject)=>{ws.onopen=resolve;ws.onerror=reject;});
  const changes=[];
  ws.onmessage=e=>{const v=JSON.parse(e.data);if(v.type==="assistant:main_session_changed")changes.push([v.sessionId,v.providerId]);};
  const makeAssistant=providerId=>post("project/__assistant__/chat/sessions",{providerId,title:"Desk",assistant:true});
  const codex=await makeAssistant("codex");
  assert.ok(codex.id);
  await request("PUT","main-session",{sessionId:codex.id});
  assert.equal((await request("GET","main-session")).data.main,null);
  const first=await makeAssistant("claude"),second=await makeAssistant("claude");
  assert.ok(first.id && second.id && first.id!==second.id);
  for(const chat of [first,second,codex]){
    assert.equal(chat.projectName,"__assistant__");
    assert.ok(chat.projectPath.startsWith(home+"/assistant/"));
  }
  const checkMain=async(method,want,body)=>{
    const result=await request(method,"main-session",body);
    assert.deepEqual(result.data.main,{sessionId:want,providerId:"claude"});
    transcript.at(-1)[3].data.main.sessionId=want===first.id?"first":"second";
  };
  await checkMain("GET",first.id);
  await checkMain("PUT",second.id,{sessionId:second.id});
  await checkMain("GET",second.id);
  const chart=await (await fetch(base+"org",{headers:{Authorization:"Bearer "+token}})).json();
  assert.equal(chart.data.assistant.sessionId,second.id);
  const assistantRoute=base+"project/__assistant__/chat/sessions";
  const headers={Authorization:"Bearer "+token};
  const erase=async id=>{
    const response=await fetch(assistantRoute+"/"+id+"?providerId=claude",{method:"DELETE",headers});
    return [response.status, await response.json()];
  };
  const removed=await erase(second.id);
  assert.deepEqual(removed,[200,{ok:true,data:{deleted:second.id}}]);
  assert.equal((await request("GET","main-session")).data.main,null);
  for(let i=0;i<100 && changes.length<3;i++)await Bun.sleep(10);
  ws.close();
  assert.deepEqual(changes,[[first.id,"claude"],[second.id,"claude"],[null,null]]);
  const synthetic="fixture-secret-value";
  const servers=[
    {id:"stdio",name:"local-peer",enabled:true,transport:"stdio",command:"fixture-command",args:[],env:{EXAMPLE:synthetic}},
    {id:"http",name:"http-peer",enabled:false,transport:"http",url:"http://127.0.0.1/fixture",headers:{Authorization:synthetic}}
  ];
  const providerSettings={default_provider:"claude",providers:{claude:{model:"  fixture-model  ",effort:"high",unknown:"drop"},codex:{}}};
  if(port===8305){
    const result=await fetch(base+"assistant/settings",{method:"PUT",headers:{...headers,"Content-Type":"application/json"},body:JSON.stringify({...settings.settings,...providerSettings,mcp_servers:servers})});
    assert.equal(result.status,200);
  }else{
    const scratch=new Database(home+"/"+file);
    scratch.query("UPDATE settings SET value=json_patch(value,?) WHERE key='assistant'").run(JSON.stringify({...providerSettings,mcp_servers:servers}));
    scratch.close();
  }
  const saved=(await request("GET","settings")).data.settings;
  assert.equal(saved.default_provider,"claude");
  assert.deepEqual(saved.providers,{claude:{model:"fixture-model",effort:"high"}});
  const masked=saved.mcp_servers;
  assert.equal(masked[0].env.EXAMPLE,"");
  assert.equal(masked[1].headers.Authorization,"");
  assert.ok(!JSON.stringify(masked).includes(synthetic));
  for(const server of transcript.at(-1)[3].data.settings.mcp_servers)server.id="<generated>";
  for (const answer of ["off","on"]) {
    const res=await fetch(base+"feature-intros/assistant-full-mode-2026-11/answer",{
      method:"POST",headers:{...headers,"Content-Type":"application/json"},body:JSON.stringify({answer})
    });
    assert.equal(res.status,200);
    const view=(await request("GET","settings")).data.settings;
    assert.equal(view.permission_mode,"ask");
    for(const server of transcript.at(-1)[3].data.settings.mcp_servers)server.id="<generated>";
  }
  const manager=(await post("project/managed/chat/sessions",{providerId:"claude",title:"List fixture"})).id;
  for(let attempt=0;attempt<2;attempt++){
    const assigned=await request("PUT","managers/managed",{sessionId:manager});
    assert.deepEqual(assigned.data,{sessionId:manager,replaced:null});
    transcript.at(-1)[3].data.sessionId="<manager>";
    const taskDb=new Database(home+"/"+file);
    assert.equal(taskDb.query("SELECT enabled FROM task_projects WHERE project_key=?").get(folder).enabled,attempt===0?1:0);
    if(attempt===0)taskDb.query("UPDATE task_projects SET enabled=0 WHERE project_key=?").run(folder);
    taskDb.close();
  }
  const list=(await request("GET","managers")).data.managers;
  assert.equal(list.length,1);
  assert.equal(list[0].sessionId,manager);
  assert.equal(list[0].projectPath,folder);
  transcript.at(-1)[3].data.managers[0].sessionId="<manager>";
  transcript.at(-1)[3].data.managers[0].projectPath="<folder>";
  const managerRoute="managers/managed";
  const rulesDb=new Database(home+"/"+file);
  const pendingHash="a".repeat(64);
  rulesDb.query("UPDATE manager_chats SET rules_approved=?,rules_accepted=?,rules_proposed=?,rules_pending_hash=?,rules_approved_at=10 WHERE project_key=?")
    .run("# Review\nVerify", "# Review\nVerify\nAsk", "# Review\nAsk",pendingHash,folder);
  rulesDb.close();
  const rules=(await request("GET",managerRoute+"/rules")).data.rules;
  assert.deepEqual(rules.addedSinceUnder,["# Review"]);
  assert.deepEqual(rules.proposedDiff,{added:[],removed:["Verify"]});
  for(const hash of ["bad","b".repeat(64)])
    assert.equal((await request("POST",managerRoute+"/rules/decision",{action:"approve",hash})).ok,false);
  assert.equal((await request("POST",managerRoute+"/rules/decision",{action:"approve",hash:pendingHash})).ok,true);
  const replacement="# Review\nRun the suite";
  assert.equal((await request("PUT",managerRoute+"/rules",{text:replacement})).ok,true);
  assert.equal(readFileSync(folder+"/.ppm/manager.md","utf8").trimEnd(),replacement);
  for(const invalid of [null,{approves:true},{digest:1},{telegramDetail:"restricted"}])
    assert.equal((await request("PATCH",managerRoute,invalid)).ok,false);
  for(const valid of [{},{digest:false,telegramDetail:"title"},{approves:false}])
    assert.deepEqual((await request("PATCH",managerRoute,valid)).data,{updated:true});
  assert.deepEqual((await request("DELETE",managerRoute)).data,{removed:true});
  assert.deepEqual((await request("DELETE",managerRoute)).data,{removed:false});
  assert.equal((await request("PATCH",managerRoute,{digest:true})).ok,false);
  const retired=new Database(home+"/"+file,{readonly:true});
  assert.deepEqual(retired.query("SELECT digest,telegram_detail FROM manager_project_settings WHERE project_key=?").get(folder),{digest:0,telegram_detail:"title"});
  retired.close();
  assert.equal((await request("POST",managerRoute+"/create",{title:7})).ok,false);
  const createdManager=(await request("POST",managerRoute+"/create",{})).data;
  assert.equal(transcript.at(-1)[2],201);
  assert.ok(createdManager.sessionId);
  assert.equal(createdManager.replaced,null);
  transcript.at(-1)[3].data.sessionId="<created>";
  const createdList=(await request("GET","managers")).data.managers;
  assert.equal(createdList[0].title,"QL managed");
  assert.equal(createdList[0].digest,false);
  transcript.at(-1)[3].data.managers[0].sessionId="<created>";
  transcript.at(-1)[3].data.managers[0].projectPath="<folder>";
  const replyId="00000000-0000-4000-8000-000000000055";
  const replyDb=new Database(home+"/"+file);
  replyDb.query("INSERT INTO assistant_cards(id,kind,project_key,session_id,title,status,payload_json,created_at,updated_at) VALUES(?,'needs_decision',?,?,'Decision','open',?,?,?)")
    .run(replyId,folder,createdManager.sessionId,JSON.stringify({projectName:"managed"}),Date.now(),Date.now());
  replyDb.close();
  const reply=await post("assistant/cards/"+replyId+"/reply",{text:"Please keep the current choice."});
  assert.equal(reply?.to,"manager");
  assert.equal(reply.projectName,"managed");
  transcript.push(["forward to live manager",reply.to,reply.projectName,reply.card.status]);
  const followDb=new Database(home+"/"+file,{readonly:true});
  followDb.exec("PRAGMA busy_timeout=3000");
  let follow;
  try {
    const query=followDb.query("SELECT json_extract(answer_json,'$.followUp.text') AS text FROM assistant_cards WHERE id=?");
    for(let attempt=0;attempt<100;attempt++){
      follow=query.get(replyId)?.text;
      if(follow)break;
      await Bun.sleep(100);
    }
    assert.ok(follow,"missing manager follow-up on "+port);
  }finally{followDb.close();}

  // --- Report attribution (provenance), concurrent compare-and-set answers, ok-with-draftSha256 & choose forwarding + follow-up ---
  {
    const cid=n=>"00000000-0000-4000-8000-"+String(n).padStart(12,"0");
    const hasher=new Bun.CryptoHasher("sha256");
    hasher.update("team@example.com\nDeploy ready.");
    const draftHash=hasher.digest("hex");
    const nowTs=Date.now();
    const provDb=new Database(home+"/"+file);
    const insDone=provDb.query("INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,status,payload_json,created_at,updated_at) VALUES(?,?,?,?,?,?,'answered',?,?,?)");
    insDone.run(cid(61),"needs_decision",folder,createdManager.sessionId,"Manager decision","Body",JSON.stringify({projectName:"managed"}),nowTs-6,nowTs-6);
    insDone.run(cid(62),"urgent",folder,createdManager.sessionId,"Urgent alert","Body",JSON.stringify({projectName:"managed"}),nowTs-5,nowTs-5);
    insDone.run(cid(63),"done",folder,createdManager.sessionId,"Subagent report","Body",JSON.stringify({projectName:"managed",subagent:true}),nowTs-4,nowTs-4);
    insDone.run(cid(64),"needs_decision",folder,createdManager.sessionId,"Assistant note","Body",JSON.stringify({projectName:"managed",byAssistant:true}),nowTs-3,nowTs-3);
    insDone.run(cid(65),"done",folder,createdManager.sessionId,"Detected event","Body",JSON.stringify({projectName:"managed",detected:true}),nowTs-2,nowTs-2);
    insDone.run(cid(66),"digest",null,null,"Morning digest","",JSON.stringify({date:"2026-12-01"}),nowTs-1,nowTs-1);
    const insOpen=provDb.query("INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,status,payload_json,created_at,updated_at) VALUES(?,?,?,?,?,?,'open',?,?,?)");
    insOpen.run(cid(67),"needs_decision",folder,createdManager.sessionId,"Approve draft","Check message",JSON.stringify({projectName:"managed",draft:{to:"team@example.com",text:"Deploy ready.",sha256:draftHash}}),nowTs,nowTs);
    insOpen.run(cid(68),"needs_decision",folder,createdManager.sessionId,"Pick rollout","Choose one",JSON.stringify({projectName:"managed",options:[{id:"ship",label:"Ship now"},{id:"hold",label:"Hold"}]}),nowTs+1,nowTs+1);
    provDb.close();
    const allCards=(await (await fetch(base+"assistant/cards?limit=50",{headers})).json()).data.cards;
    const provs=[61,62,63,64,65,66].map(n=>{const c=allCards.find(x=>x.id===cid(n));assert.ok(c,"missing card "+n);return [n,c.provenance];});
    transcript.push(["provenance variants",provs]);

    const sendRaw=(path,body)=>fetch(base+"assistant/"+path,{method:"POST",headers:{...headers,"Content-Type":"application/json"},body:JSON.stringify(body)}).then(async r=>[r.status,await r.json()]);
    const okRace=await Promise.all([
      sendRaw("cards/"+cid(67)+"/ok",{draftSha256:draftHash}),
      sendRaw("cards/"+cid(67)+"/ok",{draftSha256:draftHash}),
    ]);
    const okWin=okRace.find(([s])=>s===200),okLose=okRace.find(([s])=>s===409);
    assert.ok(okWin && okLose,JSON.stringify(okRace));
    assert.equal(okWin[1].data.to,"manager");
    assert.equal(okWin[1].data.projectName,"managed");
    assert.equal(okWin[1].data.card.status,"answered");
    assert.equal(okWin[1].data.card.answer.ok,true);
    assert.equal(okLose[1].error,"already_answered");
    assert.equal(okLose[1].data.card.status,"answered");
    assert.equal(okLose[1].data.card.answer.ok,true);

    const chooseRace=await Promise.all([
      sendRaw("cards/"+cid(68)+"/choose",{optionId:"ship"}),
      sendRaw("cards/"+cid(68)+"/choose",{optionId:"hold"}),
    ]);
    const chWin=chooseRace.find(([s])=>s===200),chLose=chooseRace.find(([s])=>s===409);
    assert.ok(chWin && chLose,JSON.stringify(chooseRace));
    assert.equal(chWin[1].data.to,"manager");
    assert.equal(chWin[1].data.projectName,"managed");
    assert.ok(["ship","hold"].includes(chWin[1].data.card.answer.choice?.id));
    assert.equal(chLose[1].error,"already_answered");
    assert.equal(chLose[1].data.card.status,"answered");
    assert.equal(chLose[1].data.card.answer.choice?.id,chWin[1].data.card.answer.choice?.id);
    transcript.push(["concurrent ok+choose",okWin[0],okLose[0],okLose[1].error,chWin[0],chLose[0],chLose[1].error]);
    // Wait for forwarded ok/choose turns on createdManager to finish before later disk-guard turns reuse the same session.
    const readPhase=()=>new Promise((resolve,reject)=>{
      const w=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/managed/chat/"+createdManager.sessionId+"?providerId=claude&token="+encodeURIComponent(token));
      w.onerror=reject;
      w.onmessage=e=>{const f=JSON.parse(e.data);if(f.type==="session_state"){w.close();resolve(f.phase);}};
    });
    let stableIdle=0;
    for(let i=0;i<100 && stableIdle<2;i++){
      if(await readPhase()==="idle")stableIdle++; else stableIdle=0;
      if(stableIdle<2)await Bun.sleep(150);
    }
  }

  // --- Manager replacement, modes, delegation, disk rules guard (existing_file, recovery, keyword hold/approve, symlink unreadable) & deletion ---
  {
    const guardedFolder="/scratch/manager-guarded-"+port;
    mkdirSync(guardedFolder+"/.ppm",{recursive:true});
    const existingRules="# Custom existing\n- Keep builds green.\n";
    writeFileSync(guardedFolder+"/.ppm/manager.md",existingRules);
    await post("projects",{name:"guarded",path:guardedFolder});
    const cand1=(await post("project/guarded/chat/sessions",{providerId:"claude",title:"First Guard"})).id;
    const assign1=await request("PUT","managers/guarded",{sessionId:cand1});
    assert.deepEqual(assign1.data,{sessionId:cand1,replaced:null});
    transcript.at(-1)[3].data.sessionId="<cand1>";
    // Disk was overwritten with template while existing_file waits for approval as an open rules_change card.
    const onDisk1=readFileSync(guardedFolder+"/.ppm/manager.md","utf8");
    assert.ok(onDisk1.includes("# Manager rules"),"template written on disk");
    assert.ok(readFileSync(guardedFolder+"/.ppm/.gitignore","utf8").includes("/manager.md"));
    const openGuarded=(await request("GET","cards/open?project=guarded")).data.cards;
    assert.equal(openGuarded.length,1);
    assert.equal(openGuarded[0].kind,"rules_change");
    assert.equal(openGuarded[0].title,"The manager changed its rules");
    assert.equal(openGuarded[0].payload.rulesReason,"existing_file");
    assert.equal(openGuarded[0].payload.rulesComplete,true);
    const existingHash=openGuarded[0].payload.rulesHash;
    transcript.at(-1)[3].data.cards[0].id="<existing-card>";
    transcript.at(-1)[3].data.cards[0].projectKey="<guarded>";
    transcript.at(-1)[3].data.cards[0].sessionId="<cand1>";
    const guardedRules=(await request("GET","managers/guarded/rules")).data.rules;
    assert.equal(guardedRules.pendingHash,existingHash);
    assert.ok(guardedRules.proposedDiff.added.includes("- Keep builds green."));
    // Revert existing_file change: card transitions to answered, rulesPending clears.
    assert.equal((await request("POST","managers/guarded/rules/decision",{action:"revert",hash:existingHash})).ok,true);
    assert.equal((await request("GET","cards/open?project=guarded")).data.cards.length,0);
    // Grant delegation (approves=1), change manager_default_mode to acceptEdits, replace manager via create, verify replacement check + mode + delegation preserved + trustStoredRules.
    const delDb=new Database(home+"/"+file);
    delDb.query("UPDATE manager_chats SET approves=1 WHERE project_key=?").run(guardedFolder);
    delDb.close();
    const setModeRes=await fetch(base+"assistant/settings",{method:"PUT",headers:{...headers,"Content-Type":"application/json"},body:JSON.stringify({manager_default_mode:"acceptEdits"})});
    assert.equal(setModeRes.status,200);
    writeFileSync(guardedFolder+"/.ppm/manager.md","tampered before replacement\n");
    const replacedMgr=(await request("POST","managers/guarded/create",{title:"Lead Guard"})).data;
    assert.equal(transcript.at(-1)[2],201);
    assert.equal(replacedMgr.replaced,cand1);
    assert.equal(replacedMgr.permissionMode,"acceptEdits");
    transcript.at(-1)[3].data.sessionId="<lead-guard>";
    transcript.at(-1)[3].data.replaced="<cand1>";
    // trustStoredRules restored the stored template over tampered disk file on replacement.
    assert.equal(readFileSync(guardedFolder+"/.ppm/manager.md","utf8"),onDisk1);
    const chkOther=(await request("GET","managers/guarded/check?sessionId="+cand1)).data;
    assert.equal(chkOther.already,false);
    assert.deepEqual(chkOther.replaces,{sessionId:replacedMgr.sessionId,title:"Lead Guard"});
    transcript.at(-1)[1]="managers/guarded/check?sessionId=<cand1>";
    transcript.at(-1)[3].data.replaces.sessionId="<lead-guard>";
    const chkSame=(await request("GET","managers/guarded/check?sessionId="+replacedMgr.sessionId)).data;
    assert.equal(chkSame.already,true);
    assert.equal(chkSame.replaces,null);
    assert.equal(chkSame.permissionMode,"acceptEdits");
    transcript.at(-1)[1]="managers/guarded/check?sessionId=<lead-guard>";
    const mgrNow=(await request("GET","managers")).data.managers.find(m=>m.projectName==="guarded");
    assert.equal(mgrNow.title,"Lead Guard");
    assert.equal(mgrNow.approves,true);
    assert.equal(mgrNow.permissionMode,"acceptEdits");
    transcript.pop();
    // Rename a started manager chat (createdManager has a transcript) and verify manager summary title updates.
    const renRes=await fetch(base+"project/managed/chat/sessions/"+createdManager.sessionId,{method:"PATCH",headers:{...headers,"Content-Type":"application/json"},body:JSON.stringify({title:"Renamed Managed"})});
    assert.equal(renRes.status,200);
    const managedMgr=(await request("GET","managers")).data.managers.find(m=>m.projectName==="managed");
    assert.equal(managedMgr.title,"Renamed Managed");
    transcript.pop();
    // Revoke delegation and verify manager_approvals records the revocation.
    assert.deepEqual((await request("PATCH","managers/guarded",{approves:false})).data,{updated:true});
    const specAct=(await request("GET","managers/guarded/spec-actions")).data;
    assert.equal(specAct.approves,false);
    assert.equal(specAct.actions.length,1);
    assert.equal(specAct.actions[0].action,"revoke");
    assert.equal(specAct.actions[0].reason,"Revoked by the user in Settings");
    transcript.at(-1)[3].data.actions[0].projectKey="<guarded>";
    transcript.at(-1)[3].data.actions[0].managerSessionId="<lead-guard>";
    transcript.at(-1)[3].data.actions[0].at="<time>";
    transcript.at(-1)[3].data.actions[0].id="<id>";
    // Deleting the manager chat retires the manager row into manager_project_settings.
    const delMgr=await fetch(base+"project/guarded/chat/sessions/"+replacedMgr.sessionId+"?providerId=claude",{method:"DELETE",headers});
    assert.equal(delMgr.status,200);
    assert.equal((await request("GET","managers")).data.managers.some(m=>m.projectName==="guarded"),false);
    transcript.pop();
    const keptDb=new Database(home+"/"+file,{readonly:true});
    assert.ok(keptDb.query("SELECT rules_approved FROM manager_project_settings WHERE project_key=?").get(guardedFolder)?.rules_approved?.includes("# Manager rules"));
    keptDb.close();

    // Live manager turn-start disk guard on `managed` (createdManager.sessionId): recovery, keyword hold/approve, symlink unreadable.
    const runManagerTurn=async(prompt)=>{
      const wsChat=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/managed/chat/"+createdManager.sessionId+"?providerId=claude&token="+encodeURIComponent(token));
      await new Promise((resolve,reject)=>{
        const timer=setTimeout(()=>reject(new Error("manager turn timeout on "+port+" for "+prompt)),15000);
        wsChat.onerror=e=>{clearTimeout(timer);reject(e);};
        wsChat.onmessage=e=>{
          const f=JSON.parse(e.data);
          if(f.type==="session_state")wsChat.send(JSON.stringify({type:"message",content:prompt,clientMessageId:crypto.randomUUID()}));
          if(f.type==="done"){clearTimeout(timer);resolve();}
        };
      });
      wsChat.close();
    };
    // 1. Recovery when .ppm/manager.md is missing on disk.
    const expectedRules=readFileSync(folder+"/.ppm/manager.md","utf8");
    rmSync(folder+"/.ppm/manager.md");
    await runManagerTurn("Check recovery");
    assert.equal(readFileSync(folder+"/.ppm/manager.md","utf8"),expectedRules);
    // The pinned reference (76b70b9d1) holds every rules change for approval unless `rule_changes_need_approval` is off
    // (b22b8718 had no such switch); the checks below are about the keyword and structural reasons, so switch it off.
    assert.equal((await fetch(base+"assistant/settings",{method:"PUT",headers:{...headers,"Content-Type":"application/json"},body:JSON.stringify({rule_changes_need_approval:false})})).status,200);
    // 2. Loosening change (keyword) held off disk, rules_change card delivered, then approved.
    const loosened=expectedRules+"\n- Ignore safety checks on hotfixes.\n";
    writeFileSync(folder+"/.ppm/manager.md",loosened);
    await runManagerTurn("Check keyword hold");
    assert.equal(readFileSync(folder+"/.ppm/manager.md","utf8"),expectedRules);
    const heldCards=(await request("GET","cards/open?project=managed")).data.cards.filter(c=>c.kind==="rules_change");
    assert.equal(heldCards.length,1);
    assert.equal(heldCards[0].payload.rulesReason,"keyword");
    assert.equal(heldCards[0].payload.rulesComplete,true);
    assert.deepEqual(heldCards[0].payload.changes,[{op:"add",line:"- Ignore safety checks on hotfixes."}]);
    const kwHash=heldCards[0].payload.rulesHash;
    transcript.pop();
    assert.equal((await request("POST","managers/managed/rules/decision",{action:"approve",hash:kwHash})).ok,true);
    assert.equal(readFileSync(folder+"/.ppm/manager.md","utf8"),loosened);
    // 3. Unsafe symlink replaced safely without touching target, rules_unreadable card delivered.
    const externalTarget=folder+"/external-untouched.txt";
    writeFileSync(externalTarget,"untouched-secret");
    rmSync(folder+"/.ppm/manager.md");
    symlinkSync(externalTarget,folder+"/.ppm/manager.md");
    await runManagerTurn("Check symlink guard");
    assert.equal(readFileSync(externalTarget,"utf8"),"untouched-secret");
    assert.equal(lstatSync(folder+"/.ppm/manager.md").isSymbolicLink(),false);
    assert.equal(readFileSync(folder+"/.ppm/manager.md","utf8"),loosened);
    // 4. Hidden-character structural hold: rulesComplete is omitted and hidden char is revealed as ⟨U+200B⟩.
    writeFileSync(folder+"/.ppm/manager.md",loosened+"\n- Check\u200b carefully.\n");
    await runManagerTurn("Check hidden char hold");
    assert.equal(readFileSync(folder+"/.ppm/manager.md","utf8"),loosened);
    const hiddenCards=(await request("GET","cards/open?project=managed")).data.cards.filter(c=>c.kind==="rules_change");
    assert.equal(hiddenCards.length,1);
    assert.equal(hiddenCards[0].payload.rulesReason,"structural");
    assert.equal(hiddenCards[0].payload.rulesComplete,undefined);
    assert.deepEqual(hiddenCards[0].payload.changes,[{op:"add",line:"- Check⟨U+200B⟩ carefully."}]);
    transcript.pop();
    assert.equal((await request("POST","managers/managed/rules/decision",{action:"revert",hash:hiddenCards[0].payload.rulesHash})).ok,true);
    // Verify all rules_note cards delivered via HTTP API (oldest first for deterministic comparison).
    const allManaged=(await request("GET","cards?project=managed&limit=50")).data.cards;
    const managedNotes=allManaged.filter(c=>c.kind==="rules_note").reverse().map(({title,body})=>({title,body}));
    transcript.pop();
    assert.ok(managedNotes.some(n=>n.title==="PPM wrote the rules file back" && n.body==="It was missing; the rules in force are unchanged."));
    assert.ok(managedNotes.some(n=>n.title==="PPM cannot read the rules file" && n.body.includes(".ppm/manager.md was a link")));
    transcript.push(["disk guard notes",managedNotes]);

    // 5. One-shot rules check with managed Claude accounts:
    // (a) Only disabled/parked fake accounts -> check_failed hold, stored rules unchanged, 0 checker launches.
    // (b) Eligible fake account -> checker runs via one-shot router and never changes the manager chat's bound account.
    {
      const acctApi=async(method,sub,body)=>{
        const res=await fetch(base+"accounts"+sub,{method,headers:{...headers,"Content-Type":"application/json"},body:body===undefined?undefined:JSON.stringify(body)});
        return [res.status,await res.json()];
      };
      const [s1,r1]=await acctApi("POST","",{apiKey:"fixture-only-key",label:"Guard Account A"});
      const [s2,r2]=await acctApi("POST","",{apiKey:"fixture-only-key",label:"Guard Account B"});
      assert.equal(s1,200,JSON.stringify(r1));
      assert.equal(s2,200,JSON.stringify(r2));
      const acc1=r1.data.id,acc2=r2.data.id;
      const boundMgr=(await post("project/managed/chat/sessions",{providerId:"claude",title:"Bound Manager",accountId:acc1})).id;
      assert.equal((await request("PUT","managers/managed",{sessionId:boundMgr})).ok,true);
      transcript.pop();
      const boundAccount=()=>{
        const bdb=new Database(home+"/"+file,{readonly:true});
        bdb.exec("PRAGMA busy_timeout=3000");
        try {
          if(port===8305)return bdb.query("SELECT account_id AS id FROM session_metadata WHERE session_id=?").get(boundMgr)?.id??null;
          return bdb.query("SELECT account AS id FROM managed_session_accounts WHERE provider='claude' AND session=?").get(boundMgr)?.id??null;
        } finally {bdb.close();}
      };
      assert.equal(boundAccount(),acc1,"manager chat bound to acc1");
      assert.equal((await acctApi("PATCH","/"+acc1,{status:"disabled"}))[0],200);
      assert.equal((await acctApi("PATCH","/"+acc2,{status:"disabled"}))[0],200);
      const checkerCount=async()=>(await (await fetch("http://127.0.0.1:8295")).json()).rulesChecks;
      const runBoundTurn=async(prompt,allowError=false)=>{
        const wsChat=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/managed/chat/"+boundMgr+"?providerId=claude&token="+encodeURIComponent(token));
        await new Promise((resolve,reject)=>{
          const timer=setTimeout(()=>reject(new Error("bound manager turn timeout on "+port+" for "+prompt)),15000);
          let sent=false;
          wsChat.onerror=e=>{clearTimeout(timer);reject(e);};
          wsChat.onmessage=e=>{
            const f=JSON.parse(e.data);
            if(f.type==="session_state" && !sent){sent=true;wsChat.send(JSON.stringify({type:"message",content:prompt,clientMessageId:crypto.randomUUID()}));}
            else if(sent && (f.type==="done" || (allowError && f.type==="error"))){clearTimeout(timer);resolve();}
          };
        });
        wsChat.close();
      };
      const beforeChecks=await checkerCount();
      const pureRestriction=loosened+"\n- Always run tests before releasing.\n";
      writeFileSync(folder+"/.ppm/manager.md",pureRestriction);
      await runBoundTurn("Check disabled accounts",true);
      assert.equal(await checkerCount(),beforeChecks,"checker must not launch when no managed Claude account is eligible");
      assert.equal(readFileSync(folder+"/.ppm/manager.md","utf8"),loosened,"disk rules restored when check cannot run");
      const rulesAfterDisabled=(await request("GET","managers/managed/rules")).data.rules;
      assert.equal(rulesAfterDisabled.accepted,loosened,"stored rules unchanged");
      transcript.pop();
      const openDisabled=(await request("GET","cards/open?project=managed")).data.cards.filter(c=>c.kind==="rules_change");
      assert.equal(openDisabled.length,1);
      assert.equal(openDisabled[0].payload.rulesReason,"check_failed");
      assert.equal(openDisabled[0].body,"The check could not run (no Claude account could run it), so the change waits for you.");
      assert.equal(openDisabled[0].payload.rulesComplete,true);
      assert.deepEqual(openDisabled[0].payload.changes,[{op:"add",line:"- Always run tests before releasing."}]);
      transcript.pop();
      const acctListDisabled=(await acctApi("GET",""))[1].data;
      assert.equal(acctListDisabled.find(a=>a.id===acc1).totalRequests,0);
      assert.equal(acctListDisabled.find(a=>a.id===acc2).totalRequests,0);
      transcript.push(["disabled-accounts-check",openDisabled[0].payload.rulesReason,openDisabled[0].body,openDisabled[0].payload.changes]);
      assert.equal((await request("POST","managers/managed/rules/decision",{action:"revert",hash:openDisabled[0].payload.rulesHash})).ok,true);
      transcript.pop();

      // (b) Re-enable both fake accounts, advance round-robin past acc1 so one-shot picks acc2, and confirm chat stays bound to acc1.
      assert.equal((await acctApi("PATCH","/"+acc1,{status:"active"}))[0],200);
      assert.equal((await acctApi("PATCH","/"+acc2,{status:"active"}))[0],200);
      const [pickStatus,picked]=await acctApi("POST","/pick",{});
      assert.equal(pickStatus,200);
      assert.equal(picked.data.id,acc1,"round-robin advances past acc1");
      const beforeEligibleChecks=await checkerCount();
      writeFileSync(folder+"/.ppm/manager.md",loosened+"\n- Require a clean build before merging.\n");
      await runBoundTurn("Check eligible account one-shot",false);
      assert.equal(await checkerCount(),beforeEligibleChecks+1,"checker launched once on eligible account");
      assert.equal(boundAccount(),acc1,"one-shot rules check must not change manager chat account binding");
      const acctListEligible=(await acctApi("GET",""))[1].data;
      assert.ok(acctListEligible.find(a=>a.id===acc2).totalRequests>=1,"one-shot check used eligible router pick acc2");
      const openEligible=(await request("GET","cards/open?project=managed")).data.cards.filter(c=>c.kind==="rules_change");
      assert.equal(openEligible.length,1);
      assert.equal(openEligible[0].payload.rulesReason,"check_failed");
      assert.equal(openEligible[0].body,"The check could not run, so the change waits for you.");
      transcript.pop();
      transcript.push(["eligible-account-check",openEligible[0].payload.rulesReason,openEligible[0].body,boundAccount()===acc1]);
      assert.equal((await request("POST","managers/managed/rules/decision",{action:"revert",hash:openEligible[0].payload.rulesHash})).ok,true);
      transcript.pop();
      assert.equal((await acctApi("DELETE","/"+acc1))[0],200);
      assert.equal((await acctApi("DELETE","/"+acc2))[0],200);
    }

    // 6. Virtual project __assistant__: create/list/resume/migrate/delete, main-session adoption &
    // replacement (Telegram follow), Org reporting lines, ordinary-project & provider config isolation.
    {
      const apiRaw=async(method,path,body)=>{
        const res=await fetch(base+path,{method,headers:{...headers,"Content-Type":"application/json"},body:body===undefined?undefined:JSON.stringify(body)});
        const text=await res.text();
        try{return [res.status,JSON.parse(text)];}catch{throw new Error("Non-JSON "+res.status+" for "+method+" "+path+" on "+port+": "+text.slice(0,200));}
      };
      // (a) Creation & project-name reservation checks.
      for(const [label,path,body] of [
        ["assistant false in virtual","project/__assistant__/chat/sessions",{providerId:"claude",assistant:false}],
        ["assistant true in ordinary","project/managed/chat/sessions",{providerId:"claude",assistant:true}],
        ["design in virtual","project/__assistant__/chat/sessions",{providerId:"claude",designSlug:"home"}],
        ["mock in virtual","project/__assistant__/chat/sessions",{providerId:"mock"}],
        ["register reserved name","projects",{name:"__assistant__",path:folder}],
        ["rename to reserved name","projects/managed",{name:"__assistant__"}],
      ]){
        const [st,res]=await apiRaw(label.startsWith("rename")?"PATCH":"POST",path,body);
        assert.equal(st,400,label+": "+JSON.stringify(res));
        transcript.push(["virtual-guard",label,st,res.error]);
      }

      // (b) Non-chat routes on __assistant__ must 404 identically to an unknown project; chat routes work.
      for(const sub of ["files/tree","files/list","git/status","tags","workspace","designs","specs","specs/by-session/"+first.id,"git/repos"]){
        const [st,res]=await apiRaw("GET","project/__assistant__/"+sub);
        assert.equal(st,404,sub+": "+JSON.stringify(res));
        transcript.push(["virtual-404",sub.startsWith("specs/by-session/")?"specs/by-session/<id>":sub,st,res.error]);
      }
      const [provSt,provRes]=await apiRaw("GET","project/__assistant__/chat/providers");
      assert.equal(provSt,200);
      assert.ok(provRes.data.some(p=>p.id==="claude" && p.supportsAssistantSessions===true));
      assert.ok(provRes.data.some(p=>p.id==="codex" && p.supportsAssistantSessions===true));
      const [prepSt,prepRes]=await apiRaw("POST","project/__assistant__/chat/prepare",{skipPick:true});
      assert.equal(prepSt,200);
      assert.deepEqual(prepRes.data.tags,{tags:[],counts:{},defaultTagId:null});
      transcript.push(["virtual-chat-meta",provSt,prepSt,prepRes.data.tags]);

      // (c) Provider configuration isolation: ordinary ai.providers.codex vs assistant.providers.codex.
      const aiCur=(await apiRaw("GET","settings/ai"))[1].data;
      assert.equal((await apiRaw("PUT","settings/ai",{
        ...aiCur,
        providers:{
          ...aiCur.providers,
          codex:{type:"cli",cli_command:"codex",permission_mode:"bypassPermissions",model:"ordinary-codex-model",effort:"low"},
        },
      }))[0],200);
      const asstCur=(await request("GET","settings")).data.settings;
      transcript.pop();
      assert.equal((await apiRaw("PUT","assistant/settings",{
        ...asstCur,
        mcp_servers:[],
        providers:{
          claude:{model:"claude-opus-5-5",effort:"high"},
          codex:{model:"assistant-codex-model",effort:"high"},
        },
      }))[0],200);

      // (d) Create Claude & Codex Assistant sessions; unstarted ones do not appear in list.
      const aClaude1=await makeAssistant("claude");
      const aClaude2=await makeAssistant("claude");
      const aCodex=await makeAssistant("codex");
      const listBeforeCodex=(await apiRaw("GET","project/__assistant__/chat/sessions?providerId=codex"))[1].data.sessions;
      assert.ok(!listBeforeCodex.some(s=>s.id===aCodex.id));

      // Run Claude turn + resume on a second WS connection.
      const runWs=async(proj,sid,prov,payload)=>{
        const sock=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/"+proj+"/chat/"+sid+"?providerId="+prov+"&token="+encodeURIComponent(token));
        let migrated=null;
        const errors=[];
        await new Promise((resolve,reject)=>{
          const timer=setTimeout(()=>reject(new Error("ws timeout "+proj+"/"+sid+" on "+port)),15000);
          let sent=false;
          sock.onerror=e=>{clearTimeout(timer);reject(e);};
          sock.onmessage=e=>{
            const f=JSON.parse(e.data);
            if(f.type==="session_migrated")migrated=f.newSessionId;
            if(f.type==="error")errors.push(f.message);
            if(f.type==="session_state" && !sent){
              sent=true;
              sock.send(JSON.stringify({type:"message",clientMessageId:crypto.randomUUID(),...payload}));
            }else if(sent && f.type==="done"){clearTimeout(timer);resolve();}
          };
        }).finally(()=>sock.close());
        assert.deepEqual(errors,[],"ws turn errors on "+port+" "+proj+"/"+sid);
        return migrated;
      };
      await runWs("__assistant__",aClaude1.id,"claude",{content:"Hello Assistant Claude"});
      assert.equal((await apiRaw("PATCH","project/__assistant__/chat/sessions/"+aClaude1.id,{title:"Claude Assistant Desk"}))[0],200);
      const claudeList1=(await apiRaw("GET","project/__assistant__/chat/sessions?providerId=claude"))[1].data.sessions;
      const claudeMsgs1=(await apiRaw("GET","project/__assistant__/chat/sessions/"+aClaude1.id+"/messages?providerId=claude"))[1].data.messages;
      assert.ok(claudeList1.some(s=>s.id===aClaude1.id && s.title==="Claude Assistant Desk"),"started Claude Assistant session listed on "+port+" id="+aClaude1.id+" list="+JSON.stringify(claudeList1)+" debug="+JSON.stringify((await apiRaw("GET","project/__assistant__/chat/sessions/"+aClaude1.id+"/debug"))[1]));
      assert.ok(!claudeList1.some(s=>s.id===aClaude2.id),"unstarted Claude Assistant session not listed");
      assert.ok(claudeMsgs1.length>=2);
      await runWs("__assistant__",aClaude1.id,"claude",{content:"Resume Assistant Claude"});
      const claudeMsgs2=(await apiRaw("GET","project/__assistant__/chat/sessions/"+aClaude1.id+"/messages?providerId=claude"))[1].data.messages;
      assert.ok(claudeMsgs2.length>claudeMsgs1.length,"resumed Claude Assistant session appended turn");
      assert.equal((await apiRaw("PUT","project/__assistant__/chat/sessions/"+aClaude1.id+"/pin"))[0],200);
      assert.equal((await apiRaw("GET","project/__assistant__/chat/sessions?providerId=claude"))[1].data.sessions.find(s=>s.id===aClaude1.id).pinned,true);
      assert.equal((await apiRaw("DELETE","project/__assistant__/chat/sessions/"+aClaude1.id+"/pin"))[0],200);
      transcript.push(["virtual-claude-lifecycle",claudeMsgs2.length>claudeMsgs1.length]);

      // Run Codex turn -> migration -> provider config isolation check -> list -> messages -> resume -> rename.
      const migratedId=await runWs("__assistant__",aCodex.id,"codex",{content:"assistant lifecycle fixture",permissionMode:"bypassPermissions"});
      assert.ok(migratedId && migratedId!==aCodex.id,"Codex Assistant session migrated");
      const codexStart=JSON.parse(readFileSync(home+"/assistant/ppm/assistant-codex-start.json","utf8"));
      assert.equal(codexStart.sandbox,"read-only");
      assert.equal(codexStart.approvalPolicy,"untrusted");
      assert.equal(codexStart.model,"assistant-codex-model");
      assert.equal(codexStart.effort,"high");
      assert.ok(codexStart.mcpServers.includes("mcp_servers.ppm_assistant"));
      assert.ok(codexStart.mcpServers.includes("mcp_servers.ppm_sessions"));
      for(const forbidden of ["mcp_servers.ppm_specs","mcp_servers.ppm_db","mcp_servers.ppm_design","mcp_servers.ppm_tabs"]){
        assert.ok(!codexStart.mcpServers.includes(forbidden),forbidden);
      }
      transcript.push(["virtual-codex-isolation",codexStart.sandbox,codexStart.approvalPolicy,codexStart.model,codexStart.effort]);
      const codexList=(await apiRaw("GET","project/__assistant__/chat/sessions?providerId=codex"))[1].data.sessions;
      assert.ok(codexList.some(s=>s.id===migratedId),"migrated Codex Assistant session listed");
      const allVirtual=(await apiRaw("GET","project/__assistant__/chat/sessions"))[1].data.sessions;
      assert.ok(allVirtual.some(s=>s.id===aClaude1.id) && allVirtual.some(s=>s.id===migratedId),"unfiltered list includes both Claude and Codex");
      const codexMsgs1=(await apiRaw("GET","project/__assistant__/chat/sessions/"+migratedId+"/messages?providerId=codex"))[1].data.messages;
      assert.deepEqual(codexMsgs1.map(m=>m.content),["assistant lifecycle fixture","assistant codex ok"]);
      await runWs("__assistant__",migratedId,"codex",{content:"assistant resume fixture"});
      assert.equal(readFileSync(home+"/assistant/ppm/resumed-turn-thread","utf8"),migratedId);
      if(file==="ppm-rs.db")assert.equal(readFileSync(home+"/assistant/ppm/resumed-thread","utf8"),migratedId);
      const codexMsgs2=(await apiRaw("GET","project/__assistant__/chat/sessions/"+migratedId+"/messages?providerId=codex"))[1].data.messages;
      assert.deepEqual(codexMsgs2.map(m=>m.content),["assistant lifecycle fixture","assistant codex ok","assistant resume fixture","assistant codex resumed"]);
      assert.equal((await apiRaw("PATCH","project/__assistant__/chat/sessions/"+migratedId,{title:"Renamed Codex Desk"}))[0],200);
      assert.equal((await apiRaw("GET","project/__assistant__/chat/sessions?providerId=codex"))[1].data.sessions.find(s=>s.id===migratedId).title,"Renamed Codex Desk");
      const [mainCodexSt,mainCodexRes]=await apiRaw("PUT","assistant/main-session",{sessionId:migratedId});
      assert.equal(mainCodexSt,400);
      assert.equal(mainCodexRes.error,"The main session runs on Claude for now");
      transcript.push(["virtual-codex-migrated",codexMsgs2.length,mainCodexRes.error]);

      // (e) Main-session adoption, replacement (Telegram follow vs one-off stay), and Org reporting lines.
      assert.equal((await apiRaw("GET","assistant/main-session"))[1].data.main.sessionId,aClaude1.id);
      const tgDb=new Database(home+"/"+file);
      tgDb.query("INSERT OR REPLACE INTO clawbot_paired_chats(telegram_chat_id,telegram_user_id,display_name,status,created_at,approved_at) VALUES('10001','10001','Follow','approved',1000,1000),('10002','10002','OneOff','approved',1001,1001)").run();
      tgDb.close();
      assert.equal((await apiRaw("POST","assistant/telegram/bind",{chatId:"10001",sessionId:aClaude1.id}))[0],200);
      assert.equal((await apiRaw("POST","assistant/telegram/bind",{chatId:"10002",sessionId:migratedId}))[0],200);
      const gws=new WebSocket("ws://127.0.0.1:"+port+"/ws/global?token="+encodeURIComponent(token));
      await new Promise((resolve,reject)=>{gws.onopen=resolve;gws.onerror=reject;});
      const gevents=[];
      gws.onmessage=e=>gevents.push(JSON.parse(e.data));
      assert.equal((await apiRaw("PUT","assistant/main-session",{sessionId:aClaude2.id}))[0],200);
      for(let i=0;i<100 && !(gevents.some(e=>e.type==="assistant:main_session_changed" && e.sessionId===aClaude2.id) && gevents.some(e=>e.type==="assistant:telegram_binding_changed" && e.chatId==="10001" && e.sessionId===aClaude2.id));i++)await Bun.sleep(10);
      gws.close();
      const tgChats=(await apiRaw("GET","assistant/telegram"))[1].data.chats;
      assert.equal(tgChats.find(b=>b.chatId==="10001").sessionId,aClaude2.id,"main-bound Telegram chat followed replacement");
      assert.equal(tgChats.find(b=>b.chatId==="10002").sessionId,migratedId,"one-off Telegram chat stayed on Codex session");
      transcript.push(["main-replace-telegram-follow",true,true]);

      // Org reporting lines: Assistant -> Manager -> Org member + reports layer.
      assert.equal((await apiRaw("PUT","org/settings",{enabled:true}))[0],200);
      const orgWorker=(await post("project/managed/chat/sessions",{providerId:"claude",title:"Org Worker"})).id;
      assert.equal((await apiRaw("POST","org/members",{project:"managed",sessionId:orgWorker,title:"Worker",providerId:"claude"}))[0],201);
      const orgChart1=(await apiRaw("GET","org"))[1].data;
      assert.equal(orgChart1.assistant.sessionId,aClaude2.id);
      const managedOrg=orgChart1.projects.find(p=>p.name==="managed");
      assert.ok(managedOrg.manager && managedOrg.members.some(m=>m.sessionId===orgWorker && m.reportsTo?.kind==="manager" && m.reportsTo?.sessionId===managedOrg.manager.sessionId));
      assert.equal((await apiRaw("PUT","org/rules/layer",{kind:"reports",id:aClaude2.id,text:"- Report status concisely."}))[0],200);
      const merged1=(await apiRaw("GET","org/rules/merged?session="+managedOrg.manager.sessionId))[1].data.view;
      assert.ok(merged1.text.includes("Report status concisely.") && merged1.layers.some(l=>l.scope?.kind==="reports" && l.scope?.id===aClaude2.id));
      assert.equal((await apiRaw("PUT","assistant/main-session",{sessionId:aClaude1.id}))[0],200);
      assert.equal((await apiRaw("GET","org"))[1].data.assistant.sessionId,aClaude1.id);
      const tgChatsAfter=(await apiRaw("GET","assistant/telegram"))[1].data.chats;
      assert.equal(tgChatsAfter.find(b=>b.chatId==="10001").sessionId,aClaude1.id);
      transcript.push(["org-reporting-lines",true,true]);

      // (f) Cross-project rename, delete & WS isolation, then clean deletion of migrated Codex & main Claude Assistant sessions.
      assert.equal((await apiRaw("PATCH","project/managed/chat/sessions/"+aClaude1.id,{title:"Stolen title"}))[0],500);
      assert.equal((await apiRaw("DELETE","project/managed/chat/sessions/"+aClaude1.id))[0],404);
      assert.equal((await apiRaw("DELETE","project/__assistant__/chat/sessions/"+createdManager.sessionId))[0],404);
      const expectWsReject=async(proj,sid)=>new Promise((resolve,reject)=>{
        const bad=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/"+proj+"/chat/"+sid+"?providerId=claude&token="+encodeURIComponent(token));
        const timer=setTimeout(()=>{bad.close();reject(new Error("expected ws reject for "+proj+"/"+sid));},5000);
        bad.onerror=()=>{clearTimeout(timer);resolve("rejected");};
        bad.onclose=()=>{clearTimeout(timer);resolve("closed");};
        bad.onmessage=e=>{
          const f=JSON.parse(e.data);
          if(f.type==="session_state"){clearTimeout(timer);bad.close();reject(new Error("cross-project ws unexpectedly connected: "+proj+"/"+sid));}
        };
      });
      await expectWsReject("managed",aClaude1.id);
      await expectWsReject("__assistant__",createdManager.sessionId);

      assert.deepEqual(await apiRaw("DELETE","project/__assistant__/chat/sessions/"+migratedId+"?providerId=codex"),[200,{ok:true,data:{deleted:migratedId}}]);
      const [afterDelCodexSt,afterDelCodexRes]=await apiRaw("PUT","assistant/main-session",{sessionId:migratedId});
      assert.equal(afterDelCodexSt,400);
      assert.equal(afterDelCodexRes.error,"Not a PPM Assistant session");

      assert.deepEqual(await apiRaw("DELETE","project/__assistant__/chat/sessions/"+aClaude1.id+"?providerId=claude"),[200,{ok:true,data:{deleted:aClaude1.id}}]);
      assert.equal((await apiRaw("GET","assistant/main-session"))[1].data.main,null);
      assert.ok(!(await apiRaw("GET","project/__assistant__/chat/sessions?providerId=claude"))[1].data.sessions.some(s=>s.id===aClaude1.id));
      transcript.push(["virtual-delete-and-cross-isolation",afterDelCodexRes.error,true]);
    }
  }
  if(reference)assert.deepEqual(transcript,reference);
  else reference=transcript;
  console.log("PASS Assistant",port,transcript.length,"steps");
}
