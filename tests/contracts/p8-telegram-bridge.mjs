// Paired contract for the Assistant's Telegram bridge: the reading loop, who may talk, the commands, the buttons,
// the offset and what Settings says when Telegram refuses a second reader. Each server reads its own disposable Bot
// API peer (tests/e2e/fixtures/telegram-bridge-peer.ts). Nothing here reaches the chat engine: a message that would
// open a conversation needs a model, which has its own contracts.
import assert from "node:assert/strict";
import {Database} from "bun:sqlite";
import {mkdirSync,readFileSync,writeFileSync} from "node:fs";

const peers=JSON.parse(readFileSync("/scratch/peers.json","utf8"));
const good="123456789:"+"A".repeat(35);
const servers=[
  ["ts",Number(process.env.PPM_REF_PORT),process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  ["rust",Number(process.env.PPM_RS_PORT),process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
];
const norm=value=>JSON.parse(JSON.stringify(value)
  .replace(/"callback_data":"a:[A-Za-z0-9_-]+"/g,'"callback_data":"a:CODE"')
  .replace(/start=[A-Za-z0-9_-]{16,}/g,"start=TOKEN")
  .replace(/http:\/\/localhost:\d+/g,"http://localhost:PORT")
  .replace(/"created_at":\d+/g,'"created_at":"T"'));
const sleep=ms=>new Promise(r=>setTimeout(r,ms));
async function waitFor(check,what,ms=15000){
  const end=Date.now()+ms;
  while(Date.now()<end){if(await check())return;await sleep(50);}
  throw Error("timed out waiting for "+what);
}

async function scenario(label,port,token,peer,home,file){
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

  // Transient 502 on getUpdates: Settings reports the error, then reconnects and handles the next update.
  await script("getUpdates",[{status:502,body:{ok:false,error_code:502,description:"Bad Gateway"}}]);
  await waitFor(async()=>(await call("GET","/api/assistant/telegram"))[1].data.error!==null,"the 502 error to show");
  rec("transient 502 error",await call("GET","/api/assistant/telegram"));
  await waitFor(async()=>(await call("GET","/api/assistant/telegram"))[1].data.error===null,"the 502 error to clear",20000);
  rec("transient 502 recovered",await call("GET","/api/assistant/telegram"));
  await push({chat:privateChat,from:owner,text:"/help"});
  rec("after 502 /help",await next(1,"after 502 /help"));

  // Silent delivery while at PPM, card attachments (sendDocument), urgent bypass, /status open cards,
  // dismiss edit on Telegram, and title-only project detail.
  const demoPath="/scratch/tg-demo-"+label;
  const secretPath="/scratch/tg-secret-"+label;
  mkdirSync(demoPath,{recursive:true});
  mkdirSync(secretPath,{recursive:true});
  assert.equal((await call("POST","/api/projects",{name:"demo",path:demoPath}))[0],201);
  assert.equal((await call("POST","/api/projects",{name:"secretproj",path:secretPath}))[0],201);
  const fid="a1".repeat(16);
  mkdirSync(home+"/card-files",{recursive:true});
  writeFileSync(home+"/card-files/"+fid+".bin","hello-card-file");
  writeFileSync(home+"/card-files/"+fid+".json",JSON.stringify({id:fid,name:"report.txt",mime:"text/plain",kind:"text",size:15,sha256:"0".repeat(64),createdAt:"2026-12-01",projectPath:demoPath}));
  const cardId=n=>"00000000-0000-4000-8000-"+String(n).padStart(12,"0");
  const c1=cardId(101),c2=cardId(102),c3=cardId(103),c4=cardId(104),c5=cardId(105),c6=cardId(106);
  const withdrawn=JSON.stringify({by:"manager",withdrawn:{reason:"recheck"},at:100});
  const seed=new Database(home+"/"+file);
  seed.query("INSERT INTO manager_project_settings(project_key,telegram_detail) VALUES(?,'full'),(?, 'title')").run(demoPath,secretPath);
  // A manager files every decision card from its chat, so each carries that chat's id: a card without one offers no OK
  // in ppm-rs (docs/ts-sync.md, ppm/121), and c1's OK button is pressed below.
  const ins=seed.query("INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,status,payload_json,answer_json,created_at,updated_at) VALUES(?,?,?,'seeded-manager',?,?,'dismissed',?,?,?,?)");
  ins.run(c1,"needs_decision",demoPath,"Review release notes","Please check the attached file.",JSON.stringify({projectName:"demo",files:[{id:fid,name:"report.txt",mime:"text/plain",kind:"text",size:15,sha256:"0".repeat(64)}]}),withdrawn,101,101);
  ins.run(c2,"urgent",demoPath,"Production alert","Disk almost full.",JSON.stringify({projectName:"demo"}),withdrawn,102,102);
  ins.run(c3,"needs_decision",demoPath,"Ship beta build?","All checks passed.",JSON.stringify({projectName:"demo"}),withdrawn,103,103);
  ins.run(c4,"needs_decision",secretPath,"Private review","Secret body text.",JSON.stringify({projectName:"secretproj",files:[{id:fid,name:"report.txt",mime:"text/plain",kind:"text",size:15,sha256:"0".repeat(64)}]}),withdrawn,104,104);
  ins.run(c5,"urgent",demoPath,"Desk urgent alert","Check production CPU.",JSON.stringify({projectName:"demo"}),withdrawn,105,105);
  ins.run(c6,"needs_decision",demoPath,"Desk decision card","Approve rollout window.",JSON.stringify({projectName:"demo"}),withdrawn,106,106);
  seed.close();

  // Confirm quiet_while_in_ppm is on, signal user presence in PPM, and restore c1 (ordinary + attachment) and c2 (urgent).
  assert.equal((await call("GET","/api/settings/clawbot"))[1].data.quiet_while_in_ppm,true);
  const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/global?token="+encodeURIComponent(token));
  await new Promise((resolve,reject)=>{ws.onopen=resolve;ws.onerror=reject;});
  ws.send(JSON.stringify({type:"presence:input"}));
  await sleep(100);

  assert.equal((await call("POST","/api/assistant/cards/"+c1+"/restore"))[0],200);
  const c1Calls=await next(2,"silent card + sendDocument attachment");
  const c1Msg=c1Calls.find(c=>c[0]==="sendMessage");
  const c1Doc=c1Calls.find(c=>c[0]==="sendDocument");
  assert.ok(c1Msg && c1Doc,JSON.stringify(c1Calls));
  assert.equal(c1Msg[1].disable_notification,true,"ordinary card silent while user is at PPM");
  assert.equal(c1Doc[1].disable_notification,true,"attachment silent");
  assert.equal(c1Doc[1].document.filename,"report.txt");
  assert.equal(c1Doc[1].document.text,"hello-card-file");
  assert.ok(c1Doc[1].reply_parameters?.message_id,"attachment replies to card message");
  const c1OkCode=c1Msg[1].reply_markup.inline_keyboard[0][0].callback_data;
  rec("silent card + attachment",c1Calls);

  assert.equal((await call("POST","/api/assistant/cards/"+c2+"/restore"))[0],200);
  const c2Calls=await next(1,"urgent card rings while user is at PPM");
  assert.notEqual(c2Calls[0][1].disable_notification,true,"urgent rings even while user is at PPM");
  rec("urgent card while at PPM",c2Calls);

  await push({chat:privateChat,from:owner,text:"/status"});
  rec("status with open cards",await next(1,"/status with open cards"));

  // Dismissing a card updates its Telegram copy (removes keyboard and appends end line) and invalidates its buttons.
  assert.equal((await call("POST","/api/assistant/cards/"+c2+"/dismiss"))[0],200);
  rec("dismissed urgent edited on telegram",await next(1,"c2 dismissed edit"));
  assert.equal((await call("POST","/api/assistant/cards/"+c1+"/dismiss"))[0],200);
  rec("dismissed decision edited on telegram",await next(1,"c1 dismissed edit"));
  await press({from:owner,data:c1OkCode,message:{message_id:700,chat:privateChat}});
  rec("spent card button after dismiss",await next(1,"spent card button"));

  // Turning quiet_while_in_ppm off makes ordinary cards ring even while user is at PPM.
  assert.equal((await call("PUT","/api/settings/clawbot",{quiet_while_in_ppm:false}))[0],200);
  ws.send(JSON.stringify({type:"presence:input"}));
  await sleep(100);
  assert.equal((await call("POST","/api/assistant/cards/"+c3+"/restore"))[0],200);
  const c3Calls=await next(1,"ordinary card rings when quiet_while_in_ppm is off");
  assert.notEqual(c3Calls[0][1].disable_notification,true,"rings when quiet_while_in_ppm is off");
  rec("loud card when quiet off",c3Calls);
  assert.equal((await call("POST","/api/assistant/cards/"+c3+"/dismiss"))[0],200);
  await next(1,"c3 dismissed edit");

  // Title-only project detail omits body, buttons, and sendDocument attachments.
  assert.equal((await call("POST","/api/assistant/cards/"+c4+"/restore"))[0],200);
  const c4Calls=await next(1,"title-only project card");
  assert.equal(c4Calls[0][0],"sendMessage");
  assert.ok(!c4Calls[0][1].text.includes("Secret body text"));
  assert.equal(c4Calls[0][1].reply_markup,undefined);
  await quiet();
  rec("title-only project card",c4Calls);
  assert.equal((await call("POST","/api/assistant/cards/"+c4+"/dismiss"))[0],200);
  await next(1,"c4 dismissed edit");
  ws.close();

  // Pinned card desk: turning card_desk on via Settings triggers refresh_card_desk, pins a single
  // desk listing open waiting cards with card_icon, supports tab switching, jump, /cards resend,
  // automatic update on dismiss, and unpinning + OFF_DESK_HTML when turned back off.
  assert.equal((await call("POST","/api/assistant/cards/"+c5+"/restore"))[0],200);
  assert.equal((await call("POST","/api/assistant/cards/"+c6+"/restore"))[0],200);
  const beforeDesk=await next(2,"c5 and c6 restored before card_desk on");
  rec("cards restored before card_desk",beforeDesk);

  assert.equal((await call("PUT","/api/settings/clawbot",{card_desk:true}))[0],200);
  const deskStart=await next(2,"card desk created and pinned via refresh_card_desk");
  const deskSend=deskStart.find(c=>c[0]==="sendMessage");
  const deskPin=deskStart.find(c=>c[0]==="pinChatMessage");
  assert.ok(deskSend && deskPin,JSON.stringify(deskStart));
  assert.ok(deskSend[1].text.includes("Waiting for you (2)"),deskSend[1].text);
  assert.ok(deskSend[1].text.includes("⚠️") && deskSend[1].text.includes("🔔"),deskSend[1].text);
  const deskMsgId=deskPin[1].message_id;
  rec("card desk created + pinned",deskStart);

  // Switch to tab 2 on the desk.
  const deskBtns=deskSend[1].reply_markup.inline_keyboard.flat();
  const tab2=deskBtns.find(b=>b.text==="2");
  assert.ok(tab2,"tab 2 button missing: "+JSON.stringify(deskBtns));
  await press({from:owner,data:tab2.callback_data,message:{message_id:deskMsgId,chat:privateChat}});
  const deskTab2=await next(2,"desk switched to tab 2");
  const deskEdit2=deskTab2.find(c=>c[0]==="editMessageText");
  assert.ok(deskEdit2 && deskEdit2[1].text.includes("• 2 •") || JSON.stringify(deskEdit2).includes("• 2 •"));
  rec("card desk switch tab 2",deskTab2);

  // Bring card 2 down to the bottom of the chat from the desk: a silent copy, the old message deleted, the toast.
  // A reference before TS a08156509 still has "Go to the card's message": a quoting line and the toast.
  const jumpBtn=deskEdit2[1].reply_markup.inline_keyboard.flat().find(b=>/Bring the card down|Go to the card/.test(b.text));
  assert.ok(jumpBtn,"jump button missing");
  await press({from:owner,data:jumpBtn.callback_data,message:{message_id:deskMsgId,chat:privateChat}});
  const deskJump=await next(jumpBtn.text.includes("Bring the card down")?3:2,"desk brings card 2 down");
  rec("card desk jump",deskJump);

  // /cards resends & repins the desk at the bottom and retires the old desk message.
  await push({chat:privateChat,from:owner,text:"/cards"});
  const deskResend=await next(4,"/cards resend + repin + retire old");
  const newDeskPin=deskResend.find(c=>c[0]==="pinChatMessage");
  assert.ok(newDeskPin,JSON.stringify(deskResend));
  rec("card desk /cards resend",deskResend);

  // Dismissing both cards updates the desk down to 1 card and then to the empty desk state.
  assert.equal((await call("POST","/api/assistant/cards/"+c5+"/dismiss"))[0],200);
  rec("card desk after c5 dismissed",await next(2,"c5 dismissed + desk updated to 1"));
  assert.equal((await call("POST","/api/assistant/cards/"+c6+"/dismiss"))[0],200);
  rec("card desk after c6 dismissed",await next(2,"c6 dismissed + desk empty"));

  // /cards when nothing is waiting says so plainly.
  await push({chat:privateChat,from:owner,text:"/cards"});
  rec("card desk /cards empty",await next(1,"/cards empty"));

  // Turning card_desk off via Settings retires & unpins the desk immediately via refresh_card_desk.
  assert.equal((await call("PUT","/api/settings/clawbot",{card_desk:false}))[0],200);
  rec("card desk turned off + unpinned",await next(2,"card desk off + unpinned"));
  await push({chat:privateChat,from:owner,text:"/cards"});
  rec("card desk /cards while off",await next(1,"/cards while off"));

  // Duplicate update_id (both repeated inside one batch and repeated on the next poll) is handled once.
  const dupUpdate={update_id:900,message:{message_id:990,date:Math.floor(Date.now()/1000),chat:privateChat,from:owner,text:"/help"}};
  await script("getUpdates",[
    {status:200,body:{ok:true,result:[dupUpdate,dupUpdate]}},
    {status:200,body:{ok:true,result:[dupUpdate]}},
  ]);
  rec("duplicate update handled once",await next(1,"duplicate update reply"));
  await quiet(600);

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
  logs.push(await scenario(label,port,token,peers[label],home,file));
}
const [reference,rust]=logs;
assert.equal(rust.length,reference.length);
for(let i=0;i<reference.length;i++)assert.deepEqual(rust[i],reference[i],"step "+reference[i][0]);
console.log("PASS Assistant Telegram bridge",rust.length,"steps");
