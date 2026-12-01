// /api/assistant/telegram: connected chats, bindings, legacy memories. Seeds paired chats straight into each
// database (the connect flow is a different route family) and compares both servers' transcripts.
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";

let reference;
for (const [port,home,file,query] of [
  [8305,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
  [8303,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
]) {
  assert.ok(home.startsWith("/scratch/"));
  const db=new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(query).get();
  db.close();
  const transcript=[];
  const headers={Authorization:"Bearer "+token,"Content-Type":"application/json"};
  const base="http://127.0.0.1:"+port+"/api/";
  const clean=(k,v)=>["createdAt","updatedAt"].includes(k)?"<time>":v;
  async function call(method,path,body,raw){
    const res=await fetch(base+path,{method,headers,body:raw??(body===undefined?undefined:JSON.stringify(body))});
    const value=await res.json();
    transcript.push([method,path,res.status,JSON.parse(JSON.stringify(value,clean))]);
    return value;
  }
  const tg=(m,p,b,r)=>call(m,"assistant/telegram"+p,b,r);
  const ids={};
  const named=(value)=>{ // sessions get fresh ids on each server: show their names
    const text=JSON.stringify(value);
    return Object.entries(ids).reduce((t,[name,id])=>t.split(id).join("<"+name+">"),text);
  };
  const last=()=>{const row=transcript.at(-1);row[3]=JSON.parse(named(row[3]));};

  // Nothing connected yet.
  const idle=(await tg("GET","")).data;
  assert.deepEqual(idle,{enabled:false,running:false,error:null,quietWhileInPpm:true,chats:[]});
  assert.deepEqual((await tg("GET","/legacy-memories")).data,{memories:[]});

  // Validation before any chat exists.
  await tg("POST","/bind",undefined,"not json");
  await tg("POST","/bind",undefined,"");
  await tg("POST","/bind",null);
  await tg("POST","/bind",{});
  await tg("POST","/bind",{sessionId:42});
  await tg("POST","/bind",{sessionId:"has space"});
  await tg("POST","/bind",{sessionId:"x".repeat(257)});
  await tg("POST","/bind",{sessionId:"ok-id",chatId:"abc"});
  await tg("POST","/bind",{sessionId:"ok-id",chatId:123});
  await tg("POST","/bind",{sessionId:"ok-id",chatId:null});
  await tg("POST","/bind",{sessionId:"ok-id",chatId:"1".repeat(21)});
  await tg("POST","/bind",{sessionId:"ok-id",chatId:""});
  await tg("POST","/bind",{sessionId:"ok-id"});               // no chat connected
  await tg("POST","/bind",{sessionId:"ok-id",chatId:"1001"}); // not connected

  // Seed what the connect flow would have left.
  const seed=new Database(home+"/"+file);
  const pair=seed.query("INSERT INTO clawbot_paired_chats(telegram_chat_id,telegram_user_id,display_name,status,created_at,approved_at) VALUES(?,?,?,?,?,?)");
  pair.run("1001","1001","Ann","approved",1000,1000);
  pair.run("1002","999","Mismatch","approved",1001,1001);   // chat id is not its user's id: never reachable
  pair.run("1003","1003","Waiting","pending",1002,null);
  pair.run("-5","-5","Group","approved",1003,1003);
  pair.run("1005","1005",null,"approved",1004,1004);        // no name: "Chat 1005"
  pair.run("1006",null,"Old","approved",1005,1005);          // connected before PPM recorded the user
  const mem=seed.query("INSERT INTO clawbot_memories(project,content,category,importance,created_at,updated_at,superseded_by) VALUES(?,?,?,?,?,?,?)");
  mem.run("alpha","first fact","fact",1,100,100,null);
  mem.run("alpha","replaced","fact",1,200,200,null);
  mem.run("beta","newest","preference",1,300,300,null);
  mem.run("beta","same second, later id","fact",1,300,300,null);
  seed.query("UPDATE clawbot_memories SET superseded_by=4 WHERE content='replaced'").run();
  seed.close();

  const memories=(await tg("GET","/legacy-memories")).data.memories;
  assert.deepEqual(memories.map(m=>m.content),["same second, later id","newest","first fact"]);
  assert.equal(memories[2].createdAt,100000);
  for(const row of transcript.at(-1)[3].data.memories)row.id="<id>";

  const listed=(await tg("GET","")).data;
  assert.deepEqual(listed.chats.map(c=>[c.chatId,c.name,c.sessionId,c.sessionTitle]),[["1005","Chat 1005",null,null],["1001","Ann",null,null]]);

  // Sessions to bind: two Claude, one Codex, and one that is not an Assistant session.
  const make=async(providerId,title)=>(await (await fetch(base+"project/__assistant__/chat/sessions",{method:"POST",headers,body:JSON.stringify({providerId,title,assistant:true})})).json()).data;
  const one=await make("claude","Desk one"),two=await make("claude","Desk two"),codex=await make("codex","Desk codex");
  Object.assign(ids,{one:one.id,two:two.id,codex:codex.id});
  const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/global?token="+encodeURIComponent(token));
  await new Promise((resolve,reject)=>{ws.onopen=resolve;ws.onerror=reject;});
  const events=[];
  ws.onmessage=e=>{const v=JSON.parse(e.data);if(v.type==="assistant:telegram_binding_changed")events.push(v);};

  await tg("POST","/bind",{sessionId:"absent"});            // not an Assistant session
  await tg("POST","/bind",{sessionId:one.id});               // two chats are connected: say which
  last();
  await tg("POST","/bind",{sessionId:one.id,chatId:"1002"}); // never reachable
  await tg("POST","/bind",{sessionId:one.id,chatId:"1003"}); // pending
  await tg("POST","/bind",{sessionId:one.id,chatId:"-5"});   // fails the digits check
  await tg("POST","/bind",{sessionId:one.id,chatId:"1006"}); // no recorded user
  assert.equal((await tg("POST","/bind",{sessionId:one.id,chatId:"1001"})).ok,true);
  last();
  await tg("POST","/bind",{sessionId:two.id,chatId:"1005"});
  last();
  await tg("POST","/bind",{sessionId:codex.id,chatId:"1005"}); // a Codex Assistant session, replacing the Claude one
  last();
  // A title is the user's rename; a fresh session has none until its provider writes a transcript.
  const rename=new Database(home+"/"+file);
  rename.query("INSERT INTO session_titles(session_id,title) VALUES(?,?)").run(one.id,"Renamed one");
  rename.close();
  const bound=(await tg("GET","")).data.chats;
  transcript.at(-1)[3]=JSON.parse(named(transcript.at(-1)[3]));
  assert.deepEqual(bound.map(c=>[c.chatId,c.sessionId,c.sessionTitle]),[["1005",codex.id,null],["1001",one.id,"Renamed one"]]);

  // Replacing the main Assistant chat moves Telegram chats bound to the previous main, leaving chats bound to other sessions alone.
  const mainBefore=await call("GET","assistant/main-session");
  last();
  assert.deepEqual(mainBefore.data.main,{sessionId:one.id,providerId:"claude"});
  assert.equal((await call("PUT","assistant/main-session",{sessionId:two.id})).ok,true);
  last();
  const afterMain=await tg("GET","");
  last();
  assert.deepEqual(afterMain.data.chats.map(c=>[c.chatId,c.sessionId]),[["1005",codex.id],["1001",two.id]]);
  assert.equal((await call("PUT","assistant/main-session",{sessionId:one.id})).ok,true);
  last();
  const afterBack=await tg("GET","");
  last();
  assert.deepEqual(afterBack.data.chats.map(c=>[c.chatId,c.sessionId]),[["1005",codex.id],["1001",one.id]]);

  // "Quiet while I'm at PPM" is a stored switch.
  if(port===8305){
    assert.equal((await fetch(base+"settings/clawbot",{method:"PUT",headers,body:JSON.stringify({quiet_while_in_ppm:false})})).status,200);
  }else{
    const scratch=new Database(home+"/"+file);
    scratch.query("INSERT INTO settings(key,value) VALUES('clawbot',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value").run(JSON.stringify({quiet_while_in_ppm:false}));
    scratch.close();
  }
  assert.equal((await tg("GET","")).data.quietWhileInPpm,false);
  transcript.at(-1)[3]=JSON.parse(named(transcript.at(-1)[3]));

  // A deleted session loses its Assistant mark: the chat shows no session until it is bound again.
  const erased=await fetch(base+"project/__assistant__/chat/sessions/"+one.id+"?providerId=claude",{method:"DELETE",headers});
  assert.equal(erased.status,200);
  const after=(await tg("GET","")).data.chats;
  transcript.at(-1)[3]=JSON.parse(named(transcript.at(-1)[3]));
  assert.deepEqual(after.map(c=>[c.chatId,c.sessionId]),[["1005",codex.id],["1001",null]]);

  for(let i=0;i<100 && events.length<5;i++)await Bun.sleep(10);
  ws.close();
  assert.deepEqual(events.map(e=>[e.chatId,e.sessionId===one.id?"one":e.sessionId===two.id?"two":"codex",e.providerId]),[["1001","one","claude"],["1005","two","claude"],["1005","codex","codex"],["1001","two","claude"],["1001","one","claude"]]);
  if(reference)assert.deepEqual(transcript,reference);
  else reference=transcript;
  console.log("PASS Assistant Telegram",port,transcript.length,"steps");
}
