// Paired contract for /api/settings/clawbot*: the Assistant's Telegram switches, its bot, its connect link and its
// paired chats, each server with a disposable Telegram Bot API peer (tests/e2e/fixtures/notification-peers.ts).
// The bridge itself stays off (`enabled` is never set): its reading loop has its own contract.
import assert from "node:assert/strict";
import {Database} from "bun:sqlite";
import {readFileSync} from "node:fs";

const peers=JSON.parse(readFileSync("/scratch/peers.json","utf8"));
const good="123456789:"+"A".repeat(35);
const refused="123456789:"+"B".repeat(30)+"bad";
const servers=[
  ["ts",Number(process.env.PPM_REF_PORT),process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  ["rust",Number(process.env.PPM_RS_PORT),process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
];
const norm=value=>JSON.parse(JSON.stringify(value)
  .replace(/127\.0\.0\.1:\d+/g,"127.0.0.1:PEER")
  .replace(/"(created_at|approved_at|expiresAt)":\d+/g,'"$1":"T"')
  .replace(/"id":\d+/g,'"id":"N"')
  .replace(/start=[A-Za-z0-9_-]{16,}/g,"start=TOKEN"));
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
  const sends=async()=>(await (await fetch("http://127.0.0.1:"+peer.telegram+"/__requests")).json()).filter(r=>r.method==="sendMessage");
  const push=message=>fetch("http://127.0.0.1:"+peer.telegram+"/__push",{method:"POST",body:JSON.stringify({message_id:1,date:0,...message})});

  assert.equal((await fetch(base+"/api/settings/clawbot")).status,401);
  assert.equal((await fetch(base+"/api/settings/clawbot/paired")).status,401);
  assert.equal((await fetch(base+"/api/settings/clawbot/telegram",{method:"PUT"})).status,401);

  // The switches: defaults, strict patches, partial updates.
  rec("config default",await call("GET","/api/settings/clawbot"));
  for(const [name,body,raw] of [
    ["bad json",undefined,"{"],["null",undefined,"null"],["array",[]],["string",undefined,'"x"'],
    ["enabled string",{enabled:"x"}],["enabled null",{enabled:null}],["tool calls number",{show_tool_calls:1}],["quiet string",{quiet_while_in_ppm:"no"}],
    ["reminders array",{card_reminders:[]}],["desk string",{card_desk:"yes"}],
    ["debounce negative",{debounce_ms:-1}],["debounce high",{debounce_ms:30001}],["debounce fraction",{debounce_ms:1.5}],["debounce string",{debounce_ms:"5"}],["debounce null",{debounce_ms:null}],
    ["minutes zero",{card_reminder_minutes:0}],["minutes high",{card_reminder_minutes:241}],["minutes fraction",{card_reminder_minutes:2.5}],["minutes string",{card_reminder_minutes:"5"}],
  ])rec("config rejected "+name,await call("PUT","/api/settings/clawbot",body,raw));
  rec("config read after rejections",await call("GET","/api/settings/clawbot"));
  rec("config partial",await call("PUT","/api/settings/clawbot",{quiet_while_in_ppm:false,debounce_ms:500,typo:1}));
  rec("config edges",await call("PUT","/api/settings/clawbot",{debounce_ms:0,card_reminder_minutes:240,card_reminders:false,show_tool_calls:false}));
  rec("config desk",await call("PUT","/api/settings/clawbot",{card_desk:true}));
  rec("config empty patch",await call("PUT","/api/settings/clawbot",{}));
  rec("config read back",await call("GET","/api/settings/clawbot"));
  rec("config upper edge",await call("PUT","/api/settings/clawbot",{debounce_ms:30000,card_reminder_minutes:1,quiet_while_in_ppm:true}));

  // The Assistant's bot: nothing saved, then rejected tokens, then a real one.
  rec("bot none",await call("GET","/api/settings/clawbot/telegram"));
  rec("connect without bot",await call("POST","/api/settings/clawbot/telegram/connect"));
  rec("connect cancel with none",await call("DELETE","/api/settings/clawbot/telegram/connect"));
  rec("bot token format",await call("PUT","/api/settings/clawbot/telegram",{bot_token:"not a token"}));
  rec("bot token refused",await call("PUT","/api/settings/clawbot/telegram",{bot_token:refused}));
  rec("bot still none",await call("GET","/api/settings/clawbot/telegram"));
  rec("bot saved",await call("PUT","/api/settings/clawbot/telegram",{bot_token:"  "+good+"  "}));
  rec("bot read",await call("GET","/api/settings/clawbot/telegram"));
  rec("bot resave same",await call("PUT","/api/settings/clawbot/telegram",{}));
  // Notifications may name the same bot: the Assistant's status says so.
  assert.equal((await call("PUT","/api/settings/telegram",{bot_token:good}))[0],200);
  rec("bot shared with notifications",await call("GET","/api/settings/clawbot/telegram"));
  assert.equal((await call("PUT","/api/settings/telegram",{bot_token:""}))[0],200);
  rec("bot not shared again",await call("GET","/api/settings/clawbot/telegram"));

  // Connect links: a group is refused and leaves the link usable, a wrong token is told it expired, a private chat connects.
  rec("paired none",await call("GET","/api/settings/clawbot/paired"));
  let before=(await sends()).length;
  const link=async()=>{
    const [status,started]=await call("POST","/api/settings/clawbot/telegram/connect");
    assert.equal(status,200);
    rec("connect started",[status,started]);
    return /start=([A-Za-z0-9_-]+)/.exec(started.data.url)[1];
  };
  const answered=async(count)=>{await waitFor(async()=>(await sends()).length>=before+count,"a reply");const all=await sends();const mine=all.slice(before,before+count);before=all.length;return mine.map(m=>[m.body.chat_id,m.body.text]);};
  let t=await link();
  await push({chat:{id:-100,type:"group"},from:{id:7,first_name:"Ann",username:"ann"},text:"/start "+t});
  rec("group refused",await answered(1));
  rec("link still open",await call("GET","/api/settings/clawbot/telegram"));
  await push({chat:{id:7,type:"private"},from:{id:7,first_name:"Ann",username:"ann"},text:"/start AAAAAAAAAAAAAAAAAAAAAAAA"});
  rec("wrong token",await answered(1));
  await push({chat:{id:7,type:"private"},from:{id:7,first_name:"Ann",username:"ann"},text:"/start "+t});
  rec("connected",await answered(1));
  await waitFor(async()=>(await call("GET","/api/settings/clawbot/telegram"))[1].data.connect.active===false,"link spent");
  rec("bot with chat",await call("GET","/api/settings/clawbot/telegram"));
  rec("paired one",await call("GET","/api/settings/clawbot/paired"));

  // A second chat (no username) and a chat whose id is not its user's id: both connect, only the first is reachable.
  await sleep(1100); // created_at counts seconds: two chats in one second have no defined order
  const spent=t;
  t=await link();
  await push({chat:{id:7,type:"private"},from:{id:7,first_name:"Ann",username:"ann"},text:"/start "+spent});
  rec("spent link",await answered(1));
  await push({chat:{id:9,type:"private"},from:{id:10,first_name:"Bob"},text:"/start "+t});
  rec("second connected",await answered(1));
  await waitFor(async()=>(await call("GET","/api/settings/clawbot/paired"))[1].data.length===2,"second chat");
  rec("paired two",await call("GET","/api/settings/clawbot/paired"));
  rec("assistant sees reachable",await call("GET","/api/assistant/telegram"));
  t=await link();
  rec("connect cancelled",await call("DELETE","/api/settings/clawbot/telegram/connect"));
  rec("link closed",await call("GET","/api/settings/clawbot/telegram"));

  // Revoking.
  for(const id of ["abc","1.5","--5","123456789012345678901"])rec("revoke bad "+id,await call("DELETE","/api/settings/clawbot/paired/"+encodeURIComponent(id)));
  rec("revoke unknown",await call("DELETE","/api/settings/clawbot/paired/404"));
  rec("revoke chat",await call("DELETE","/api/settings/clawbot/paired/7"));
  rec("paired after revoke",await call("GET","/api/settings/clawbot/paired"));
  rec("bot after revoke",await call("GET","/api/settings/clawbot/telegram"));
  rec("assistant after revoke",await call("GET","/api/assistant/telegram"));
  await push({chat:{id:7,type:"private"},from:{id:7,first_name:"Ann"},text:"/start AAAAAAAAAAAAAAAAAAAAAAAA"});
  // Nothing reads the bot now (no link open): nothing answers.
  await sleep(300);
  rec("no reader",(await sends()).length-before);

  // Removing the bot token.
  rec("bot removed",await call("PUT","/api/settings/clawbot/telegram",{bot_token:""}));
  rec("bot read removed",await call("GET","/api/settings/clawbot/telegram"));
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
console.log("PASS Assistant Telegram settings",rust.length,"steps");
