import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { Database } from "bun:sqlite";

for (const [port, home, file, sql] of [
  [8293, process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
  [8291, process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
]) {
  assert(home.startsWith("/scratch/"));
  const db = new Database(home + "/" + file, { readonly: true });
  const { token } = db.query(sql).get();
  db.close();
  const restarting=process.env.RESTARTED==="1";
  const record="/scratch/resume-"+port;
  const root = mkdtempSync("/tmp/git-contract-");
  const request = async (path, body, method) => {
    const res = await fetch("http://127.0.0.1:" + port + path, {
      method: method ?? (body ? "POST" : "GET"),
      headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
      body: body && JSON.stringify(body),
    });
    return [res.status, await res.json()];
  };
  let id;
  if(restarting){id=readFileSync(record,"utf8")}else{
  assert.equal((await request("/api/projects", {name:"review",path:root}))[0], 201);
  const [status,body]=await request("/api/project/review/chat/sessions",{providerId:"claude",title:"Fixture"});
  assert.equal(status,201);
  id=body.data.id; writeFileSync(record,id);
  }
  const url="ws://127.0.0.1:"+port+"/ws/project/review/chat/"+id+"?providerId=claude&token="+encodeURIComponent(token);
  for(const [content,cancel] of restarting?[["fixture after restart",false]]:[["fixture hello",false],["slow fixture answer",true],["fixture followup",false]]) {
    const frames=[];
    const clientMessageId=crypto.randomUUID();
    const ws=new WebSocket(url);
    await new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>{ws.close();reject(new Error("chat timed out: "+frames.map(f=>f.type)))},20000);
      ws.onerror=()=>{clearTimeout(timer);reject(new Error("websocket failed"))};
      let interrupted=false;
      ws.onmessage=event=>{
        const frame=JSON.parse(event.data);frames.push(frame);
        if(frame.type==="session_state") ws.send(JSON.stringify({type:"message",content,permissionMode:"default",clientMessageId}));
        if(frame.type==="text" && cancel && !interrupted){interrupted=true;ws.send(JSON.stringify({type:"cancel"}))}
        if(frame.type==="done" || (interrupted && frame.type==="phase_changed" && frame.phase==="idle")){clearTimeout(timer);ws.close();resolve()}
      };
    });
    assert(frames.some(f=>f.type==="message_accepted"&&f.clientMessageId===clientMessageId));
    assert(frames.some(f=>f.type==="turn_started"&&f.clientMessageId===clientMessageId));
    assert(frames.some(f=>f.type==="mcp_status" && Array.isArray(f.needsAuth)));
    const text=frames.filter(f=>f.type==="text").map(f=>f.content).join("");
    if(cancel)assert(!text.includes("eight, done."),"turn kept streaming after cancellation");
    else assert.equal(text,"Reply to: "+content);
    console.log("PASS port",port,cancel?"cancel a streaming turn":content);
  }
  const [usageStatus,usage]=await request("/api/project/review/chat/usage?providerId=claude&session="+id);
  assert.equal(usageStatus,200);
  assert(usage.data.totalCostUsd>0);
  const historyUrl="/api/project/review/chat/sessions/"+id+"/messages?providerId=claude";
  const [code,history]=await request(historyUrl);
  assert.equal(code,200);
  const users=history.data.messages.filter(m=>m.role==="user");
  assert.deepEqual(users.map(m=>m.content),restarting?["fixture hello","slow fixture answer","fixture followup","fixture after restart"]:["fixture hello","slow fixture answer","fixture followup"]);
  assert.deepEqual(users.map(m=>m.turnN),users.map((_,i)=>i+1));
  const [,page]=await request(historyUrl+"&limit=1");
  assert.equal(page.data.messages[0].id,users.at(-1).id);
  assert.equal(page.data.messages.at(-1).content,"Reply to: "+users.at(-1).content);
  assert.equal(page.data.total,history.data.messages.length);
  console.log("PASS port",port,"transcript history retains user turns and paginates whole turns");
}
