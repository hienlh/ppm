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
  const api=async (method,route,body)=>{
    const response=await fetch("http://127.0.0.1:"+port+"/api/"+route,{method,headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},body:body===undefined?undefined:JSON.stringify(body)});
    const result=await response.json();
    const normalized=JSON.parse(JSON.stringify(result,(k,v)=>["id","createdAt","updatedAt"].includes(k) && v!==null ? "<"+k+">" : v===path?"<project>":v));
    steps.push([method,route.replace(/[0-9a-f-]{36}/g,"<id>"),response.status,normalized]);
    return [response.status,result.data];
  };
  assert.equal((await api("POST","projects",{name:"org-fixture",path}))[0],201);
  steps.length=0;
  const base={project:"org-fixture",name:" R&D  Team "};
  assert.equal((await api("GET","org"))[1].enabled,false);
  assert.equal((await api("POST","org/departments",base))[0],409);
  assert.equal((await api("PUT","org/settings",{enabled:"on"}))[0],400);
  await api("PUT","org/settings",{enabled:true});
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
  if(reference)assert.deepEqual(steps,reference);else reference=steps;
  console.log("PASS Org settings and department lifecycle",port,steps.length);
}
