// Paired notification contract: the same requests against Rust (8343) and TypeScript (8345), each with its
// own disposable ntfy and Telegram peers (tests/e2e/fixtures/notification-peers.ts). Both transcripts are
// normalised (clock values, ports, generated ids and link tokens) and must be identical, step by step.
import assert from "node:assert/strict";
import {Database} from "bun:sqlite";
import {mkdirSync,readFileSync,writeFileSync} from "node:fs";

const peers=JSON.parse(readFileSync("/scratch/peers.json","utf8"));
const goodToken="123456789:"+"A".repeat(35);
const servers=[
  ["rust",8343,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
  ["ts",8345,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
];
const norm=value=>JSON.parse(JSON.stringify(value)
  .replace(/localhost:\d+/g,"localhost:PORT")
  .replace(/127\.0\.0\.1:\d+/g,"127.0.0.1:PEER")
  .replace(/(Could not reach http:\/\/127\.0\.0\.1:PEER): [^"]*"/g,'$1: <network error>"')
  .replace(/"(createdAt|expiresAt)":\d+/g,'"$1":"T"')
  .replace(/start=[A-Za-z0-9_-]{16,}/g,"start=TOKEN")
  .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g,"UUID"));
const sleep=ms=>new Promise(r=>setTimeout(r,ms));
async function waitFor(check,what,ms=8000){
  const end=Date.now()+ms;
  while(Date.now()<end){if(await check())return;await sleep(50);}
  throw Error("timed out waiting for "+what);
}

async function scenario(label,port,token,peer){
  const log=[];
  const base="http://127.0.0.1:"+port;
  const headers={Authorization:"Bearer "+token,"Content-Type":"application/json"};
  const call=async(method,path,body,raw)=>{
    const response=await fetch(base+path,{method,headers,body:raw!==undefined?raw:body===undefined?undefined:JSON.stringify(body)});
    let json=null;try{json=await response.json();}catch{}
    return [response.status,json];
  };
  const rec=(name,value)=>log.push([name,norm(value)]);
  const peerLog=async kind=>(await fetch("http://127.0.0.1:"+peer[kind]+"/__requests")).json();
  const sends=async()=>(await peerLog("telegram")).filter(r=>r.method==="sendMessage");
  const mark=async()=>({ntfy:(await peerLog("ntfy")).length,telegram:(await sends()).length});
  const since=async before=>({
    ntfy:(await peerLog("ntfy")).slice(before.ntfy),
    telegram:(await sends()).slice(before.telegram).sort((a,b)=>String(a.body.chat_id).localeCompare(String(b.body.chat_id))),
  });

  assert.equal((await fetch(base+"/api/notifications/settings")).status,401);
  assert.equal((await fetch(base+"/api/notifications/feed")).status,401);

  // Settings: defaults, strict patches, partial updates.
  rec("settings default",await call("GET","/api/notifications/settings"));
  for(const [name,body,raw] of [
    ["null",undefined,"null"],["bad json",undefined,"{"],["array",[]],["typo",{typo:1}],["delay high",{delay_seconds:3601}],["delay fraction",{delay_seconds:1.5}],
    ["delay string",{delay_seconds:"5"}],["telegram type",{telegram:"x"}],["ntfy type",{ntfy:1}],["events array",{events:[]}],["unknown event",{events:{nope:true}}],["event type",{events:{done:"x"}}],
  ])rec("settings rejected "+name,await call("PUT","/api/notifications/settings",body,raw));
  rec("settings partial",await call("PUT","/api/notifications/settings",{events:{jira:false},delay_seconds:0}));
  rec("settings empty patch",await call("PUT","/api/notifications/settings",{}));
  rec("settings read back",await call("GET","/api/notifications/settings"));

  // Feed: empty, argument checks, missing rows.
  rec("feed empty",await call("GET","/api/notifications/feed"));
  for(const query of ["limit=0","limit=1.5","limit=abc","limit=-1","before=abc","before=Infinity","limit=1e1","limit=","before=999"])rec("feed query "+query,await call("GET","/api/notifications/feed?"+query));
  for(const id of ["0","abc","-3","1.5","999"]){rec("feed read "+id,await call("POST","/api/notifications/feed/"+id+"/read"));rec("feed unread "+id,await call("POST","/api/notifications/feed/"+id+"/unread"));}
  rec("feed read-all empty",await call("POST","/api/notifications/feed/read-all"));

  // ntfy: status, validation, server probing, token handling, publishing, removal.
  rec("ntfy default",await call("GET","/api/notifications/ntfy"));
  const ntfyUrl="http://127.0.0.1:"+peer.ntfy;
  for(const [name,body] of [
    ["no body",undefined],["scheme",{server:"ftp://x",topic:"a"}],["credentials",{server:"http://u:p@127.0.0.1:1",topic:"a"}],["topic",{server:ntfyUrl,topic:"a b"}],
    ["topic long",{server:ntfyUrl,topic:"a".repeat(65)}],["token type",{server:ntfyUrl,topic:"a",token:5}],["token space",{server:ntfyUrl,topic:"a",token:"a b"}],
    ["unreachable",{server:"http://127.0.0.1:1",topic:"a"}],["not ntfy",{server:"http://127.0.0.1:"+peer.telegram,topic:"a"}],["bad token",{server:ntfyUrl,topic:"a",token:"bad-token"}],
  ])rec("ntfy rejected "+name,await call("PUT","/api/notifications/ntfy",body));
  rec("ntfy test unset",await call("POST","/api/notifications/ntfy/test"));
  rec("ntfy save",await call("PUT","/api/notifications/ntfy",{server:ntfyUrl+"/",topic:"alerts",token:"good-token"}));
  rec("ntfy keep token",await call("PUT","/api/notifications/ntfy",{server:ntfyUrl,topic:"alerts"}));
  rec("ntfy other server drops token",await call("PUT","/api/notifications/ntfy",{server:"http://localhost:"+peer.ntfy,topic:"alerts"}));
  rec("ntfy get",await call("GET","/api/notifications/ntfy"));
  rec("ntfy restore",await call("PUT","/api/notifications/ntfy",{server:ntfyUrl,topic:"alerts",token:"good-token"}));
  let before=await mark();
  rec("ntfy test",await call("POST","/api/notifications/ntfy/test"));
  rec("ntfy test peer",await since(before));
  rec("ntfy locked",await call("PUT","/api/notifications/ntfy",{server:ntfyUrl,topic:"locked",token:"good-token"}));
  rec("ntfy locked test",await call("POST","/api/notifications/ntfy/test"));
  rec("ntfy locked without token",await call("PUT","/api/notifications/ntfy",{server:ntfyUrl,topic:"locked",token:""}));
  rec("ntfy locked test no token",await call("POST","/api/notifications/ntfy/test"));
  rec("ntfy restore alerts",await call("PUT","/api/notifications/ntfy",{server:ntfyUrl,topic:"alerts",token:"good-token"}));

  // Telegram: bot token, connect link, reading the bot's messages, chats.
  rec("telegram default",await call("GET","/api/notifications/telegram"));
  rec("telegram bot default",await call("GET","/api/settings/telegram"));
  rec("telegram connect without bot",await call("POST","/api/notifications/telegram/connect"));
  rec("telegram test without bot",await call("POST","/api/settings/telegram/test"));
  rec("telegram bad format",await call("PUT","/api/settings/telegram",{bot_token:"abc"}));
  rec("telegram rejected",await call("PUT","/api/settings/telegram",{bot_token:"123456789:"+"B".repeat(27)+"bad"}));
  rec("telegram bot save",await call("PUT","/api/settings/telegram",{bot_token:goodToken}));
  rec("telegram bot saved",await call("GET","/api/settings/telegram"));
  rec("telegram test no chat",await call("POST","/api/settings/telegram/test"));
  rec("telegram status with bot",await call("GET","/api/notifications/telegram"));
  rec("telegram disconnect none",await call("DELETE","/api/notifications/telegram/chats/4242"));
  const push=message=>fetch("http://127.0.0.1:"+peer.telegram+"/__push",{method:"POST",body:JSON.stringify({message_id:1,date:0,...message})});
  const connect=async(chat,from,expectChats)=>{
    const [status,started]=await call("POST","/api/notifications/telegram/connect");
    assert.equal(status,200,JSON.stringify(started));
    const linkToken=new URL(started.data.url).searchParams.get("start");
    await push({chat,from,text:"/start "+linkToken});
    await waitFor(async()=>(await call("GET","/api/notifications/telegram"))[1].data.chats.length===expectChats,"chat "+chat.id+" connected");
    return [started,linkToken];
  };
  const [firstLink,spent]=await connect({id:4242,type:"private"},{id:7,first_name:"Ann",username:"ann"},1);
  rec("telegram link",[200,firstLink]);
  await waitFor(async()=>(await call("GET","/api/notifications/telegram"))[1].data.connect.active===false,"link spent");
  rec("telegram connected",await call("GET","/api/notifications/telegram"));
  // A spent link is answered as expired, but only while some link is open to be read.
  assert.equal((await call("POST","/api/notifications/telegram/connect"))[0],200);
  const beforeExpired=(await sends()).length;
  await push({chat:{id:4242,type:"private"},from:{id:7,first_name:"Ann"},text:"/start "+spent});
  await waitFor(async()=>(await sends()).length>beforeExpired,"expired reply");
  rec("telegram expired reply",(await sends()).slice(beforeExpired));
  rec("telegram status open",await call("GET","/api/notifications/telegram"));
  rec("telegram cancel",await call("DELETE","/api/notifications/telegram/connect"));
  rec("telegram status cancelled",await call("GET","/api/notifications/telegram"));
  await connect({id:13,type:"private"},{id:8,first_name:"Blocked"},2);
  await waitFor(async()=>(await call("GET","/api/notifications/telegram"))[1].data.connect.active===false,"second link spent");
  rec("telegram two chats",await call("GET","/api/notifications/telegram"));
  before=await mark();
  rec("telegram test",await call("POST","/api/settings/telegram/test"));
  rec("telegram test peer",await since(before));

  // The dispatcher, reached the way an extension reaches it.
  const dir="/scratch/ext-"+label;
  mkdirSync(dir);
  writeFileSync(dir+"/package.json",JSON.stringify({name:"notify-fixture",version:"1.0.0",main:"index.ts",ppm:{displayName:"Local Notify"},contributes:{commands:[{command:"notify.run"},{command:"notify.open"}],deepLinkCommands:["notify.open"]}}));
  writeFileSync(dir+"/index.ts",`export function activate(context,api){
    context.subscriptions.push(api.commands.registerCommand("notify.run",async op=>{
      try{return {ok:true,result:await api.ppm.notify(op)};}catch(e){return {ok:false,code:e.code,message:e.message};}
    }));
    context.subscriptions.push(api.commands.registerCommand("notify.open",async()=>true));
  }`);
  assert.equal((await call("POST","/api/projects",{name:"tree",path:dir}))[0],201);
  assert.equal((await call("POST","/api/extensions/dev-link",{path:dir}))[0],201);
  await waitFor(async()=>(await call("GET","/api/extensions/notify-fixture"))[1]?.data?.activated===true,"extension activation");
  const run=async op=>(await call("POST","/api/extensions/commands/execute",{command:"notify.run",args:[op]}))[1].data.result;
  const session=(await call("POST","/api/project/tree/chat/sessions",{providerId:"claude",title:"Linked chat"}))[1].data.id;
  const frames=[];
  const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/global?token="+encodeURIComponent(token));
  ws.onmessage=e=>frames.push(JSON.parse(e.data));
  await waitFor(()=>frames.some(f=>f.type==="global_ready"),"global socket");
  try{
    rec("notify extension off",await call("PUT","/api/notifications/settings",{events:{extension:false}}));
    before=await mark();
    rec("notify off",await run({title:"hello",body:"first"}));
    rec("notify off peers",await since(before));
    rec("feed after off",await call("GET","/api/notifications/feed"));
    await call("PUT","/api/notifications/settings",{events:{extension:true},delay_seconds:0});
    // TypeScript's delivery can outlast the 2 s answer window (it probes for Tailscale first), so "sent" and
    // "queued" are both right; what matters is what the peers receive, once the expected count has arrived.
    const stage=async(name,op,expect={ntfy:1,telegram:2})=>{
      const start=await mark();
      const answer=await run(op);
      assert(answer.ok && ["sent","queued"].includes(answer.result),label+" "+name+" answered "+JSON.stringify(answer));
      await waitFor(async()=>{const now=await mark();return now.ntfy-start.ntfy>=expect.ntfy && now.telegram-start.telegram>=expect.telegram;},name+" delivery",10000);
      await sleep(400);
      const delta=await since(start);
      assert.equal(delta.ntfy.length,expect.ntfy,label+" "+name+" ntfy count");
      assert.equal(delta.telegram.length,expect.telegram,label+" "+name+" telegram count");
      rec(name,{ok:true});
      rec(name+" peers",delta);
    };
    await stage("notify plain",{title:"hello",body:"line <b> & \"quoted\""});
    await stage("notify project",{title:"project",body:"b",projectName:"tree"});
    await stage("notify session",{title:"session",body:"b",sessionId:session});
    await stage("notify open command",{title:"open",body:"b",projectName:"tree",open:{command:"notify.open",args:["a",1,true,null]}});
    await stage("notify open view",{title:"view",body:"b",open:{view:"notify.open"}});
    await stage("notify path",{title:"path",body:"",path:"/project/tree/design/x?y=1"});
    await stage("notify unicode",{title:"héllo ✓ 😀",body:"b".repeat(1000)});
    await stage("notify emoji title at the limit",{title:"😀".repeat(60),body:"b"});
    for(const [name,op] of [
      ["empty title",{title:"",body:"b"}],["long title",{title:"t".repeat(121),body:"b"}],["emoji title long",{title:"😀".repeat(61),body:"b"}],
      ["no body",{title:"t"}],["long body",{title:"t",body:"b".repeat(1001)}],["unknown session",{title:"t",body:"b",sessionId:"nope"}],["empty session",{title:"t",body:"b",sessionId:""}],
      ["unknown project",{title:"t",body:"b",projectName:"ghost"}],["empty project",{title:"t",body:"b",projectName:""}],["session and path",{title:"t",body:"b",sessionId:session,path:"/x"}],
      ["open and path",{title:"t",body:"b",path:"/x",open:{view:"notify.open"}}],["path relative",{title:"t",body:"b",path:"x"}],["path protocol relative",{title:"t",body:"b",path:"//x"}],
      ["open undeclared",{title:"t",body:"b",open:{command:"notify.run"}}],["open both",{title:"t",body:"b",open:{command:"notify.open",view:"notify.open"}}],["open neither",{title:"t",body:"b",open:{}}],
      ["open bad id",{title:"t",body:"b",open:{view:"a b"}}],["open args object",{title:"t",body:"b",open:{command:"notify.open",args:[{}]}}],["open args many",{title:"t",body:"b",open:{command:"notify.open",args:[1,2,3,4,5,6,7,8,9]}}],
      ["open args view",{title:"t",body:"b",open:{view:"notify.open",args:[]}}],["open args big",{title:"t",body:"b",open:{command:"notify.open",args:["x".repeat(1100)]}}],["open string",{title:"t",body:"b",open:"x"}],
    ])rec("notify refused "+name,await run(op));
    const afterRefusals=await mark();
    rec("notify refusals sent nothing",afterRefusals);
    // Feed pages and read state over what was recorded.
    rec("feed list",await call("GET","/api/notifications/feed"));
    const first=await call("GET","/api/notifications/feed?limit=3");
    rec("feed page 1",first);
    rec("feed page 2",await call("GET","/api/notifications/feed?limit=3&before="+first[1].data.rows[2].id));
    rec("feed read",await call("POST","/api/notifications/feed/"+first[1].data.rows[0].id+"/read"));
    rec("feed unread again",await call("POST","/api/notifications/feed/"+first[1].data.rows[0].id+"/unread"));
    rec("feed read-all",await call("POST","/api/notifications/feed/read-all"));
    rec("feed all read",await call("GET","/api/notifications/feed?limit=2"));
    rec("feed frames",frames.filter(f=>f.type.startsWith("notifications:")).map(f=>f.type).filter((t,i,a)=>i===0||t!==a[i-1]));
    // Delay: a short one answers "sent" once it elapsed; a long one answers "queued" and sends in the background.
    await call("PUT","/api/notifications/settings",{delay_seconds:1});
    {
      // A delivery that lands just after the 2 s answer window reads "queued", so either answer is right.
      const start=await mark();
      const answer=await run({title:"slow",body:"b"});
      assert(answer.ok && ["sent","queued"].includes(answer.result),label+" answered "+JSON.stringify(answer));
      await waitFor(async()=>(await mark()).ntfy>start.ntfy,"the 1 s notification");
      rec("notify delayed 1s",{ok:true});
      rec("notify delayed 1s peers",await since(start));
    }
    await call("PUT","/api/notifications/settings",{delay_seconds:3});
    const start=await mark();
    const began=Date.now();
    rec("notify delayed 3s",await run({title:"slower",body:"b"}));
    const answered=Date.now()-began;
    assert(answered>=1500 && answered<3000,label+" answered the delayed notification after "+answered+" ms");
    assert.deepEqual(await mark(),start,label+" sent the delayed notification "+(Date.now()-began)+" ms in, before its delay ended");
    await waitFor(async()=>(await mark()).ntfy>start.ntfy,"the queued notification",6000);
    rec("notify delayed 3s peers",await since(start));
    await call("PUT","/api/notifications/settings",{delay_seconds:0});
    // Channels switched off.
    await call("PUT","/api/notifications/settings",{telegram:false});
    await stage("notify telegram off",{title:"no telegram",body:"b"},{ntfy:1,telegram:0});
    await call("PUT","/api/notifications/settings",{telegram:true,ntfy:false});
    await stage("notify ntfy off",{title:"no ntfy",body:"b"},{ntfy:0,telegram:2});
    await call("PUT","/api/notifications/settings",{ntfy:true});
    rec("telegram remove blocked",await call("DELETE","/api/notifications/telegram/chats/13"));
    rec("telegram remove again",await call("DELETE","/api/notifications/telegram/chats/13"));
    rec("ntfy delete",await call("DELETE","/api/notifications/ntfy"));
    await stage("notify without ntfy",{title:"unset",body:"b"},{ntfy:0,telegram:1});
    rec("settings end",await call("GET","/api/notifications/settings"));
    rec("feed end",await call("GET","/api/notifications/feed?limit=200"));
  }finally{ws.close();}
  return log;
}

const logs={};
for(const [label,port,home,file,query] of servers){
  assert(home.startsWith("/scratch/"));
  const db=new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(query).get();
  db.close();
  logs[label]=await scenario(label,port,token,peers[label]);
  console.log("RAN notification scenario",label,port,logs[label].length,"steps");
}
assert.equal(logs.rust.length,logs.ts.length,"both servers ran the same steps");
const failures=[];
logs.rust.forEach(([name,rust],i)=>{
  const [tsName,ts]=logs.ts[i];
  assert.equal(name,tsName);
  try{assert.deepEqual(rust,ts);}catch{failures.push(name+"\n  rust "+JSON.stringify(rust)+"\n  ts   "+JSON.stringify(ts));}
});
if(failures.length){console.error(failures.length+" differing step(s):\n"+failures.join("\n"));process.exit(1);}
console.log("PASS notifications settings, feed, ntfy, Telegram connect and delivery, and ppm.notify dispatch match the reference");
