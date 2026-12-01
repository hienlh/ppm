import assert from "node:assert/strict";
import { mkdirSync } from "node:fs";
import { Database } from "bun:sqlite";

for (const [port,home,file,query] of [
  [8305,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
  [8303,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
]) {
  assert.ok(home.startsWith("/scratch/"));
  const db = new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(query).get();
  db.close();
  const base="http://127.0.0.1:"+port;
  for (const [headers,status] of [[{},401],[{Authorization:"Bearer "+token},401],[{Origin:"http://localhost"},403]]) {
    assert.equal((await fetch(base+"/api/specs-mcp",{method:"POST",headers})).status,status);
  }
  const post=async(path,body)=>(await fetch(base+"/api/"+path,{
    method:"POST",headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},body:JSON.stringify(body)
  })).json();
  const path="/scratch/spec-tools-"+port;
  mkdirSync(path);
  assert.ok((await post("projects",{name:"demo",path})).ok);
  const chat=await post("project/demo/chat/sessions",{providerId:"claude",title:"Spec tools fixture"});
  const id=chat.data.id;
  const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/demo/chat/"+id+"?providerId=claude&token="+encodeURIComponent(token));
  const outputs=[];
  try{
    await new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>reject(Error("spec tools turn timed out")),30000);
      ws.onmessage=e=>{
        const f=JSON.parse(e.data);
        if(f.type==="session_state") ws.send(JSON.stringify({type:"message",content:"SPEC: Planner",permissionMode:"bypassPermissions",clientMessageId:crypto.randomUUID()}));
        if(f.type==="approval_request") ws.send(JSON.stringify({type:"approval_response",requestId:f.requestId,approved:true}));
        if(f.type==="tool_result") outputs.push(JSON.stringify(f.output));
        if(f.type==="done"){clearTimeout(timer);resolve();}
      };
    });
  } finally { ws.close(); }
  assert.ok(outputs.some(t=>t.includes("started in specs/planner/")),JSON.stringify(outputs));
  assert.ok(outputs.some(t=>t.includes("Phase: requirements.") && t.includes("requirements.md: draft")),JSON.stringify(outputs));
  assert.ok(outputs.some(t=>t.includes("finish it, or ask the user to start a new chat")),JSON.stringify(outputs));
  assert.ok(outputs.some(t=>t.includes("Name the task")),JSON.stringify(outputs));
  console.log("PASS Claude Specs MCP creation, status, duplicate binding and missing task",port);
}
