import assert from "node:assert/strict";
import { existsSync, mkdirSync, writeFileSync, readFileSync } from "node:fs";
import { Database } from "bun:sqlite";

const tsPort = Number(process.env.PPM_TS_PORT || 8305);
for (const [port,home,file,query] of [
  [tsPort,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
  [Number(process.env.PPM_RS_PORT || 8303),process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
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
  const taskChat=await post("project/demo/chat/sessions",{providerId:"claude",title:"Task fixture"});
  const taskId=taskChat.data.id;
  // Seed the scheduler's persisted binding before either chat opens its first turn.
  if(port===tsPort){
    mkdirSync(home+"/specs",{recursive:true});
    writeFileSync(home+"/specs/sessions.json",JSON.stringify({[taskId]:{projectPath:path,slug:"planner",taskId:"1"}}));
  }else{
    const fixtureDb=new Database(home+"/"+file);
    fixtureDb.query("INSERT INTO spec_session_bindings(session_id,project,slug,task_id) VALUES(?,?,?,?)").run(taskId,"demo","planner","1");
    fixtureDb.close();
  }
  async function turn(id,content,project="demo",onApproval=()=>true){
    const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/"+project+"/chat/"+id+"?providerId=claude&token="+encodeURIComponent(token));
    const outputs=[];
    try{
      await new Promise((resolve,reject)=>{
        const timer=setTimeout(()=>reject(Error("spec tools turn timed out")),30000);
        ws.onmessage=e=>{
          const f=JSON.parse(e.data);
          if(f.type==="session_state") ws.send(JSON.stringify({type:"message",content,permissionMode:"bypassPermissions",clientMessageId:crypto.randomUUID()}));
          if(f.type==="approval_request") ws.send(JSON.stringify({type:"approval_response",requestId:f.requestId,approved:onApproval(f)}));
          if(f.type==="tool_result") outputs.push(JSON.stringify(f.output));
          if(f.type==="done"){clearTimeout(timer);resolve();}
        };
      });
    } finally { ws.close(); }
    return outputs;
  }
  const outputs=await turn(chat.data.id,"SPEC: Planner");
  assert.ok(outputs.some(t=>t.includes("started in specs/planner/")),JSON.stringify(outputs));
  assert.ok(outputs.some(t=>t.includes("Phase: requirements.") && t.includes("requirements.md: draft")),JSON.stringify(outputs));
  assert.ok(outputs.some(t=>t.includes("finish it, or ask the user to start a new chat")),JSON.stringify(outputs));
  assert.ok(outputs.some(t=>t.includes("Name the task")),JSON.stringify(outputs));
  const draw=async(args,expected)=>{
    const results=await turn(chat.data.id,"SPEC: drawing "+JSON.stringify(args));
    assert.ok(results.some(text=>text.includes(expected)),JSON.stringify(results));
  };
  await draw({},"so this spec has no drawing");
  writeFileSync(path+"/specs/planner/requirements.md","# Planner\n\nUI: yes\n");
  await draw({design:"missing"},"in this project (designs/<slug>/)");
  await draw({},"The drawing is designs/planner-screens/");
  await draw({},"The drawing is designs/planner-screens/");
  assert.ok(existsSync(path+"/designs/planner-screens/index.html"));
  assert.equal(existsSync(path+"/designs/planner-screens-2"),false);
  await draw({design:"planner-screens"},"existing design designs/planner-screens/");
  const refusals=await turn(taskId,"SPECTASK: 2");
  assert.ok(refusals.some(t=>t.includes("A task chat does not open the drawing")),JSON.stringify(refusals));
  for(const message of ["A task chat does not submit documents","This chat runs task 1 only; task 2 belongs to another chat.","A task chat does not start a run"]){
    assert.ok(refusals.some(t=>t.includes(message)),JSON.stringify(refusals));
  }
  console.log("PASS task-chat ownership",port);
  for(const method of ["POST","GET","PUT","DELETE","OPTIONS","PATCH","HEAD"]){
    const r=await fetch(base+"/api/assistant-mcp",{method,headers:{Authorization:"Bearer "+token}});
    if(method==="OPTIONS"){assert.equal(r.status,204);continue;}
    assert.equal(r.status,401,method);
    if(method!=="HEAD")assert.deepEqual(await r.json(),{error:"A PPM Assistant session token is required"});
  }
  const assistant=await post("project/__assistant__/chat/sessions",{assistant:true,providerId:"claude",title:"Assistant MCP fixture"});
  const result=await turn(assistant.data.id,"ASSISTANT: projects","__assistant__");
  const launch = port===tsPort ? JSON.parse(readFileSync("/scratch/assistant-sdk-mode","utf8")) : readFileSync("/scratch/assistant-launch-modes","utf8").trim().split("\n").at(-1);
  console.log(port, "Assistant permission mode and settings sources",launch);
  assert.deepEqual(launch,port===tsPort?["default",[]]:"default empty");
  assert.ok(result.some(t=>t.includes(path)),JSON.stringify(result));
  const marker=path+"/approval-marker";
  const asked=[];
  await turn(assistant.data.id,"RUN: touch "+marker,"__assistant__",f=>{asked.push(f.tool);return false;});
  assert.deepEqual(asked,["Bash"]);
  assert.equal(existsSync(marker),false);
  const enable=await fetch(base+"/api/assistant/settings",{method:"PUT",headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},body:JSON.stringify({settings_tools:true})});
  assert.equal(enable.status,200);
  const settingsChat=await post("project/__assistant__/chat/sessions",{assistant:true,providerId:"claude",title:"Settings tools"});
  const approvals=[];
  const reads=await turn(settingsChat.data.id,"ASSISTANT: settings","__assistant__",f=>{approvals.push(f.tool);return false;});
  assert.deepEqual(approvals,[]);
  assert.ok(reads.some(r=>r.includes("fixture.unknown") && r.includes("No such setting")),JSON.stringify(reads));
  assert.ok(reads.some(r=>r.includes("changes")),JSON.stringify(reads));
  console.log("PASS Assistant scoped project listing and login token refusal",port);
  console.log("PASS Claude Specs MCP creation, status, duplicate binding and missing task",port);
}
