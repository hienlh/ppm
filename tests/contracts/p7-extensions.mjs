import assert from "node:assert/strict";
import {execFileSync} from "node:child_process";
import {mkdirSync,readFileSync} from "node:fs";

assert.equal(process.env.PPM_RS_HOME,"/scratch/rust");
const token=execFileSync("ppm-server",["token"],{encoding:"utf8"}).trim();
mkdirSync("/scratch/graph");
const base="http://127.0.0.1:8291";
const created=await fetch(base+"/api/projects",{method:"POST",headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},body:JSON.stringify({name:"graph",path:"/scratch/graph"})});
assert.equal(created.status,201);
const socket=new WebSocket(base.replace("http:","ws:")+"/ws/extensions?token="+encodeURIComponent(token));
const frames=[];
socket.onmessage=e=>frames.push(JSON.parse(e.data));
await new Promise((resolve,reject)=>{socket.onopen=resolve;socket.onerror=reject;});
const send=msg=>socket.send(JSON.stringify(msg));
async function take(type){
  for(let i=0;i<150;i++){
    const at=frames.findIndex(f=>f.type===type);
    if(at>=0)return frames.splice(at,1)[0];
    await Bun.sleep(50);
  }
  throw Error("No "+type+"; frames "+frames.map(f=>f.type+" "+(f.message??"")).join(", "));
}
try{
  send({type:"ready"});
  await take("client:hello");
  const {contributions,activationErrors}=await take("contributions:update");
  assert.equal(activationErrors,undefined);
  assert(contributions.commands.some(c=>c.command==="git-graph.view"));
  send({type:"command:execute",command:"git-graph.view",args:["/scratch/graph"]});
  const panel=await take("webview:create");
  assert.equal(panel.viewType,"git-graph.view");
  const html=await take("webview:html");assert.equal(html.panelId,panel.panelId);assert(html.html.length>1000);
  send({type:"tree:expand",viewId:"fixture",itemId:"parent"});
  assert.deepEqual((await take("tree:update")).items,[]);
  const pid=Number(readFileSync("/scratch/extension-child.pid","utf8"));
  assert(Number.isInteger(pid)&&pid>1);
  process.kill(pid,"SIGSTOP");
  send({type:"tree:expand",viewId:"fixture",itemId:"interrupted"});
  await Bun.sleep(150);
  process.kill(pid,"SIGKILL");
  assert.match((await take("notification")).message,/host stopped/i);
  send({type:"command:execute",command:"git-graph.view",args:["/scratch/graph"]});
  assert.equal((await take("webview:create")).viewType,"git-graph.view");
  assert.notEqual(Number(readFileSync("/scratch/extension-child.pid","utf8")),pid);
  console.log("PASS pending extension RPC fails on host death and next command reactivates Git Graph");
  console.log("PASS extension WS ready, Git Graph command, rendered panel HTML and tree response");
}finally{socket.close();}
