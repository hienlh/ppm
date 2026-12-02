// Paired contract for the Assistant's watch tools (chat_watch, chat_unwatch, chat_list_watches) against the pinned TypeScript,
// and for the report turn a watch starts through the wake queue (`TurnOrigin::Watch`). Compared step by step:
//  - refusals that ask nobody: a missing or unknown project, the Assistant's own chats, a malformed session id or provider, a
//    chat of another project, a provider the chat does not run on, a malformed `notifyOn`, a malformed or unknown watch id;
//  - a watch on an idle chat is set through its next run; asking again changes nothing; the list shows it;
//  - the watched chat's run ending wakes the Assistant chat for one report turn, after which the watch reads fired and reported,
//    and stopping it is refused as already over;
//  - `notifyOn: ["stopped"]` records a finished run without waking anybody;
//  - an active watch can be stopped, and then reads cancelled;
//  - a chat that finished after the user asked is reported at once instead of watched.
import assert from "node:assert/strict";
import {mkdirSync} from "node:fs";
import {assertNoCard,runPaired} from "./p8-assistant-tools-lib.mjs";

const H=process.env.HOME;

await runPaired("Assistant watch tools",async kit=>{
  const {call,rec,mode,turn,tool,refusals,label,port,token}=kit;
  const root=H+"/watch-"+label;
  for(const dir of ["watched","other","late"])mkdirSync(root+"/"+dir,{recursive:true});
  assert.equal((await call("POST","/api/projects",{path:root+"/watched",name:"watched"}))[0],201);
  assert.equal((await call("POST","/api/projects",{path:root+"/other",name:"other"}))[0],201);
  const projectChat=async(project,title)=>(await call("POST","/api/project/"+project+"/chat/sessions",{providerId:"claude",title}))[1].data.id;

  // One plain run of a project's chat, to its end.
  const runChat=(project,id)=>new Promise((resolve,reject)=>{
    const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/"+project+"/chat/"+id+"?providerId=claude&token="+encodeURIComponent(token));
    const timer=setTimeout(()=>{ws.close();reject(Error("watched chat run timed out"));},60000);
    let sent=false;
    ws.onmessage=e=>{
      const f=JSON.parse(e.data);
      if(f.type==="session_state"&&!sent){sent=true;ws.send(JSON.stringify({type:"message",content:"hello",permissionMode:"bypassPermissions",clientMessageId:crypto.randomUUID()}));}
      if(f.type==="done"){clearTimeout(timer);ws.close();resolve(f.resultSubtype??null);}
    };
  });
  // Runs `action` while watching the Assistant chat `id`, and waits for the report turn PPM starts there to end.
  const reportTurn=(id,action)=>new Promise((resolve,reject)=>{
    const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/__assistant__/chat/"+id+"?providerId=claude&token="+encodeURIComponent(token));
    const timer=setTimeout(()=>{ws.close();reject(Error("no report turn"));},90000);
    let started=false;
    ws.onmessage=async e=>{
      const f=JSON.parse(e.data);
      if(f.type==="session_state"&&!started){started=true;await action();}
      if(started&&f.type==="done"){clearTimeout(timer);ws.close();resolve(f.resultSubtype??null);}
    };
  });
  const one=async(id,name,input)=>{
    const out=await turn(tool(name,input),undefined,undefined,{chatId:id});
    assertNoCard(out,name);
    assert.equal(out.results.length,1,name+" answers: "+JSON.stringify(out));
    return out.results[0];
  };
  const list=async id=>JSON.parse(await one(id,"chat_list_watches",{}));

  assert.equal(await mode("ask"),200);
  const target=await projectChat("watched","Watched work");
  const stranger=await projectChat("other","Other work");
  // A first run gives the watched chat its transcript (the reference proves a chat is the project's by it).
  rec("watched chat: first run",await runChat("watched",target));
  const me=await kit.chat();

  await refusals("watch: refused","chat_watch",[
    ["no project",{sessionId:target}],
    ["unknown project",{project:"nope",sessionId:target}],
    ["the Assistant's own chats",{project:"__assistant__",sessionId:target}],
    ["malformed session id",{project:"watched",sessionId:"short"}],
    ["session id not text",{project:"watched",sessionId:5}],
    ["unknown provider",{project:"watched",sessionId:target,providerId:"gemini"}],
    ["another project's chat",{project:"watched",sessionId:stranger}],
    ["an Assistant chat",{project:"watched",sessionId:me}],
    ["a provider the chat does not run on",{project:"watched",sessionId:target,providerId:"codex"}],
    ["notifyOn empty",{project:"watched",sessionId:target,notifyOn:[]}],
    ["notifyOn the legacy kind only",{project:"watched",sessionId:target,notifyOn:["decision"]}],
    ["notifyOn unknown",{project:"watched",sessionId:target,notifyOn:["done","later"]}],
    ["notifyOn not a list",{project:"watched",sessionId:target,notifyOn:"done"}],
  ]);
  await refusals("unwatch: refused","chat_unwatch",[
    ["no id",{}],
    ["empty id",{watchId:""}],
    ["id too long",{watchId:"x".repeat(101)}],
    ["unknown id",{watchId:"00000000-0000-4000-8000-000000000000"}],
  ]);

  // A watch on an idle chat is set through its next run.
  rec("watch: set",await one(me,"chat_watch",{project:"watched",sessionId:target}));
  rec("watch: set again",await one(me,"chat_watch",{project:"watched",sessionId:target,providerId:"claude"}));
  rec("watch: listed",await list(me));
  rec("watch: another chat sees none of it",await list(await kit.chat()));

  // The watched run ends: one report turn in the Assistant chat, then the watch reads fired and reported.
  rec("report: turn",await reportTurn(me,()=>runChat("watched",target)));
  const fired=await list(me);
  rec("report: listed after",fired);
  rec("report: stopping it is refused",await one(me,"chat_unwatch",{watchId:fired.watches[0].watchId}));

  // Only stops wake: a finished run is recorded and wakes nobody.
  rec("stopped only: set",await one(me,"chat_watch",{project:"watched",sessionId:target,notifyOn:["stopped"]}));
  rec("stopped only: run",await runChat("watched",target));
  await new Promise(r=>setTimeout(r,1500));
  rec("stopped only: listed",await list(me));

  // An active watch stops.
  const set=JSON.parse(await one(me,"chat_watch",{project:"watched",sessionId:target}));
  rec("unwatch: set",set);
  rec("unwatch: stopped",await one(me,"chat_unwatch",{watchId:set.watchId}));
  rec("unwatch: listed",await list(me));

  // The chat finished after the user asked: reported at once, no watch set. The project_add card holds the turn while it runs.
  const late=await turn("seq "+JSON.stringify([["project_add",{path:root+"/late"}],["chat_watch",{project:"watched",sessionId:target}]]),
    async()=>{await runChat("watched",target);return false;},undefined,{chatId:me});
  rec("finished after asking",{cards:late.cards.length,resolved:late.resolved,results:late.results});
  rec("finished after asking: listed",await list(me));
  return kit.log;
},{scrub:(text,label)=>text.replaceAll("watch-"+label,"watch-SIDE")});
