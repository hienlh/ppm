import assert from "node:assert/strict";
import {mkdtempSync,readFileSync,existsSync} from "node:fs";
import {Database} from "bun:sqlite";
import {join} from "node:path";

function sessionFrame(text) {try{return JSON.parse(text).type==="session";}catch{return false;}}
function connect(url){
  const ws=new WebSocket(url);
  const frames=[];let notify;
  ws.onmessage=({data})=>{frames.push(data);notify?.();};
  return {ws,async until(test){
    const deadline=Date.now()+8000;
    for(;;){
      const index=frames.findIndex(test);
      if(index>=0)return frames.splice(0,index+1).at(-1);
      if(Date.now()>deadline)throw new Error("terminal frame timeout "+test.toString()+"; last frames "+JSON.stringify(frames.slice(-3)));
      await new Promise(r=>{notify=r;setTimeout(r,80);});
    }
  }};
}
for(const [port,home,file,sql] of [
  [8305,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  [8303,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"]]){
  assert(home.startsWith("/scratch/"));
  const db=new Database(join(home,file),{readonly:true});const token=db.query(sql).get().token;db.close();
  const base="http://127.0.0.1:"+port;const headers={Authorization:"Bearer "+token,"Content-Type":"application/json"};
  const root=mkdtempSync("/tmp/pty-");const folder=mkdtempSync(root+"/cwd-");
  const post=async(path,body)=>{const r=await fetch(base+path,{method:"POST",headers,body:JSON.stringify(body)});return [r.status,await r.json()];};
  assert.equal((await post("/api/projects",{name:"term",path:root}))[0],201);
  const run=await post("/api/project/term/shell/run",{command:"pwd; printf 'out'; printf 'err' >&2; exit 3"});
  assert.equal(run[0],200);assert.equal(run[1].data.output,root+"\nouterr");assert.equal(run[1].data.exitCode,3);assert.equal(run[1].data.timedOut,false);
  assert.equal((await post("/api/project/term/shell/run",{command:"  "}))[0],400);
  const marker=join(root,"cancel-child.pid");
  const cancel=new AbortController();
  const pending=fetch(base+"/api/project/term/shell/run",{method:"POST",headers,signal:cancel.signal,body:JSON.stringify({command:"sleep 45 & echo $! > cancel-child.pid; exit 0"})}).catch(()=>null);
  for(let i=0;i<100&&!existsSync(marker);i++)await Bun.sleep(20);
  const child=Number(readFileSync(marker,"utf8").trim());assert(child>1);
  cancel.abort();await pending;
  const active=()=>{try{return !readFileSync("/proc/"+child+"/stat","utf8").split(") ")[1].startsWith("Z ");}catch{return false;}};
  for(let i=0;i<100&&active();i++)await Bun.sleep(50);
  assert.equal(active(),false,"aborted shell/run left its fixture child alive on "+port);
  console.log("PASS port",port,"aborting a run cleans up its background child after the login shell exits");
  const url=id=>base.replace("http:","ws:")+"/ws/project/term/terminal/"+id+"?token="+token+"&cwd="+encodeURIComponent(folder);
  const a=connect(url("new"));
  const session=JSON.parse(await a.until(sessionFrame));assert(session.id);
  a.ws.send("\x01PING");await a.until(f=>f==="\x01PONG");
  a.ws.send("\x01RESIZE:97,32");a.ws.send("\x01RESIZE:2,1");
  a.ws.send("stty size; pwd\r");await a.until(f=>f.includes("32 97")); 
  a.ws.send("printf 'replay_%s\\n' marker\r");await a.until(f=>f.includes("replay_marker"));
  const b=connect(url(session.id));assert.equal(JSON.parse(await b.until(sessionFrame)).id,session.id);
  await b.until(f=>f.includes("replay_marker")&&f.includes(folder));
  a.ws.close();await Bun.sleep(100);
  b.ws.send("printf 'after_%s\\n' reconnect\r");await b.until(f=>f.includes("after_reconnect"));
  let current=b;
  for(let reload=0;reload<9;reload++){
    current.ws.close();
    current=connect(url(session.id));
    assert.equal(JSON.parse(await current.until(sessionFrame)).id,session.id);
    await current.until(f=>f.includes("replay_marker"));
  }
  current.ws.send("exit\r");await current.until(f=>f==='{"type":"exited"}');current.ws.close();
  console.log("PASS port",port,"shell run preserves cwd, output order and exit status; PTY ping, resize floor, replay, stale close and exit");
}
