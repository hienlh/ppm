// Paired fixture: the owner notification for reviewer comments, TS `design-share-notifier` + notification service
// against the Rust notifier wired to `notifications::broadcast`. Delivery goes only to the disposable ntfy peer of
// each server (tests/e2e/fixtures/notification-peers.ts) and to the in-app feed; nothing leaves the network namespace.
import assert from "node:assert/strict";
import {mkdirSync,readFileSync,writeFileSync,copyFileSync} from "node:fs";
import {Database} from "bun:sqlite";

const peers=JSON.parse(readFileSync("/scratch/peers.json","utf8"));
const sleep=ms=>new Promise(r=>setTimeout(r,ms));
const VERSION="20261201-080000-abcd";
const KEY_A="A".repeat(43), KEY_B="B".repeat(43);
const HTML='<!doctype html><html><body><h1 id="t">Hello</h1><p>text</p></body></html>';
const norm=v=>JSON.parse(JSON.stringify(v)
  .replace(/127\.0\.0\.1:\d+/g,"127.0.0.1:PORT").replace(/localhost:\d+/g,"localhost:PORT")
  .replace(/"(createdAt|created_at|updatedAt|time)":(\d+|"[^"]*")/g,'"$1":"T"')
  .replace(/[0-9a-f]{12}/g,"ID").replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g,"UUID"));

async function waitFor(check,what,ms=10000){
  const end=Date.now()+ms;
  while(Date.now()<end){const v=await check();if(v)return v;await sleep(50);}
  throw Error("timed out waiting for "+what);
}

async function scenario([label,port,home,file,lookup]){
  const db=new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(lookup).get();
  db.close();
  const base="http://127.0.0.1:"+port;
  const auth={Authorization:"Bearer "+token,"Content-Type":"application/json"};
  const peer=peers[label];
  const ntfyLog=async()=>(await fetch("http://127.0.0.1:"+peer.ntfy+"/__requests")).json();
  const log=[];
  const rec=(name,value)=>log.push([name,norm(value)]);
  const api=async(method,url,body)=>{
    const r=await fetch(base+url,{method,headers:auth,body:body===undefined?undefined:JSON.stringify(body)});
    let json=null;try{json=await r.json();}catch{}
    return [r.status,json];
  };
  const path="/tmp/notify-"+port;
  mkdirSync(path+"/designs/sample",{recursive:true});
  writeFileSync(path+"/designs/sample/index.html",HTML);
  writeFileSync(path+"/designs/sample/design.json",JSON.stringify({title:"Sample design"}));
  const history=path+"/designs/sample/.design/history/"+VERSION;
  mkdirSync(history+"/files",{recursive:true});
  writeFileSync(history+"/meta.json",JSON.stringify({id:VERSION,createdAt:"2026-12-01T00:00:00.000Z",reason:"manual",fileCount:2,bytes:2,treeHash:"a".repeat(64)}));
  for(const f of ["index.html","design.json"])copyFileSync(path+"/designs/sample/"+f,history+"/files/"+f);
  assert((await api("POST","/api/projects",{name:"studio",path}))[0]<300);
  const code=async label=>{
    const [status,body]=await api("POST","/api/project/studio/designs/sample/shares",{version:VERSION,expiresAt:null,label});
    assert.equal(status,201);
    return body.data.link.path.split("/").pop();
  };
  const first=await code("Client A"), second=await code("Client B");
  const guest=async(c,method,url,body,key=KEY_A)=>{
    const r=await fetch(base+"/s/"+c+url,{method,headers:{"Content-Type":"application/json","X-PPM-Request":"1","X-PPM-Guest-Key":key},body:JSON.stringify(body)});
    return [r.status,await r.json()];
  };
  const anchor={file:"index.html",ppmId:null,gen:null,tag:"h1",cssPath:"",quote:{exact:"Hello",prefix:"",suffix:""}};
  const comment=(c,name,body,key)=>guest(c,"POST","/comments",{anchor,body,name,versionId:VERSION},key);

  assert.equal((await api("PUT","/api/notifications/ntfy",{server:"http://127.0.0.1:"+peer.ntfy,topic:"alerts",token:"good-token"}))[0],200);
  rec("settings",await api("PUT","/api/notifications/settings",{events:{design_review:true},delay_seconds:0,ntfy:true,telegram:false}));

  // First write is told at once, with the reviewer's words quoted and a link back to the design.
  const t0=Date.now();
  rec("first comment",await comment(first,"Alice","Looks   good\n<b>tags</b>"));
  await waitFor(async()=>(await ntfyLog()).length===1,"first notification");
  rec("ntfy after first",await ntfyLog());

  // Two more inside the floor: nothing goes out now, and they fold into one summary when it ends.
  await sleep(600);
  const [,thread]=await comment(first,"Bob","Second‮ thought",KEY_B);
  await sleep(600);
  rec("reply",await guest(first,"POST","/comments/"+thread.data.thread.id+"/replies",{body:"A reply",name:"Alice"},KEY_A));
  await sleep(1500);
  rec("ntfy inside the floor",(await ntfyLog()).length);
  rec("feed inside the floor",(await api("GET","/api/notifications/feed"))[1].data.rows.length);

  // Another link has its own floor, and a switched-off event forgets the writes it did not tell.
  rec("off",await api("PUT","/api/notifications/settings",{events:{design_review:false}}));
  rec("second link while off",await comment(second,"Carol","Hidden"));
  await sleep(1500);
  rec("ntfy while off",(await ntfyLog()).length);
  rec("on",await api("PUT","/api/notifications/settings",{events:{design_review:true}}));
  await sleep(600);
  rec("second link on",await comment(second,"Dan","Visible",KEY_B));
  await waitFor(async()=>(await ntfyLog()).length===2,"second link notification");

  // The floor ends: one summary of the two writes that waited.
  await waitFor(async()=>(await ntfyLog()).length===3,"summary after the floor",75000);
  rec("elapsed past the floor",Date.now()-t0>=59000);
  rec("ntfy final",await ntfyLog());
  rec("feed final",(await api("GET","/api/notifications/feed"))[1]);
  return log;
}

const logs=await Promise.all([
  ["ts",process.env.PPM_TS_PORT,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  ["rust",process.env.PPM_RS_PORT,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
].map(scenario));
assert.equal(logs[0].length,logs[1].length);
let failures=0;
for(let i=0;i<logs[0].length;i++){
  try{assert.deepEqual(logs[1][i],logs[0][i]);console.log("PASS",logs[0][i][0]);}
  catch{failures++;console.log("FAIL",logs[0][i][0]);console.log("  ts:",JSON.stringify(logs[0][i][1]).slice(0,1500));console.log("  rs:",JSON.stringify(logs[1][i][1]).slice(0,1500));}
}
if(failures){console.log(failures+" paired checks differ");process.exit(1);}
for(const name of ["ntfy final","feed final"])console.log(name,JSON.stringify(logs[0].find(l=>l[0]===name)[1]).slice(0,2500));
console.log("all "+logs[0].length+" paired checks match");
