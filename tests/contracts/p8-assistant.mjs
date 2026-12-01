import assert from "node:assert/strict";
import { mkdirSync, readFileSync } from "node:fs";
import { Database } from "bun:sqlite";

let reference;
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
    transcript.push([method,path,res.status,JSON.parse(JSON.stringify(value,(k,v)=>["createdAt","updatedAt","approvedAt"].includes(k)&&v!=null?"<time>":v))]);
    return value;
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
  assert.deepEqual((await request("GET","waiting")).data,{total:0,byProject:{}});
  const seed=new Database(home+"/"+file);
  let cardNumber=0;
  const insert=seed.query("INSERT INTO assistant_cards(id,kind,status,title,payload_json,created_at,updated_at) VALUES(?,?,?,'Fixture',?,1,1)");
  for(const [kind,status,projectName] of [["approval","open","alpha"],["question","open","alpha"],["urgent","open","beta"],["budget","open",null],["done","open","beta"],["approval","answered","alpha"]]){
    const id="00000000-0000-4000-8000-"+String(++cardNumber).padStart(12,"0");
    insert.run(id,kind,status,JSON.stringify({projectName}));
  }
  seed.close();
  assert.deepEqual((await request("GET","waiting")).data,{total:4,byProject:{alpha:2,beta:1}});
  assert.equal((await request("GET","cards/open")).data.cards.length,4);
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
  if(reference)assert.deepEqual(transcript,reference);
  else reference=transcript;
  console.log("PASS Assistant",port,transcript.length,"steps");
}
