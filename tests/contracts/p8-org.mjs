import assert from "node:assert/strict";
import { mkdirSync, readFileSync } from "node:fs";
import { Database } from "bun:sqlite";

let reference;
for(const [port,home,file,sql] of [
  [8305,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
  [8303,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
]){
  assert.ok(home.startsWith("/scratch/"));
  const db=new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(sql).get(); db.close();
  const path="/scratch/org-"+port;
  const managedPath="/scratch/org-managed-"+port;
  mkdirSync(path);
  mkdirSync(managedPath);
  const steps=[];
  const ids=new Map();
  function norm(v){if(typeof v==="string" && /^[0-9a-f-]{36}$/.test(v)){if(!ids.has(v))ids.set(v,"id"+ids.size);return ids.get(v);}return v;}
  const api=async (method,route,body,extraHeaders={})=>{
    const response=await fetch("http://127.0.0.1:"+port+"/api/"+route,{method,headers:{Authorization:"Bearer "+token,"Content-Type":"application/json",...extraHeaders},body:body===undefined?undefined:JSON.stringify(body)});
    const result=await response.json();
    assert.ok(response.status<500,JSON.stringify({port,method,route,result}));
    const normalized=JSON.parse(JSON.stringify(result,(k,v)=>["at","createdAt","updatedAt","archivedAt"].includes(k) && v!==null ? "<"+k+">" : k==="childCounts"?Object.fromEntries(Object.entries(v).map(([id,n])=>[norm(id),n])):v===path?"<project>":v===managedPath?"<managed-project>":norm(v)));
    steps.push([method,route.replace(/[0-9a-f-]{36}/g,"<id>"),response.status,normalized]);
    return [response.status,result.data];
  };
  assert.equal((await api("POST","projects",{name:"org-fixture",path}))[0],201);
  assert.equal((await api("POST","projects",{name:"org-managed",path:managedPath}))[0],201);
  const preMgr=(await api("POST","project/org-managed/chat/sessions",{title:"Pre-org manager",providerId:"claude"}))[1].id;
  assert.equal((await api("PUT","assistant/managers/org-managed",{sessionId:preMgr}))[0],200);
  steps.length=0;
  const base={project:"org-fixture",name:" R&D  Team "};
  assert.equal((await api("GET","org"))[1].enabled,false);
  assert.equal((await api("POST","org/departments",base))[0],409);
  assert.equal((await api("PUT","org/settings",{enabled:"on"}))[0],400);
  const history="org/rules/history";
  assert.equal((await api("GET",history+"?kind=global&id=*"))[0],409);
  await api("PUT","org/settings",{enabled:true});
  // A project with a manager but no team gets no rules_manager_only note on turn-on (TS 8a8ce197).
  await api("PUT","org/settings",{enabled:false});
  await api("PUT","org/settings",{enabled:true});
  const projectNotes=async (key,want)=>{
    // TS files the note from an import the switch does not wait for: give it a moment.
    let list=[];
    for(let i=0;i<40;i++){
      const cardsDb=new Database(home+"/"+file,{readonly:true});
      list=cardsDb.query("SELECT title,body,payload_json FROM assistant_cards WHERE kind='rules_note' AND project_key=? ORDER BY created_at,rowid").all(key)
        .map(({title,body,payload_json})=>({title,body,payload:JSON.parse(payload_json)}))
        .filter(n=>n.title.startsWith("Project rules of "));
      cardsDb.close();
      if(list.length>=want)break;
      await new Promise(r=>setTimeout(r,50));
    }
    return list;
  };
  {
    const teamNotes=await projectNotes(managedPath,0);
    assert.equal(teamNotes.length,0,JSON.stringify({port,teamNotes}));
    steps.push(["turn-on, no team: no rules_manager_only",teamNotes]);
  }
  // Remove org-managed manager so later org? checks stay scoped cleanly to org-fixture.
  assert.equal((await api("DELETE","assistant/managers/org-managed"))[0],200);
  for (const query of ["","?kind=global","?kind=global&id=no","?kind=self&id=missing","?kind=dept&id=missing","?kind=reports&id=missing"]) await api("GET",history+query);
  const scratch=new Database(home+"/"+file);
  function seedCard(db,hash){
    db.query("INSERT INTO assistant_cards(id,kind,status,title,payload_json,created_at,updated_at) VALUES(?,'rules_change','open','Check rules',?,1,1)").run(hash,JSON.stringify({rulesHash:hash,rulesScope:{kind:"global",id:"*"}}));
  }
  function checkCard(hash,note){
    const reader=new Database(home+"/"+file,{readonly:true});
    try {
      assert.deepEqual(reader.query("SELECT status,json_extract(answer_json,'$.by') AS actor,json_extract(answer_json,'$.note') AS note FROM assistant_cards WHERE id=?").get(hash),{status:"answered",actor:"user",note});
    } finally {reader.close();}
  }
  for (const text of ["older","newer"]) scratch.query("INSERT INTO org_rules_history(scope_kind,scope_id,text,change,actor,at) VALUES('global','*',?,'user_edit','user',10)").run(text);
  scratch.query("INSERT INTO org_rules(scope_kind,scope_id,approved,accepted,proposed,pending_hash,updated_at) VALUES('global','*',?,?,?,?,10)").run("# Purpose\nCheck input","Check input\nRecord it","Record it\nAsk first","held-global");
  scratch.close();
  const ruleDetail=(await api("GET","org/rules/layer?kind=global&id=*"))[1].detail;
  assert.deepEqual(ruleDetail.layer.held.added,["Ask first"]);
  assert.deepEqual(ruleDetail.layer.held.removed,["Check input"]);
  assert.deepEqual(ruleDetail.layer.added,["Record it"]);
  assert.deepEqual(ruleDetail.receivers,{agents:0,childChats:0,names:[]});
  for(const query of ["","?project=missing","?session=missing"]) await api("GET","org/rules/merged"+query);
  const merged=(await api("GET","org/rules/merged?project=org-fixture"))[1].view;
  assert.equal(merged.lines,2);assert.equal(merged.bytes,Buffer.byteLength(merged.text));
  assert.deepEqual((await api("GET",history+"?kind=global&id=*"))[1].history.map(h=>h.text),["newer","older"]);
  const scope={kind:"global",id:"*"};
  const decision="org/rules/layer/decision";
  assert.equal((await api("POST",decision,{...scope,action:"approve",hash:"stale"}))[0],409);
  const approved=(await api("POST",decision,{...scope,action:"approve",hash:"held-global"}))[1].layer;
  assert.equal(approved.accepted,"Record it\nAsk first");
  assert.equal(approved.held,null);
  const saved=(await api("PUT","org/rules/layer",{...scope,text:"Verify changes"}))[1].layer;
  assert.equal(saved.lastChange.change,"user_edit");
  assert.equal(saved.accepted,"Verify changes");
  assert.equal((await api("PUT","org/rules/layer",{...scope,text:"x".repeat(4097)}))[0],400);
  const heldDb=new Database(home+"/"+file);
  heldDb.query("UPDATE org_rules SET proposed='Later',pending_hash='second' WHERE scope_kind='global'").run();
  heldDb.close();
  const kept=(await api("POST",decision,{...scope,action:"revert",hash:"second"}))[1].layer;
  assert.equal(kept.accepted,saved.accepted);
  assert.equal(kept.lastChange.change,"declined");
  const [status,{department}]=await api("POST","org/departments",base);
  assert.equal(status,201);assert.equal(department.name,"R&D Team");
  const route="org/departments/"+department.id;
  await api("POST","org/departments",{...base,name:"r&d team"});
  await api("PATCH",route,{name:"Research"});
  await api("PATCH",route,{headSessionId:"other"});
  assert.equal((await api("GET","org?project=org-fixture"))[1].projects[0].departments[0].name,"Research");
  await api("GET","org?project=missing");
  await api("DELETE",route);
  await api("DELETE",route);
  assert.deepEqual((await api("GET","org"))[1].projects,[]);
  const [agentStatus,created]=await api("POST","org/agents",{project:"org-fixture",title:"Lead",providerId:"claude"});
  assert.equal(agentStatus,201,JSON.stringify(created));
  const lead=created.sessionId;
  const chat=await api("POST","project/org-fixture/chat/sessions",{title:"Existing",providerId:"claude"});
  steps.pop();
  const child=chat[1].id;
  const member=(id)=>"org/members/"+id;
  const add={project:"org-fixture",sessionId:child,title:" Reviewer ",icon:"search",superiorSessionId:lead};
  assert.equal((await api("POST","org/members",add))[0],201);
  assert.equal((await api("POST","org/members",add))[0],409);
  assert.equal((await api("PATCH",member(lead),{superiorSessionId:child}))[0],400);
  const detail=(await api("GET","org"))[1].projects[0];
  assert.equal(detail.members[0].chatTitle,"Lead");
  assert.equal(detail.members[1].reportsTo.sessionId,lead);
  const worker=(await api("POST","project/org-fixture/chat/sessions",{title:"Worker",providerId:"claude"}))[1].id;
  steps.pop();
  const fixture=new Database(home+"/"+file);
  if(port===8305)fixture.query("INSERT INTO session_metadata(session_id,spawned_by,spawn_depth) VALUES(?,?,1) ON CONFLICT(session_id) DO UPDATE SET spawned_by=excluded.spawned_by,spawn_depth=1").run(worker,lead);
  else fixture.query("INSERT INTO chat_spawns(child,parent) VALUES(?,?)").run(worker,lead);
  fixture.close();
  const tree=(await api("GET","org"))[1].projects[0];
  assert.equal(tree.childCounts[lead],1);
  assert.equal(tree.children[0].sessionId,worker);
  assert.equal(tree.children[0].parentSessionId,lead);
  const dep=(await api("POST","org/departments",{...base,headSessionId:lead}))[1].department;
  await api("PATCH",member(child),{departmentId:dep.id});
  const inherited=(await api("GET","org/rules/merged?session="+child))[1].view;
  // The project layer is the manager's own rules: an agent never receives it (TS 4df13f59).
  assert.deepEqual(inherited.layers.map(l=>l.scope.kind),["global","dept","reports","self"]);
  const workerView=(await api("GET","org/rules/merged?session="+worker))[1].view;
  assert.equal(workerView.subject.kind,"child");
  const leadReports=(await api("GET","org/rules/layer?kind=reports&id="+lead))[1].detail;
  assert.deepEqual(leadReports.receivers,{agents:1,childChats:1,names:["Reviewer"]});
  // An agent's reports layer holds 4 KB; only a manager's holds 16 KB (TS 73f8cdd5).
  assert.equal(leadReports.layer.maxBytes,4096);
  assert.equal((await api("PUT","org/rules/layer",{kind:"reports",id:lead,text:"x".repeat(6000)}))[0],400);
  await api("POST",member(lead)+"/archive",{});
  assert.equal((await api("GET","org"))[1].projects[0].departments[0].headSessionId,null);
  await api("POST",member(lead)+"/restore",{});
  await api("DELETE",member(lead));
  await api("DELETE","org/departments/"+dep.id);
  assert.equal((await api("GET","org"))[1].projects[0].members[0].departmentId,null);
  await api("DELETE",member(child));
  assert.equal((await api("PUT","assistant/managers/org-fixture",{sessionId:lead}))[0],200);
  const [managedStatus,managedResult]=await api("PUT","org/rules/layer",{kind:"project",id:path,text:"Review the release."});
  assert.equal(managedStatus,200,JSON.stringify({port,last:steps.at(-1)}));
  const managedLayer=managedResult.layer;
  assert.equal(managedLayer.accepted,"Review the release.");
  assert.equal(readFileSync(path+"/.ppm/manager.md","utf8"),managedLayer.accepted);
  assert.ok(readFileSync(path+"/.ppm/.gitignore","utf8").includes("/manager.md"));
  // The manager's rules reach the manager chat, never a chat it started (ppm/8).
  const managerView=(await api("GET","org/rules/merged?session="+lead))[1].view;
  assert.ok(managerView.layers.some(l=>l.scope.kind==="project"));
  assert.ok(managerView.text.includes("Review the release."));
  const managerChild=(await api("GET","org/rules/merged?session="+worker))[1].view;
  assert.equal(managerChild.subject.kind,"child");
  assert.deepEqual(managerChild.layers.map(l=>l.scope.kind),["global","reports"]);
  assert.ok(!managerChild.text.includes("Review the release."));
  // The manager's reports layer holds 16 KB, like the project layer (TS 73f8cdd5).
  const big=(await api("PUT","org/rules/layer",{kind:"reports",id:lead,text:"x".repeat(6000)}));
  assert.equal(big[0],200,JSON.stringify({port,last:steps.at(-1)}));
  assert.equal(big[1].layer.maxBytes,16384);
  assert.equal((await api("PUT","org/rules/layer",{kind:"reports",id:lead,text:"x".repeat(16385)}))[0],400);
  assert.equal((await api("PUT","org/rules/layer",{kind:"reports",id:lead,text:""}))[0],200);
  // Now the project has a team (a child chat of the manager): turning the chart on says, once, that
  // its rules reach only the manager chat (TS 8a8ce197).
  for(let round=0;round<2;round++){
    await api("PUT","org/settings",{enabled:false});
    await api("PUT","org/settings",{enabled:true});
  }
  {
    const onlyNotes=await projectNotes(path,1);
    assert.equal(onlyNotes.length,1,JSON.stringify({port,onlyNotes}));
    assert.equal(onlyNotes[0].title,"Project rules of org-fixture (1 line) now reach only its manager chat");
    assert.ok(onlyNotes[0].body.startsWith("0 agents and 1 child chat no longer receive them"),onlyNotes[0].body);
    assert.deepEqual(onlyNotes[0].payload.openRules,{project:"org-fixture"});
    steps.push(["rules_manager_only",onlyNotes]);
  }
  for(const [action,note] of [["approve","Change approved"],["revert","Change reverted"]]){
    const hash="card-"+action;
    const seeds=new Database(home+"/"+file);
    seeds.query("UPDATE org_rules SET proposed='Review release',pending_hash=? WHERE scope_kind='global'").run(hash);
    seedCard(seeds,hash);
    seeds.close();
    assert.equal((await api("POST",decision,{...scope,action,hash}))[0],200);
    checkCard(hash,note);
  }
  // Base-bound proposal hash (b:<sha256>): stale base refuses approve with 409, fresh base approves with same-origin (no foreign card), and user edit withdraws open card.
  {
    const sameOrigin={"sec-fetch-site":"same-origin"};
    const bHash=(b,p)=>"b:"+new Bun.CryptoHasher("sha256").update(`global/*\0${b}\0${p}`).digest("hex");
    const staleHash=bHash("Outdated base","Fresh text");
    const sdb=new Database(home+"/"+file);
    sdb.query("UPDATE org_rules SET proposed='Fresh text',pending_hash=? WHERE scope_kind='global'").run(staleHash);
    sdb.close();
    assert.equal((await api("POST",decision,{...scope,action:"approve",hash:staleHash},sameOrigin))[0],409);
    assert.equal((await api("POST",decision,{...scope,action:"revert",hash:staleHash},sameOrigin))[0],200);

    const curAccepted=(await api("GET","org/rules/layer?kind=global&id=*"))[1].detail.layer.accepted;
    const goodHash=bHash(curAccepted,"Approved via same-origin");
    const gdb=new Database(home+"/"+file);
    gdb.query("UPDATE org_rules SET proposed='Approved via same-origin',pending_hash=? WHERE scope_kind='global'").run(goodHash);
    seedCard(gdb,goodHash);
    gdb.close();
    assert.equal((await api("POST",decision,{...scope,action:"approve",hash:goodHash},sameOrigin))[0],200);
    checkCard(goodHash,"Change approved");

    const withdrawHash="card-withdraw-on-edit";
    const wdb=new Database(home+"/"+file);
    wdb.query("UPDATE org_rules SET proposed='Superseded proposal',pending_hash=? WHERE scope_kind='global'").run(withdrawHash);
    seedCard(wdb,withdrawHash);
    wdb.close();
    assert.equal((await api("PUT","org/rules/layer",{...scope,text:"Edited directly"},sameOrigin))[0],200);
    const reader=new Database(home+"/"+file,{readonly:true});
    try {
      assert.deepEqual(
        reader.query("SELECT status,json_extract(answer_json,'$.by') AS actor,json_extract(answer_json,'$.note') AS note FROM assistant_cards WHERE id=?").get(withdrawHash),
        {status:"resolved",actor:"ppm",note:"The rules were edited, so there is nothing left to decide"}
      );
    } finally {reader.close();}
  }
  const notesDb=new Database(home+"/"+file,{readonly:true});
  const notes=notesDb.query("SELECT title,body,payload_json FROM assistant_cards WHERE kind='rules_note' ORDER BY created_at,rowid").all()
    .map(({title,body,payload_json})=>({title,body,payload:JSON.parse(payload_json)}));
  notesDb.close();
  assert.ok(notes.some(n=>n.title.includes('approved a change to the "Global" rules')));
  assert.ok(notes.some(n=>n.title==="The rules were edited in Settings"));
  assert.ok(!notes.some(n=>n.body.includes("same-origin")));
  steps.push(["rules notes",notes]);
  if(reference)assert.deepEqual(steps,reference);else reference=steps;
  console.log("PASS Org settings and department lifecycle",port,steps.length);
}
