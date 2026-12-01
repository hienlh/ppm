import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { call, HOMES, PORTS, tokens } from "/contracts/basic-lib.mjs";

const hash = text => createHash("sha256").update(text).digest("hex");
const observations = [];
for (const side of ["ts","rs"]) {
  const root = "/scratch/provider-file-capture/" + side;
  mkdirSync(root,{recursive:true});
  const path = root + "/note.txt";
  writeFileSync(path,"before\n");
  assert.equal((await call(side,"/api/projects","POST",{name:"capture",path:root})).status,201);
  const base = "/api/project/capture/chat/sessions";
  const {body} = await call(side,base,"POST",{providerId:"claude",title:"Capture fixture"});
  const id = body.data.id;
  const ws = new WebSocket(`ws://127.0.0.1:${PORTS[side]}/ws/project/capture/chat/${id}?providerId=claude&token=${encodeURIComponent(tokens[side])}`);
  try {
    await new Promise((resolve,reject)=>{
      const types=[];
      const timer=setTimeout(()=>reject(Error(side+" fixture turn timeout "+types.join(","))),15000);
      let started=false;
      ws.onmessage=({data})=>{
        const f=JSON.parse(data);types.push(f.type);
        if(f.type==="session_state" && !started){started=true;ws.send(JSON.stringify({type:"message",content:"Edit the fixture note",permissionMode:"bypassPermissions",clientMessageId:crypto.randomUUID()}));}
        if(f.type==="done"){clearTimeout(timer);resolve();}
        if(f.type==="error"){clearTimeout(timer);reject(Error(side+" "+JSON.stringify(f)));}
      };
    });
  } finally {ws.close();}
  assert.equal(readFileSync(path,"utf8"),"after\n");
  const dir=HOMES[side]+"/session-baselines/"+id;
  const snapshot=JSON.parse(readFileSync(dir+"/"+hash(path)+".json","utf8"));
  assert.equal(snapshot.content,"before\n");
  const [header,...states]=readFileSync(dir+"/history/"+hash(path)+".jsonl","utf8").trimEnd().split("\n").map(JSON.parse);
  assert.equal(header.path,path);
  const trace=states.map(({c,p,h,f})=>({c,p,h,f}));
  assert.deepEqual(trace,["before\n","after\n"].map((f,i)=>({c:"fixture-edit",p:i?"a":"b",h:hash(f).slice(0,16),f})));
  const post=(tail,body)=>call(side,base+"/"+id+"/file-changes/"+tail,"POST",body);
  const files=(await post("revert-turn",{calls:["fixture-edit"]})).body.data.files;
  assert.equal(files[0].action,"edit");
  const applied=(await post("revert-turn",{calls:["fixture-edit"],apply:files})).body.data;
  assert.equal(readFileSync(path,"utf8"),"before\n");
  assert.equal((await post("undo",{undoId:applied.undoId})).status,200);
  assert.equal(readFileSync(path,"utf8"),"after\n");
  observations.push(trace);
}
assert.deepEqual(...observations);
console.log("PASS fake Edit turn captures before/after on both servers, then revert and undo restore exact bytes");
