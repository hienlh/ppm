// Paired contract for two chats waiting at once on approvals their CLIs numbered alike: the mirrored cards of
// `manager-signals.ts` / `chat-waiting-card-signals.ts`. The fixture Claude CLI (`account-fixture-stream.py`) asks every
// "fixture-trace-approval" tool under the control request id `fixture-approval`. The reference gives each approval a fresh
// UUID, so its request ids never repeat; ppm-rs keeps the CLI's own id, so both chats wait on the same request id and a
// mirror found by the request id alone would mix the two chats' cards. Both servers must show one card per chat, each
// going overdue and resolved by its own chat's answer.
import assert from "node:assert/strict";
import {mkdirSync} from "node:fs";
import {Database} from "bun:sqlite";
import {makeKit,servers} from "./p8-assistant-tools-lib.mjs";

const H=process.env.HOME;
const sleep=ms=>new Promise(r=>setTimeout(r,ms));

const runSide=async kit=>{
  const {call,label,port,token}=kit;
  mkdirSync(H+"/shared-id-"+label+"/site",{recursive:true});
  assert.equal((await call("POST","/api/projects",{path:H+"/shared-id-"+label+"/site",name:"site"}))[0],201);
  // The fixture CLI answers for the fixture account's key, on both servers.
  assert.equal((await call("POST","/api/accounts",{apiKey:"fixture-alice",label:"alice"}))[0],200);
  const chat=async title=>(await call("POST","/api/project/site/chat/sessions",{providerId:"claude",title}))[1].data.id;
  const ids={one:await chat("Claude one"),two:await chat("Claude two")};
  // A chat's turn up to its card, left waiting; `answer(approved)` answers it in the chat and waits for the turn's end.
  const waitOnCard=id=>new Promise((resolve,reject)=>{
    const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/site/chat/"+id+"?providerId=claude&token="+encodeURIComponent(token));
    const timer=setTimeout(()=>{ws.close();reject(Error(label+" no card for "+id));},30000);
    let sent=false,canonical=id,done;
    const ended=new Promise(r=>{done=r;});
    ws.onmessage=e=>{
      const f=JSON.parse(e.data);
      if(f.type==="session_migrated")canonical=f.newSessionId;
      if(f.type==="session_state"&&!sent){sent=true;ws.send(JSON.stringify({type:"message",content:"fixture-trace-approval",permissionMode:"default",clientMessageId:crypto.randomUUID()}));}
      if(f.type==="approval_request"){clearTimeout(timer);resolve({requestId:f.requestId,canonical:()=>canonical,answer:async approved=>{ws.send(JSON.stringify({type:"approval_response",requestId:f.requestId,approved}));await ended;ws.close();}});}
      if(f.type==="done")done();
    };
  });
  const one=await waitOnCard(ids.one);
  const two=await waitOnCard(ids.two);
  const names={[ids.one]:"one",[one.canonical()]:"one",[ids.two]:"two",[two.canonical()]:"two"};
  const cards=async()=>{
    const data=(await call("GET","/api/assistant/cards?project=site"))[1]?.data;
    return (Array.isArray(data)?data:data?.cards??[]).filter(c=>c.kind==="approval").sort((a,b)=>a.createdAt-b.createdAt).map(c=>({
      chat:names[c.sessionId]??c.sessionId,status:c.status,overdue:typeof c.payload?.waitingSince==="number",
      answer:c.answer?{note:c.answer.note,approved:c.answer.approved}:null}));
  };
  const settled=async check=>{for(let i=0;i<40;i++){const c=await cards();if(check(c))return c;await sleep(150);}return cards();};
  const sameRequestId=one.requestId===two.requestId;
  const log={};
  log.waiting=await settled(c=>c.length>=2);
  await sleep(4500); // PPM_APPROVAL_OVERDUE_MS=3000 on both servers
  log.overdue=await settled(c=>c.length>=2&&c.every(x=>x.overdue));
  await two.answer(false);
  log.secondAnswered=await settled(c=>c.some(x=>x.status!=="open"));
  await one.answer(true);
  log.firstAnswered=await settled(c=>c.length>=2&&c.every(x=>x.status!=="open"));
  return {sameRequestId,log};
};

const runs={};
for(const [label,port,home,file,query] of servers){
  assert.ok(home&&home.startsWith("/scratch/"),"scratch home required");
  const db=new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(query).get();
  db.close();
  runs[label]=await runSide(makeKit(label,port,token,home));
  console.error(label,JSON.stringify(runs[label]));
}

// The collision this pins exists on ppm-rs only: its two chats wait under the CLI's one request id.
assert.equal(runs.rust.sameRequestId,true,"ppm-rs keeps the CLI's request id, the same in both chats");
assert.equal(runs.ts.sameRequestId,false,"the reference mints a request id per approval");
const card=(chat,status,overdue,answer=null)=>({chat,status,overdue,answer});
const answered=approved=>({note:"Answered in the chat",approved});
const want={
  waiting:[card("one","open",false),card("two","open",false)],
  overdue:[card("one","open",true),card("two","open",true)],
  secondAnswered:[card("one","open",true),card("two","resolved",true,answered(false))],
  firstAnswered:[card("one","resolved",true,answered(true)),card("two","resolved",true,answered(false))]};
assert.deepEqual(runs.ts.log,want,"the reference: one card per chat, each answered by its own chat");
assert.deepEqual(runs.rust.log,runs.ts.log,"ppm-rs matches the reference");
console.log("PASS","Assistant mirror cards of two chats sharing a request id","matches the reference");
