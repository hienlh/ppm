import assert from "node:assert/strict";
import { mkdirSync } from "node:fs";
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
  mkdirSync(path);
  const steps=[];
  const ids=new Map();
  function norm(v){if(typeof v==="string" && /^[0-9a-f-]{36}$/.test(v)){if(!ids.has(v))ids.set(v,"id"+ids.size);return ids.get(v);}return v;}
  const api=async (method,route,body)=>{
    const response=await fetch("http://127.0.0.1:"+port+"/api/"+route,{method,headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},body:body===undefined?undefined:JSON.stringify(body)});
    const result=await response.json();
    const normalized=JSON.parse(JSON.stringify(result,(k,v)=>["createdAt","updatedAt","archivedAt"].includes(k) && v!==null ? "<"+k+">" : k==="childCounts"?Object.fromEntries(Object.entries(v).map(([id,n])=>[norm(id),n])):v===path?"<project>":norm(v)));
    steps.push([method,route.replace(/[0-9a-f-]{36}/g,"<id>"),response.status,normalized]);
    return [response.status,result.data];
  };
  assert.equal((await api("POST","projects",{name:"org-fixture",path}))[0],201);
  steps.length=0;
  const base={project:"org-fixture",name:" R&D  Team "};
  assert.equal((await api("GET","org"))[1].enabled,false);
  assert.equal((await api("POST","org/departments",base))[0],409);
  assert.equal((await api("PUT","org/settings",{enabled:"on"}))[0],400);
  const history="org/rules/history";
  assert.equal((await api("GET",history+"?kind=global&id=*"))[0],409);
  await api("PUT","org/settings",{enabled:true});
  for (const query of ["","?kind=global","?kind=global&id=no","?kind=self&id=missing","?kind=dept&id=missing","?kind=reports&id=missing"]) await api("GET",history+query);
  const scratch=new Database(home+"/"+file);
  for (const text of ["older","newer"]) scratch.query("INSERT INTO org_rules_history(scope_kind,scope_id,text,change,actor,at) VALUES('global','*',?,'user_edit','user',10)").run(text);
  scratch.close();
  assert.deepEqual((await api("GET",history+"?kind=global&id=*"))[1].history.map(h=>h.text),["newer","older"]);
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
  await api("POST",member(lead)+"/archive",{});
  assert.equal((await api("GET","org"))[1].projects[0].departments[0].headSessionId,null);
  await api("POST",member(lead)+"/restore",{});
  await api("DELETE",member(lead));
  await api("DELETE","org/departments/"+dep.id);
  assert.equal((await api("GET","org"))[1].projects[0].members[0].departmentId,null);
  await api("DELETE",member(child));
  if(reference)assert.deepEqual(steps,reference);else reference=steps;
  console.log("PASS Org settings and department lifecycle",port,steps.length);
}
