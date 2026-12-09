// Paired notification contract: the same requests against Rust (8343) and TypeScript (8345), each with its
// own disposable ntfy and Telegram peers (tests/e2e/fixtures/notification-peers.ts). Both transcripts are
// normalised (clock values, ports, generated ids and link tokens) and must be identical, step by step.
import assert from "node:assert/strict";
import {Database} from "bun:sqlite";
import {mkdirSync,readFileSync,writeFileSync} from "node:fs";
import {createECDH,generateKeyPairSync,randomBytes} from "node:crypto";
import {b64,openWebPush,receiver as webPushReceiver} from "./web-push-open.mjs";

const peers=JSON.parse(readFileSync("/scratch/peers.json","utf8"));
const goodToken="123456789:"+"A".repeat(35);
const rsPort=Number(process.env.PPM_RS_PORT||8343);
const tsPort=Number(process.env.PPM_TS_PORT||8345);
const servers=[
  ["rust",rsPort,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
  ["ts",tsPort,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
];
const norm=value=>JSON.parse(JSON.stringify(value)
  .replace(/localhost:\d+/g,"localhost:PORT")
  .replace(/127\.0\.0\.1:\d+/g,"127.0.0.1:PEER")
  .replace(/(Could not reach http:\/\/127\.0\.0\.1:PEER): [^"]*"/g,'$1: <network error>"')
  .replace(/"(createdAt|expiresAt|lastSuccessAt)":\d+/g,'"$1":"T"')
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
  // Same bot id on the Assistant's Telegram bot reports sharedWithPPMBot=true; another bot or clearing clears it.
  rec("assistant bot same as notify",await call("PUT","/api/settings/clawbot/telegram",{bot_token:"123456789:"+"C".repeat(35)}));
  rec("telegram status shared true",await call("GET","/api/notifications/telegram"));
  rec("assistant bot different",await call("PUT","/api/settings/clawbot/telegram",{bot_token:"987654321:"+"D".repeat(35)}));
  rec("telegram status shared false",await call("GET","/api/notifications/telegram"));
  rec("assistant bot cleared",await call("PUT","/api/settings/clawbot/telegram",{bot_token:""}));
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
  // ppm.notify answers with the outcome when it is known inside 2 s and "queued" while delivery is still outstanding.
  // A delivery that is not delayed is known at once on this server (Rust must say "sent"); the reference may spend
  // longer on its first delivery (it looks for Tailscale), and then it must answer "queued" at the window, not early.
  // Either way the answer is judged against the clock and what the peers then receive, never merely "sent or queued".
  const notified=async(name,op)=>{
    const began=Date.now();
    const answer=await run(op);
    const took=Date.now()-began;
    assert(answer.ok,label+" "+name+" answered "+JSON.stringify(answer));
    if(label==="rust")assert.equal(answer.result,"sent",label+" "+name+" took "+took+" ms");
    else assert(answer.result==="sent"?took<2100:answer.result==="queued"&&took>=1900,label+" "+name+" answered "+JSON.stringify(answer)+" after "+took+" ms");
    return answer;
  };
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
    // See `notified` above: the answer is judged against the clock, and the peers decide what was delivered.
    const stage=async(name,op,expect={ntfy:1,telegram:2})=>{
      const start=await mark();
      await notified(name,op);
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
      // 1 s of delay, then delivery: the outcome is known inside the 2 s window.
      const start=await mark();
      await notified("1 s delay",{title:"slow",body:"b"});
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

    // ---- Web Push and Firebase, through the same dispatcher. The other channels are off so only push is counted.
    await call("PUT","/api/notifications/settings",{telegram:false,ntfy:false,delay_seconds:0});
    const pushPeer="https://127.0.0.1:"+peer.push, fcmPeer="http://127.0.0.1:"+peer.fcm;
    const peerPost=async(url,body)=>assert.equal((await fetch(url,{method:"POST",body:JSON.stringify(body)})).status,200);
    const pushSeen=async()=>(await fetch(pushPeer+"/__requests")).json();
    const fcmSeen=async()=>(await fetch(fcmPeer+"/__requests")).json();
    // Network failures read differently in each runtime; everything else a device reports is compared as it is.
    const known=/^(\d{3}\b|Subscribed with an old key|Firebase |payload is )/;
    const mask=v=>JSON.parse(JSON.stringify(v,(k,x)=>k==="lastError"&&typeof x==="string"&&!known.test(x)?"<network error>":x));
    const recd=(name,v)=>rec(name,mask(v));
    const devices=async()=>(await call("GET","/api/notifications/push"))[1].data.devices;
    const keyOf=value=>{const raw=Buffer.from(value,"base64url");assert(raw.length===65&&raw[0]===4);return "<65-byte P-256 key>";};

    const status=await call("GET","/api/notifications/push");
    const vapidPublic=status[1].data.publicKey;
    recd("push status empty",[status[0],{...status[1],data:{...status[1].data,publicKey:keyOf(vapidPublic)}}]);
    assert.equal((await call("GET","/api/notifications/push"))[1].data.publicKey,vapidPublic,label+" kept its VAPID key");
    await peerPost(pushPeer+"/__vapid",{publicKey:vapidPublic});

    const receiver=createECDH("prime256v1");receiver.generateKeys();
    const auth=randomBytes(16);
    const p256dh=receiver.getPublicKey().toString("base64url"), authKey=auth.toString("base64url");
    await peerPost(pushPeer+"/__register",{name:"phone",d:receiver.getPrivateKey().toString("base64url"),auth:authKey});
    const origin="https://ppm.example";
    const sub=(name,extra={})=>({kind:"webpush",origin,label:name,subscription:{endpoint:pushPeer+"/push/"+name,keys:{p256dh,auth:authKey}},...extra});
    for(const [name,body,raw] of [
      ["none",undefined,"null"],["bad json",undefined,"{"],["no subscription",{origin}],["endpoint number",{origin,subscription:{endpoint:1}}],
      ["endpoint long",{origin,subscription:{endpoint:"https://x/"+"a".repeat(2050),keys:{p256dh,auth:authKey}}}],["endpoint junk",{origin,subscription:{endpoint:"nope",keys:{p256dh,auth:authKey}}}],
      ["endpoint http",{origin,subscription:{endpoint:"http://x/y",keys:{p256dh,auth:authKey}}}],["p256dh missing",{origin,subscription:{endpoint:"https://x/y",keys:{auth:authKey}}}],
      ["p256dh short",{origin,subscription:{endpoint:"https://x/y",keys:{p256dh:"AAAA",auth:authKey}}}],
      ["p256dh compressed",{origin,subscription:{endpoint:"https://x/y",keys:{p256dh:Buffer.concat([Buffer.from([3]),Buffer.alloc(64)]).toString("base64url"),auth:authKey}}}],
      ["auth short",{origin,subscription:{endpoint:"https://x/y",keys:{p256dh,auth:"AAAA"}}}],["auth number",{origin,subscription:{endpoint:"https://x/y",keys:{p256dh,auth:5}}}],
      ["no origin",{subscription:sub("a").subscription}],["origin ftp",{origin:"ftp://x",subscription:sub("a").subscription}],["origin junk",{origin:"nope",subscription:sub("a").subscription}],
      ["kind unknown",{kind:"sms",origin,subscription:sub("a").subscription}],["kind null",{kind:null,origin,subscription:sub("a").subscription}],
      ["fcm none",{kind:"fcm"}],["fcm short",{kind:"fcm",token:"short"}],["fcm space",{kind:"fcm",token:"a token with spaces in it"}],["fcm device type",{kind:"fcm",token:"t".repeat(30),deviceId:5}],
    ])recd("push subscribe rejected "+name,await call("POST","/api/notifications/push/subscribe",body,raw));
    for(const [name,body,raw] of [["none",undefined,"null"],["empty",{}],["blanks",{endpoint:"",id:"",token:""}],["numbers",{id:5}],["unknown",{id:"nope"}],["unknown endpoint",{endpoint:"https://nope/x"}]])
      recd("push unsubscribe "+name,await call("POST","/api/notifications/push/unsubscribe",body,raw));
    recd("push test nobody",await call("POST","/api/notifications/push/test"));
    recd("push test unknown device",await call("POST","/api/notifications/push/test",{id:"nope"}));
    recd("push test blank id",await call("POST","/api/notifications/push/test",{id:""}));

    // Subscribing: trimmed and capped labels, a refreshed endpoint keeps its row, an origin is reduced to scheme and host.
    recd("push subscribe phone",await call("POST","/api/notifications/push/subscribe",sub("phone",{label:"  Pixel browser  ",origin:origin+"/some/page?x=1"})));
    recd("push subscribe blank label",await call("POST","/api/notifications/push/subscribe",sub("phoneblank",{label:"   "})));
    recd("push subscribe long label",await call("POST","/api/notifications/push/subscribe",sub("phonelong",{label:"é".repeat(100)})));
    recd("push subscribe again",await call("POST","/api/notifications/push/subscribe",sub("phone",{label:"Pixel browser"})));
    for(const name of ["phonegone","phonemissing","phonebusy","phonebroken","phoneredirect"])assert.equal((await call("POST","/api/notifications/push/subscribe",sub(name)))[0],200);
    // Literal brackets and braces in a URL are not a glob: one request each, the query reaching the peer as written.
    assert.equal((await call("POST","/api/notifications/push/subscribe",{...sub("phonebrackets"),subscription:{endpoint:pushPeer+"/push/phonebrackets?q[1-3]={a,b}&r[]=1",keys:{p256dh,auth:authKey}}}))[0],200);
    assert.equal((await call("POST","/api/notifications/push/subscribe",{...sub("down"),subscription:{endpoint:"https://127.0.0.1:1/push/down",keys:{p256dh,auth:authKey}}}))[0],200);
    assert.equal((await call("POST","/api/notifications/push/unsubscribe",{endpoint:pushPeer+"/push/phoneblank"}))[1].data.removed,true);
    const longId=(await devices()).find(d=>d.endpoint.endsWith("/phonelong")).id;
    assert.equal((await call("POST","/api/notifications/push/unsubscribe",{id:longId}))[1].data.removed,true);
    const order=(await devices()).map(d=>d.label);
    rec("push devices newest first",order);

    // One event reaches every device; the dead ones are forgotten, the failing ones say why.
    const pushStage=async(name,op,expectedRequests)=>{
      const before=(await pushSeen()).length;
      await notified(name,op);
      await waitFor(async()=>(await pushSeen()).length-before>=expectedRequests,name+" push delivery",10000);
      await sleep(600);
      const got=(await pushSeen()).slice(before);
      assert.equal(got.length,expectedRequests,label+" "+name+" push requests");
      recd(name,{ok:true});
      recd(name+" peer",got.sort((a,b)=>a.name.localeCompare(b.name)));
    };
    await pushStage("push plain",{title:"hello",body:"line <b> & \"q\"",projectName:"tree"},7);
    recd("push devices after",await devices());
    await pushStage("push session",{title:"session",body:"b",sessionId:session},5);
    await pushStage("push open command",{title:"open",body:"b",projectName:"tree",open:{command:"notify.open",args:["a",1]}},5);
    await pushStage("push unicode",{title:"héllo ✓ 😀",body:"あ".repeat(1000)},5);

    // The test button.
    const phoneId=(await devices()).find(d=>d.endpoint.endsWith("/phone")).id;
    const beforeTest=(await pushSeen()).length;
    recd("push test one",await call("POST","/api/notifications/push/test",{id:phoneId}));
    recd("push test one peer",(await pushSeen()).slice(beforeTest));
    const busyId=(await devices()).find(d=>d.endpoint.endsWith("/phonebusy")).id;
    recd("push test failing device",await call("POST","/api/notifications/push/test",{id:busyId}));
    recd("push test all",await call("POST","/api/notifications/push/test"));
    assert.equal((await call("POST","/api/notifications/push/subscribe",sub("phonegone")))[0],200);
    const goneId=(await devices()).find(d=>d.endpoint.endsWith("/phonegone")).id;
    recd("push test dead device",await call("POST","/api/notifications/push/test",{id:goneId}));
    recd("push test dead device again",await call("POST","/api/notifications/push/test",{id:goneId}));

    // A device subscribed with another VAPID key is skipped, not sent to.
    {
      const home=label==="rust"?[process.env.PPM_RS_HOME,"ppm-rs.db","settings"]:[process.env.PPM_HOME,"ppm.db","config"];
      const db=new Database(home[0]+"/"+home[1]);
      const row=db.query("SELECT value FROM "+home[2]+" WHERE key='web_push_subscriptions'").get();
      const list=JSON.parse(row.value);
      list.find(d=>d.endpoint.endsWith("/phone")).vapidKey="old";
      db.query("UPDATE "+home[2]+" SET value=?1 WHERE key='web_push_subscriptions'").run(JSON.stringify(list));
      db.close();
      const before=(await pushSeen()).length;
      recd("push old key test",await call("POST","/api/notifications/push/test",{id:phoneId}));
      recd("push old key device",(await devices()).find(d=>d.id===phoneId));
      assert.equal((await pushSeen()).length,before,label+" sent to a device with an old key");
    }
    for(const d of await devices())assert.equal((await call("POST","/api/notifications/push/unsubscribe",{id:d.id}))[1].data.removed,true);

    // ---- Firebase for the Android app.
    recd("fcm status empty",await call("GET","/api/notifications/fcm"));
    const gs=(project,pkg="dev.ohmyoops.ppm")=>({project_info:{project_id:project,project_number:"4242",storage_bucket:project+".appspot.com"},client:[{client_info:{mobilesdk_app_id:"1:4242:android:abc",android_client_info:{package_name:pkg}},api_key:[{current_key:"AIza-public"}]}]});
    const pair=generateKeyPairSync("rsa",{modulusLength:2048});
    const pem=pair.privateKey.export({type:"pkcs8",format:"pem"});
    await peerPost(fcmPeer+"/__config",{publicKeyPem:pair.publicKey.export({type:"spki",format:"pem"})});
    const account=(extra={})=>({type:"service_account",project_id:"proj-1",client_email:"ppm@proj-1.example",private_key:pem,private_key_id:"kid-1",...extra});
    for(const [name,body,raw] of [
      ["none",undefined,"null"],["bad json",undefined,"{"],["empty",{}],["array",[]],["only google",{googleServices:gs("proj-1")}],["only account",{serviceAccount:account()}],
      ["google text bad",{googleServices:"{",serviceAccount:account()}],["google number",{googleServices:3,serviceAccount:account()}],["google null",{googleServices:null}],["account null",{serviceAccount:null}],
      ["google huge",{googleServices:"x".repeat(262145),serviceAccount:account()}],["google no project",{googleServices:{},serviceAccount:account()}],["wrong package",{googleServices:gs("proj-1","other.app"),serviceAccount:account()}],
      ["account type",{googleServices:gs("proj-1"),serviceAccount:account({type:"user"})}],["account no email",{googleServices:gs("proj-1"),serviceAccount:account({client_email:" "})}],
      ["account bad key",{googleServices:gs("proj-1"),serviceAccount:account({private_key:"nope"})}],["account rsa pem",{googleServices:gs("proj-1"),serviceAccount:account({private_key:pem.replace("PRIVATE KEY","RSA PRIVATE KEY")})}],
      ["different projects",{googleServices:gs("proj-2"),serviceAccount:account()}],
    ])recd("fcm rejected "+name,await call("PUT","/api/notifications/fcm",body,raw));
    recd("fcm save objects",await call("PUT","/api/notifications/fcm",{googleServices:gs("proj-1"),serviceAccount:account()}));
    recd("fcm save text",await call("PUT","/api/notifications/fcm",{googleServices:JSON.stringify(gs("proj-1")),serviceAccount:JSON.stringify(account({private_key:pem.replace(/\n/g,"\\n")}))}));
    recd("fcm get",await call("GET","/api/notifications/fcm"));
    recd("fcm keep account",await call("PUT","/api/notifications/fcm",{googleServices:gs("proj-1")}));
    recd("fcm keep google",await call("PUT","/api/notifications/fcm",{serviceAccount:account()}));
    recd("fcm mismatch with saved",await call("PUT","/api/notifications/fcm",{googleServices:gs("proj-9")}));

    const fcmToken=name=>name+"-"+"t".repeat(40);
    const fcmNames=["ok","gone","badtoken","badother","down","mixed"];
    // The Pixel 7 sends its Web Push keys with its token (ppm/94). TypeScript on this pin ignores them and sends plain JSON to every
    // device; ppm-rs encrypts `data.ppm` for it and sends the others a push with no content (docs/deviations.md).
    const pixelKeys=(()=>{const k=createECDH("prime256v1");k.generateKeys();const auth=randomBytes(16).toString("base64url");
      return {wire:{p256dh:k.getPublicKey().toString("base64url"),auth},open:webPushReceiver(k.getPrivateKey().toString("base64url"),k.getPublicKey().toString("base64url"),auth)};})();
    for(const name of fcmNames)assert.equal((await call("POST","/api/notifications/push/subscribe",{kind:"fcm",token:fcmToken(name),label:name==="ok"?"  Pixel 7 ":undefined,origin:name==="ok"?"https://ppm.example/x":undefined,keys:name==="ok"?pixelKeys.wire:undefined}))[0],200);
    // Keys that are there must be good. Only ppm-rs checks them: the pinned TypeScript stores the device and drops the keys.
    if(label==="rust")for(const keys of [{p256dh:"x",auth:pixelKeys.wire.auth},{p256dh:pixelKeys.wire.p256dh,auth:"y"},{auth:pixelKeys.wire.auth},"keys"]){
      const [status,body]=await call("POST","/api/notifications/push/subscribe",{kind:"fcm",token:fcmToken("badkeys"),keys});
      assert.equal(status,400,label+" bad keys "+JSON.stringify(keys)+" "+JSON.stringify(body));
    }
    const phone=(await devices()).find(d=>d.label==="Pixel 7");
    recd("fcm devices",await devices());
    recd("fcm resubscribe replaces",await call("POST","/api/notifications/push/subscribe",{kind:"fcm",token:fcmToken("ok")+"2",deviceId:phone.id,label:"Pixel 7",origin:"https://ppm.example",keys:pixelKeys.wire}));
    assert.equal((await devices()).length,fcmNames.length,label+" kept one row per device");
    // What the device would read from one send, with only what both servers do alike left to compare. The Pixel 7 is the
    // device with keys: ppm-rs hands it `data.ppm` encrypted (opened here with the Pixel's own key), TypeScript plain, and the
    // payloads must be the same. Every other device is keyless: TypeScript plain, ppm-rs no content, and never plain.
    const pixelTokens=[fcmToken("ok"),fcmToken("ok")+"2"];
    const fcmView=(stage,send)=>{
      if(!send.data)return send;
      const {data,...rest}=send, keyed=pixelTokens.includes(send.token);
      let payload=null;
      if(label==="ts"){assert(data.ppm&&typeof data.ppm.title==="string",label+" "+stage+" plain payload");payload=data.ppm;}
      else if(keyed){
        assert.deepEqual(data.keys,["ppm"],label+" "+stage+" keyed device gets data.ppm only");
        assert(data.ppmBytes<=3500,label+" "+stage+" data.ppm is "+data.ppmBytes+" bytes");
        payload=JSON.parse(openWebPush(b64(data.raw),pixelKeys.open).toString("utf8"));
      }else{
        assert.deepEqual(data.keys,["generic"],label+" "+stage+" keyless device gets a push with no content");
        assert.equal(data.ppm,null);assert(!JSON.stringify(send).includes("hello"),label+" "+stage+" leaks no text");
      }
      // A cut payload is cut at the encrypted budget on ppm-rs and at the plain one on TypeScript: only that it was cut compares.
      return {...rest,data:!keyed?"(no readable content)":stage==="fcm cut data"?{title:typeof payload.title,body:typeof payload.body,url:payload.url}:{payload}};
    };
    const fcmStage=async(name,op,expectedSends,expectedTokens)=>{
      const before=(await fcmSeen()).sends.length, tokensBefore=(await fcmSeen()).tokens.length;
      await notified(name,op);
      await waitFor(async()=>(await fcmSeen()).sends.length-before>=expectedSends,name+" firebase delivery",10000);
      await sleep(600);
      const seen=await fcmSeen();
      assert.equal(seen.sends.length-before,expectedSends,label+" "+name+" sends");
      assert.equal(seen.tokens.length-tokensBefore,expectedTokens,label+" "+name+" sign-ins");
      recd(name,{ok:true});
      recd(name+" sends",seen.sends.slice(before).sort((a,b)=>a.token.localeCompare(b.token)).map(send=>fcmView(name,send)));
      recd(name+" sign-ins",seen.tokens.slice(tokensBefore));
    };
    await fcmStage("fcm plain",{title:"hello",body:"b",projectName:"tree"},6,1);
    recd("fcm devices after",await devices());
    await fcmStage("fcm cached sign-in",{title:"again",body:"b"},4,0);
    await fcmStage("fcm cut data",{title:"あ".repeat(120),body:"あ".repeat(1000),sessionId:session},4,0);
    recd("fcm test one",await call("POST","/api/notifications/push/test",{id:(await devices()).find(d=>d.label==="Pixel 7").id}));
    recd("fcm test failing",await call("POST","/api/notifications/push/test",{id:(await devices()).find(d=>d.lastError==="Firebase answered 503 UNAVAILABLE").id}));
    // A rejected access token is dropped, and the next send signs in again.
    await fetch(fcmPeer+"/__revoke");
    await fcmStage("fcm after revoke",{title:"revoked",body:"b"},4,0);
    await fcmStage("fcm signs in again",{title:"again",body:"b"},4,1);
    // A short-lived token is renewed on every send; a refused sign-in is reported without the reason.
    recd("fcm short-lived account",await call("PUT","/api/notifications/fcm",{serviceAccount:account({client_email:"short@proj-1.example"})}));
    await fcmStage("fcm short one",{title:"s1",body:"b"},4,1);
    await fcmStage("fcm short two",{title:"s2",body:"b"},4,1);
    recd("fcm denied account",await call("PUT","/api/notifications/fcm",{serviceAccount:account({client_email:"denied@proj-1.example"})}));
    {
      const before=(await fcmSeen()).tokens.length;
      assert((await run({title:"denied",body:"b"})).ok);
      await waitFor(async()=>(await fcmSeen()).tokens.length>before,"the refused sign-in",10000);
      await sleep(600);
      recd("fcm denied devices",await devices());
    }
    recd("fcm forget project",await call("DELETE","/api/notifications/fcm"));
    recd("fcm status after forget",await call("GET","/api/notifications/fcm"));
    recd("fcm test unconfigured",await call("POST","/api/notifications/push/test",{id:(await devices())[0].id}));
    recd("fcm devices remain",await devices());
    await call("PUT","/api/notifications/settings",{telegram:true,ntfy:true});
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
