import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { Database } from "bun:sqlite";

for (const [port, home, file, sql] of [
  [8305, process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
  [8303, process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
]) {
  assert(home.startsWith("/scratch/"));
  const db = new Database(home + "/" + file, { readonly: true });
  const { token } = db.query(sql).get();
  db.close();
  const root = mkdtempSync("/tmp/git-contract-");
  const request = async (path, body, method) => {
    const res = await fetch("http://127.0.0.1:" + port + path, {
      method: method ?? (body ? "POST" : "GET"),
      headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
      body: body && JSON.stringify(body),
    });
    return [res.status, await res.json()];
  };
  assert.equal((await request("/api/projects", {name:"review",path:root}))[0], 201);
  const fixtureConfig="/scratch/home/.claude.json";
  const config=await Bun.file(fixtureConfig).json().catch(()=>({}));
  config.mcpServers={fixture:{command:"/usr/bin/python3",args:["/fixtures/fixtures/mcp-echo.py"]}};
  await Bun.write(fixtureConfig,JSON.stringify(config));
  for(const approved of [true]){
    const [status,body]=await request("/api/project/review/chat/sessions",{providerId:"claude",title:"Approval fixture"});
    assert.equal(status,201);
    const url="ws://127.0.0.1:"+port+"/ws/project/review/chat/"+body.data.id+"?providerId=claude&token="+encodeURIComponent(token);
    const ws=new WebSocket(url);
    const observer=new WebSocket(url);
    const marker="mcp-"+port;
    const cards=new Set();
    let requestId;
    const frames=[];
    const clientMessageId=crypto.randomUUID();
    await new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>reject(new Error("approval timed out: "+frames.join(","))),20000);
      const ready=new Set();
      for(const [index,socket] of [ws,observer].entries()){
        socket.onmessage=event=>{
          const f=JSON.parse(event.data);frames.push(index+":"+f.type);
          if(f.type==="session_state"){
            ready.add(index);
            if(ready.size===2)ws.send(JSON.stringify({type:"message",content:"MCP: "+marker,permissionMode:"default",clientMessageId}));
          }
          if(f.type==="approval_request"){
            cards.add(index);
            assert.equal(f.tool,"mcp__fixture__echo");
            if(requestId)assert.equal(f.requestId,requestId);
            requestId=f.requestId;
            if(cards.size===2)observer.send(JSON.stringify({type:"approval_response",requestId,approved}));
          }
          if(index===0 && f.type==="done"){clearTimeout(timer);resolve();}
        };
        socket.onerror=()=>{clearTimeout(timer);reject(new Error("socket failed"))};
      }
    }).finally(()=>{ws.close();observer.close()});
    const calls=await Bun.file("/scratch/mcp-calls").text();
    assert.equal(calls.split("\n").filter(x=>x===marker).length,1);
    console.log("PASS port",port,"Claude called the configured stdio MCP echo tool exactly once");
  }
}
