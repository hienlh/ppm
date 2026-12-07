// Paired fixture: a Codex patch (`fileChange` item) keeps each file's "before" and two history states under the item's id
// (`recordFileChangeBaselines`): an update's before is its diff run backwards over the file on disk, an added file did not
// exist, a deleted file's before is the item's content. Then a revert of that call restores all three, on both servers.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { call, HOMES, PORTS, tokens } from "/contracts/basic-lib.mjs";

const hash = text => createHash("sha256").update(text).digest("hex");
const observations = [];
for (const side of ["ts","rs"]) {
  const root = "/scratch/provider-codex-patch/" + side;
  mkdirSync(root,{recursive:true});
  const files = {note: root + "/note.txt", added: root + "/new.txt", gone: root + "/gone.txt"};
  writeFileSync(files.note,"keep\nbefore\n");
  writeFileSync(files.gone,"gone\n");
  assert.equal((await call(side,"/api/projects","POST",{name:"codex-patch",path:root})).status,201);
  const base = "/api/project/codex-patch/chat/sessions";
  const {body} = await call(side,base,"POST",{providerId:"codex",title:"Codex patch fixture"});
  let id = body.data.id;
  const ws = new WebSocket("ws://127.0.0.1:"+PORTS[side]+"/ws/project/codex-patch/chat/"+id+"?providerId=codex&token="+encodeURIComponent(tokens[side]));
  try {
    await new Promise((resolve,reject)=>{
      const types=[];
      const timer=setTimeout(()=>reject(Error(side+" fixture turn timeout "+types.join(","))),20000);
      let started=false;
      ws.onmessage=({data})=>{
        const f=JSON.parse(data);types.push(f.type);
        if(f.type==="session_migrated")id=f.newSessionId;
        if(f.type==="session_state" && !started){started=true;ws.send(JSON.stringify({type:"message",content:"Patch the fixture note",permissionMode:"bypassPermissions",clientMessageId:crypto.randomUUID()}));}
        if(f.type==="done"){clearTimeout(timer);resolve();}
        if(f.type==="error"){clearTimeout(timer);reject(Error(side+" "+JSON.stringify(f)));}
      };
    });
  } finally {ws.close();}
  assert.equal(readFileSync(files.note,"utf8"),"keep\nafter\n");
  const sessions=readdirSync(HOMES[side]+"/session-baselines");
  assert.equal(sessions.length,1,side+" keeps one session's baselines: "+sessions);
  const dir=HOMES[side]+"/session-baselines/"+sessions[0];
  const record=path=>JSON.parse(readFileSync(dir+"/"+hash(path)+".json","utf8"));
  const kept={note:record(files.note),added:record(files.added),gone:record(files.gone)};
  assert.deepEqual([kept.note.existed,kept.note.content],[true,"keep\nbefore\n"]);
  assert.deepEqual([kept.added.existed,kept.added.content],[false,undefined]);
  assert.deepEqual([kept.gone.existed,kept.gone.content],[true,"gone\n"]);
  // The reference writes the history after the item is handled (`observeFile` is async): give it a moment.
  for(let n=0;n<100&&![files.note,files.added,files.gone].every(p=>existsSync(dir+"/history/"+hash(p)+".jsonl"));n++)await Bun.sleep(30);
  await Bun.sleep(100);
  const history=path=>readFileSync(dir+"/history/"+hash(path)+".jsonl","utf8").trimEnd().split("\n").map(JSON.parse).slice(1).map(({c,p,h,f})=>({c,p,h,f}));
  const trace={note:history(files.note),added:history(files.added),gone:history(files.gone)};
  assert.deepEqual(trace.note,["keep\nbefore\n","keep\nafter\n"].map((f,i)=>({c:"fixture-patch",p:i?"a":"b",h:hash(f).slice(0,16),f})));
  assert.deepEqual(trace.gone,[{c:"fixture-patch",p:"b",h:hash("gone\n").slice(0,16),f:"gone\n"},{c:"fixture-patch",p:"a",h:null,f:undefined}]);
  const post=(tail,body)=>call(side,base+"/"+id+"/file-changes/"+tail,"POST",body);
  const planned=await post("revert-turn",{calls:["fixture-patch"]});
  assert.equal(planned.status,200,side+" revert-turn "+id+" "+JSON.stringify(planned.body));
  const plan=planned.body.data;
  const applied=(await post("revert-turn",{calls:["fixture-patch"],apply:plan.files})).body.data;
  const after={note:readFileSync(files.note,"utf8"),added:existsSync(files.added),gone:existsSync(files.gone)&&readFileSync(files.gone,"utf8")};
  assert.deepEqual(after,{note:"keep\nbefore\n",added:false,gone:"gone\n"},side+" revert restores the three files");
  observations.push({kept:Object.fromEntries(Object.entries(kept).map(([k,v])=>[k,{existed:v.existed,content:v.content}])),trace,actions:plan.files.map(f=>[f.path.replace(root,""),f.action]).sort(),reverted:!!applied.undoId});
}
console.log(JSON.stringify(observations[0]));
assert.deepEqual(observations[1],observations[0]);
console.log("PASS a Codex patch keeps each file's before and history on both servers, and a revert of its call restores them");
