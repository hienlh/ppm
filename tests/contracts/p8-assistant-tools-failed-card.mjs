// Paired contract for the `failed` card (`manager-signals.ts` → `onTurnEnded`), against the pinned TypeScript: a manager
// turn that failed becomes a `failed` card once `FAILED_CARD_GRACE_MS` (10 minutes, with no override in the reference)
// has passed, unless the manager reported in between; an ordinary chat's failed turn raises none.
//  - project "alpha": its manager's turn stops at Max Turns and nothing else happens → one `failed` card;
//  - project "beta": the same, then a turn that reports `done` and stops at Max Turns too → only that second failure
//    gets a card (the report came after the first failure, not after the second);
//  - an ordinary chat of "alpha" stopping the same way → nothing.
// The turns run on both servers first, then one wait covers both graces, then each server's cards are compared.
import assert from "node:assert/strict";
import {mkdirSync} from "node:fs";
import {Database} from "bun:sqlite";
import {makeKit,servers} from "./p8-assistant-tools-lib.mjs";

const H=process.env.HOME;
const GRACE_MS=10*60_000;
const sleep=ms=>new Promise(r=>setTimeout(r,ms));

const kits=[];
for(const [label,port,home,file,query] of servers){
  assert.ok(home&&home.startsWith("/scratch/"),"scratch home required");
  const db=new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(query).get();
  db.close();
  kits.push(makeKit(label,port,token,home,v=>v,s=>s.replaceAll("failed-"+label,"failed-SIDE")));
}

// One user turn of a project's chat, to its end.
const runChat=(kit,project,id,content)=>new Promise((resolve,reject)=>{
  const ws=new WebSocket("ws://127.0.0.1:"+kit.port+"/ws/project/"+project+"/chat/"+id+"?providerId=claude&token="+encodeURIComponent(kit.token));
  const timer=setTimeout(()=>{ws.close();reject(Error("chat run timed out: "+content));},90000);
  let sent=false,stop=null;
  ws.onmessage=e=>{
    const f=JSON.parse(e.data);
    if(f.type==="session_state"&&!sent){sent=true;ws.send(JSON.stringify({type:"message",content,permissionMode:"bypassPermissions",clientMessageId:crypto.randomUUID()}));}
    if(f.type==="turn_stop")stop=f.stop?.subtype??null;
    if(f.type==="done"){clearTimeout(timer);ws.close();resolve({done:f.resultSubtype??null,stop});}
  };
});
const cardsOf=async(kit,project)=>{
  const data=(await kit.call("GET","/api/assistant/cards?project="+project))[1]?.data;
  return (Array.isArray(data)?data:data?.cards??[]).map(c=>({kind:c.kind,title:c.title,body:c.body,status:c.status,payload:c.payload,provenance:c.provenance}));
};
const setMaxTurns=async(kit,n)=>assert.equal((await kit.call("PUT","/api/settings/ai",{providers:{claude:{max_turns:n}}}))[0],200);

const ids=new Map();
let lastEnd=0;
for(const kit of kits){
  const {call,rec,label}=kit;
  for(const name of ["alpha","beta"]){
    mkdirSync(H+"/failed-"+label+"/"+name,{recursive:true});
    assert.equal((await call("POST","/api/projects",{path:H+"/failed-"+label+"/"+name,name}))[0],201);
  }
  assert.equal((await call("PUT","/api/settings/ai",{ppm_tools:{session_status:true,send_to_session:true,create_session:true}}))[0],200);
  const chat=async(project,title)=>(await call("POST","/api/project/"+project+"/chat/sessions",{providerId:"claude",title}))[1].data.id;
  const alpha=await chat("alpha","Alpha manager"),beta=await chat("beta","Beta manager"),plain=await chat("alpha","Alpha chat");
  assert.equal((await call("PUT","/api/assistant/managers/alpha",{sessionId:alpha}))[0],200);
  assert.equal((await call("PUT","/api/assistant/managers/beta",{sessionId:beta}))[0],200);
  ids.set(label,{alpha,beta,plain});

  // A tool call and then an answer is two steps: one step allowed stops the turn at Max Turns.
  await setMaxTurns(kit,1);
  rec("alpha manager: turn",await runChat(kit,"alpha",alpha,"RUN: true"));
  rec("beta manager: turn",await runChat(kit,"beta",beta,"RUN: true"));
  rec("alpha chat: turn",await runChat(kit,"alpha",plain,"RUN: true"));
  // Beta's manager reports within the grace: its first failure gets no card. Max Turns stays 1 (the reference's warm
  // CLI keeps the limit it started with), so the reporting turn stops right after the report, and that failure has
  // no report after it.
  rec("beta manager: report",await runChat(kit,"beta",beta,"VAULTTOOL: "+JSON.stringify({name:"report_to_assistant",input:{kind:"done",title:"Retried and finished",body:"The second run passed."}})));
  lastEnd=Date.now();
  rec("before the grace",{alpha:await cardsOf(kit,"alpha"),beta:await cardsOf(kit,"beta")});
}

// One wait for both servers' graces (the reference has no shorter one).
const wait=lastEnd+GRACE_MS+30_000-Date.now();
console.error("waiting",Math.round(wait/1000),"s for the failed-card grace");
await sleep(Math.max(0,wait));
for(const kit of kits)kit.rec("after the grace",{alpha:await cardsOf(kit,"alpha"),beta:await cardsOf(kit,"beta")});

const [rust,ts]=kits.map(k=>k.log);
assert.equal(rust.length,ts.length);
let different=0;
for(let i=0;i<rust.length;i++){
  try{assert.deepEqual(rust[i],ts[i]);}
  catch{different++;console.error("DIFFERENT step",i,rust[i][0]);console.error("rust",JSON.stringify(rust[i][1]));console.error("ts  ",JSON.stringify(ts[i][1]));}
}
assert.equal(different,0,different+" steps differ");
console.log("PASS","Assistant failed card","matches the reference");
