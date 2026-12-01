// Paired contract for the Assistant's Telegram bridge: the reading loop, who may talk, the commands, the buttons,
// the offset and what Settings says when Telegram refuses a second reader. Each server reads its own disposable Bot
// API peer (tests/e2e/fixtures/telegram-bridge-peer.ts). Nothing here reaches the chat engine: a message that would
// open a conversation needs a model, which has its own contracts.
import assert from "node:assert/strict";
import {Database} from "bun:sqlite";
import {readFileSync} from "node:fs";

const peers=JSON.parse(readFileSync("/scratch/peers.json","utf8"));
const good="123456789:"+"A".repeat(35);
const servers=[
  ["ts",Number(process.env.PPM_REF_PORT),process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  ["rust",Number(process.env.PPM_RS_PORT),process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
];
const norm=value=>JSON.parse(JSON.stringify(value)
  .replace(/"callback_data":"a:[A-Za-z0-9_-]+"/g,'"callback_data":"a:CODE"')
  .replace(/start=[A-Za-z0-9_-]{16,}/g,"start=TOKEN")
  .replace(/"created_at":\d+/g,'"created_at":"T"'));
const sleep=ms=>new Promise(r=>setTimeout(r,ms));
async function waitFor(check,what,ms=15000){
  const end=Date.now()+ms;
  while(Date.now()<end){if(await check())return;await sleep(50);}
  throw Error("timed out waiting for "+what);
}

async function scenario(label,port,token,peer){
  const log=[];
  const base="http://127.0.0.1:"+port;
  const headers={Authorization:"Bearer "+token,"Content-Type":"application/json"};
  const call=async(method,path,body)=>{
    const response=await fetch(base+path,{method,headers,body:body===undefined?undefined:JSON.stringify(body)});
    let json=null;try{json=await response.json();}catch{}
    return [response.status,json];
  };
  const rec=(name,value)=>log.push([name,norm(value)]);
  const api="http://127.0.0.1:"+peer.telegram;
  const requests=async()=>(await (await fetch(api+"/__requests")).json());
  const outgoing=async()=>(await requests()).filter(r=>r.method!=="getUpdates");
  const push=message=>fetch(api+"/__push",{method:"POST",body:JSON.stringify(message)}).then(r=>r.json());
  const press=data=>fetch(api+"/__push_callback",{method:"POST",body:JSON.stringify(data)}).then(r=>r.json());
  const script=(method,answers)=>fetch(api+"/__script",{method:"POST",body:JSON.stringify({method,answers})});
  let seenCalls=0;
  /** The next `count` Bot API calls (not polls) the server made, in a stable order. */
  const next=async(count,what)=>{
    await waitFor(async()=>(await outgoing()).length>=seenCalls+count,what);
    await sleep(150);
    const all=await outgoing();
    assert.equal(all.length,seenCalls+count,what+": "+JSON.stringify(all.slice(seenCalls)));
    const got=all.slice(seenCalls);seenCalls=all.length;
    return got.map(c=>JSON.stringify([c.method,c.body])).sort().map(s=>JSON.parse(s));
  };
  const quiet=async(ms=400)=>{await sleep(ms);assert.equal((await outgoing()).length,seenCalls,"nothing more was sent");};
  const owner={id:7,first_name:"Ann",username:"ann"};
  const privateChat={id:7,type:"private"};

  // The bot and the switch: the reader starts, tells Telegram its commands, and says so in Settings.
  assert.equal((await call("PUT","/api/settings/clawbot/telegram",{bot_token:good}))[0],200);
  seenCalls=(await outgoing()).length; // the token check of the PUT above is not the bridge's
  rec("start before switch",await call("GET","/api/assistant/telegram"));
  assert.equal((await call("PUT","/api/settings/clawbot",{enabled:true,debounce_ms:50}))[0],200);
  await waitFor(async()=>(await call("GET","/api/assistant/telegram"))[1].data.running===true,"the bridge to run");
  rec("running",await call("GET","/api/assistant/telegram"));
  rec("commands menu",await next(1,"setMyCommands"));

  // Someone who is not connected is told so once, and nothing reaches the Assistant.
  await push({chat:{id:31,type:"private"},from:{id:31,first_name:"Eve"},text:"hello"});
  rec("stranger",await next(1,"stranger refusal"));
  await push({chat:{id:31,type:"private"},from:{id:31,first_name:"Eve"},text:"hello again"});
  await quiet();
  await push({chat:{id:-100,type:"group"},from:{id:31,first_name:"Eve"},text:"/help"});
  rec("group",await next(1,"group refusal"));

  // Connecting through the one-time link.
  const [status,started]=await call("POST","/api/settings/clawbot/telegram/connect");
  assert.equal(status,200);
  const linkToken=/start=([A-Za-z0-9_-]+)/.exec(started.data.url)[1];
  await push({chat:privateChat,from:owner,text:"/start "+linkToken});
  rec("connected",await next(1,"connect reply"));
  rec("chats",await call("GET","/api/assistant/telegram"));

  // The person who connected is the only one who may talk.
  await push({chat:privateChat,from:{id:8,first_name:"Mallory"},text:"/help"});
  rec("wrong user",await next(1,"wrong user refusal"));

  // Commands.
  for(const text of ["/help","/start","/help@fixture_bot","/bogus <b>","/new gemini","/stop","/status","/sessions","/quiet zz","/quiet on","/quiet off"]){
    await push({chat:privateChat,from:owner,text});
    rec("command "+text,await next(1,text));
  }

  // The quiet button: pressing it answers the press, takes the buttons away and says the new state.
  await push({chat:privateChat,from:owner,text:"/quiet"});
  const asked=await next(1,"/quiet");
  rec("command /quiet",asked);
  const quietSent=(await outgoing()).filter(c=>c.method==="sendMessage").at(-1);
  const code=quietSent.body.reply_markup.inline_keyboard[0][0].callback_data;
  await press({from:owner,data:code,message:{message_id:600,chat:privateChat}});
  rec("button pressed",await next(3,"quiet button"));
  await press({from:owner,data:code,message:{message_id:600,chat:privateChat}});
  rec("button pressed again",await next(1,"stale button"));
  await press({from:owner,data:"a:forged",message:{message_id:600,chat:privateChat}});
  rec("button forged",await next(1,"forged button"));
  await press({from:{id:8},data:code,message:{message_id:600,chat:privateChat}});
  rec("button by a stranger",await next(1,"stranger button"));
  rec("config after quiet",await call("GET","/api/settings/clawbot"));

  // A message that would open a conversation needs the chat engine and is left to its own contracts.
  const old=await push({chat:privateChat,from:owner,text:"/help"});
  rec("last command",await next(1,"last command"));

  // The offset moves past what was handled, and never past what was not.
  await sleep(300);
  const polls=(await requests()).filter(r=>r.method==="getUpdates");
  const pushed=old.update_id;
  rec("offset never ahead of the pushes",polls.every(p=>p.offset<=pushed+1));
  await waitFor(async()=>(await requests()).filter(r=>r.method==="getUpdates").at(-1).offset===pushed+1,"the offset to move past the last update");
  rec("offset moved past the last update",true);

  // Telegram refuses a second reader: Settings says why, then the bridge reads again.
  await script("getUpdates",[{status:409,body:{ok:false,error_code:409,description:"Conflict: terminated by other getUpdates request"}}]);
  await waitFor(async()=>(await call("GET","/api/assistant/telegram"))[1].data.error!==null,"the conflict to show");
  rec("conflict",await call("GET","/api/assistant/telegram"));
  await waitFor(async()=>(await call("GET","/api/assistant/telegram"))[1].data.error===null,"the conflict to clear",20000);
  rec("recovered",await call("GET","/api/assistant/telegram"));

  // Switching off stops the reader.
  assert.equal((await call("PUT","/api/settings/clawbot",{enabled:false}))[0],200);
  await waitFor(async()=>(await call("GET","/api/assistant/telegram"))[1].data.running===false,"the bridge to stop");
  rec("stopped",await call("GET","/api/assistant/telegram"));
  return log;
}

const logs=[];
for(const [label,port,home,file,query] of servers){
  const db=new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(query).get();
  db.close();
  logs.push(await scenario(label,port,token,peers[label]));
}
const [reference,rust]=logs;
assert.equal(rust.length,reference.length);
for(let i=0;i<reference.length;i++)assert.deepEqual(rust[i],reference[i],"step "+reference[i][0]);
console.log("PASS Assistant Telegram bridge",rust.length,"steps");
