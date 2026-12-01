// Paired contract for the Assistant's screen tools (ui_get_state, ui_open_tab, ui_focus_tab, ui_switch_project, ui_move_tab)
// against the pinned TypeScript, through the real Claude CLI scripted by the fake Anthropic API. The sending socket plays the
// user's device: it answers every `assistant_ui` request the way a browser would, and each step is compared with the reference.
//  - target proof: every kind and its refusals (a chat that is not the project's, a connection the user left off, a file the
//    editor will not open, malformed names) are answered before any device is asked, and only the normalised fields reach it;
//  - the device's side: a refusal, an answer PPM cannot read, fields it must drop, a phone-less place;
//  - requesting-device binding: with two tabs on the chat, only the one that sent the message is asked (strict delivery); a
//    socket that is no screen (`?viewer=0`) leaves the call answering `no-device` at once; Rust also refuses an answer from the
//    other socket (the reference settles on any socket of the session, so only the Rust run forges one);
//  - consume-once audit: the first grid page of a table the Assistant opened is audited as the agent's, once per open; the
//    user's own browsing, a refused open and the next page are not.
import assert from "node:assert/strict";
import {mkdirSync,writeFileSync} from "node:fs";
import {Database} from "bun:sqlite";
import {assertNoCard,runPaired,toolText} from "./p8-assistant-tools-lib.mjs";

const H=process.env.HOME;
const root=H+"/screen";
const TAB="requesting-device-01",OTHER="observer-device-0002";

await runPaired("Assistant screen tools",async kit=>{
  const {call,rec,turn,label,port,token}=kit;
  const home=label==="rust"?process.env.PPM_RS_HOME:process.env.PPM_HOME;
  mkdirSync(root+"/app/src",{recursive:true});mkdirSync(root+"/other",{recursive:true});
  writeFileSync(root+"/app/src/a.txt","one\n");
  mkdirSync(H+"/.cloudflared",{recursive:true});writeFileSync(H+"/.cloudflared/cert.pem","x");
  const dbFile=root+"/shop-"+label+".db";
  const seed=new Database(dbFile);seed.exec("CREATE TABLE items(id INTEGER PRIMARY KEY,name TEXT);INSERT INTO items VALUES(1,'a'),(2,'b')");seed.close();
  assert.equal((await call("POST","/api/projects",{path:root+"/app",name:"app"}))[0],201);
  assert.equal((await call("POST","/api/projects",{path:root+"/other",name:"other"}))[0],201);
  const connect=async(name,type,config,aiAccess)=>{const [status,body]=await call("POST","/api/db/connections",{name,type,connectionConfig:config,aiAccess,readonly:false});assert.equal(status,201,name);return body.data.id;};
  const shop=await connect("shop","sqlite",{path:dbFile},true);
  const hidden=await connect("hidden","sqlite",{path:dbFile},false);
  const warehouse=await connect("warehouse","postgres",{connectionString:"postgres://user@127.0.0.1:1/x"},true);
  rec("connections",{shop,hidden,warehouse});

  // The device: answers each request from `answers[op]` (an object, or a function of the request's args), else a plain success.
  const defaults={
    get_state:()=>({ok:true,data:{project:"app",activeTab:"t1",panels:[{id:"p1",tabs:[{id:"t1",type:"editor",title:"a.txt"}]}]}}),
    open_tab:a=>({ok:true,data:{tabId:"tab-"+a.target.kind,project:a.project,previousProject:"other",extra:"dropped"}}),
    focus_tab:a=>({ok:true,data:{tabId:a.tabId,project:"app",previousProject:null,window:"w1"}}),
    switch_project:a=>({ok:true,data:{tabId:null,project:a.project,previousProject:"app"}}),
    move_tab:()=>({ok:true,data:{project:"app",now:{panelId:"p2",area:"grid",index:0,position:{row:0,col:1},junk:1},previous:{panelId:"p1",area:"grid",index:2},previousPanelClosed:false}}),
  };
  function device(answers={},before=async()=>{}){
    const seen=[];
    return {seen,onFrame:async(f,ws)=>{
      if(f.type!=="assistant_ui")return;
      seen.push({op:f.op,args:f.args});
      await before(f);
      const answer=answers[f.op]??defaults[f.op];
      const a=typeof answer==="function"?answer(f.args):answer;
      ws.send(JSON.stringify({type:"assistant_ui_result",requestId:f.requestId,...a}));
    }};
  }
  const run=async(name,items,answers,opts,before)=>{
    const d=device(answers,before);
    const out=await turn("seq "+JSON.stringify(items),undefined,d.onFrame,{clientId:TAB,...opts});
    assertNoCard(out,name);
    assert.equal(out.results.length,items.length,name+": every call answers: "+JSON.stringify(out.results));
    rec(name,{calls:items.map(([tool,input],i)=>[tool,input,out.results[i]]),asked:d.seen});
    return out;
  };

  await run("ui_get_state",[["ui_get_state",{}]]);

  // ui_open_tab: what is refused before any device is asked, and what reaches it.
  const open=(input)=>["ui_open_tab",{project:"app",...input}];
  await run("open: terminal, git, settings",[open({kind:"terminal"}),open({kind:"git"}),open({kind:"git",target:{view:"log"}}),open({kind:"git",target:{view:"blame"}}),open({kind:"settings"}),open({kind:"settings",target:{section:"ai-provider"}}),open({kind:"settings",target:{section:"AI Provider"}}),open({kind:"terminal",target:[1]})]);
  await run("open: chat",[open({kind:"chat"}),open({kind:"chat",target:{providerId:"codex"}}),open({kind:"chat",target:{providerId:"gemini"}}),open({kind:"chat",target:{sessionId:"short"}}),open({kind:"chat",target:{sessionId:"abcdefghijkl"}}),open({kind:"chat",target:{sessionId:"abcdefghijkl",providerId:"gemini"}})]);
  await run("open: file",[open({kind:"file",target:{path:"src/a.txt",line:1}}),open({kind:"file",target:{path:root+"/app/src/a.txt"}}),open({kind:"file",target:{path:"src/a.txt",line:0}}),open({kind:"file",target:{path:"nope.txt"}}),open({kind:"file",target:{path:"~/.cloudflared/cert.pem"}}),open({kind:"file",target:{path:"src"}}),open({kind:"file",target:{}}),open({kind:"file",target:{path:"/etc/hostname"}})]);
  await run("open: database",[open({kind:"database",target:{connectionId:shop}}),open({kind:"database",target:{connectionId:"shop",schema:"main",database:"x"}}),open({kind:"database",target:{connectionId:hidden}}),open({kind:"database",target:{connectionId:999}}),open({kind:"database",target:{}}),open({kind:"database",target:{connectionId:warehouse}}),open({kind:"database",target:{connectionId:shop,table:"a\nb"}}),open({kind:"database",target:{connectionId:shop,table:5}})]);
  await run("open: kind and project",[["ui_open_tab",{project:"app",kind:"window"}],["ui_open_tab",{project:"app"}],["ui_open_tab",{kind:"terminal"}],["ui_open_tab",{project:"nowhere",kind:"terminal"}],["ui_open_tab",{project:"__assistant__",kind:"terminal"}],["ui_open_tab",{project:7,kind:"terminal"}],["ui_open_tab",{project:"other",kind:"terminal"}],["ui_open_tab",{project:"app",kind:"terminal",target:"x"}]]);

  // The device's side of an open.
  await run("device: refuses",[open({kind:"terminal"})],{open_tab:{ok:false,error:"no such panel"}});
  await run("device: answers oddly",[open({kind:"git"}),open({kind:"terminal"}),open({kind:"settings"}),open({kind:"chat"})],{open_tab:(()=>{let n=0;return()=>[{ok:true,data:5},{ok:true,data:"text"},{ok:true,data:{tabId:7,project:["x"],previousProject:null,window:3}},{ok:true,data:{tabId:"t",project:"app",previousProject:"other",window:"w9"}}][n++];})()});

  // focus, switch, move.
  await run("focus and switch",[["ui_focus_tab",{tabId:"t1"}],["ui_focus_tab",{}],["ui_focus_tab",{tabId:""}],["ui_focus_tab",{tabId:"a\nb"}],["ui_focus_tab",{tabId:"x".repeat(401)}],["ui_switch_project",{project:"other"}],["ui_switch_project",{project:"nowhere"}],["ui_switch_project",{}]]);
  await run("move: validation",[["ui_move_tab",{}],["ui_move_tab",{tabId:"t1"}],["ui_move_tab",{tabId:"t1",to:"tab"}],["ui_move_tab",{tabId:"t1",to:"panel"}],["ui_move_tab",{tabId:"t1",to:"panel",panelId:""}],["ui_move_tab",{tabId:"t1",to:"split",direction:"left"}],["ui_move_tab",{tabId:"t1",to:"panel",panelId:"p2",index:-1}],["ui_move_tab",{tabId:"t1",to:"panel",panelId:"p2",index:1.5}]]);
  await run("move: what reaches the device",[["ui_move_tab",{tabId:"t1",to:"panel",panelId:"p2",index:3,direction:"down"}],["ui_move_tab",{tabId:"t1",to:"split",panelId:"p2",direction:"down",index:3}],["ui_move_tab",{tabId:"t1",to:"split"}],["ui_move_tab",{tabId:"t1",to:"window",panelId:"p2",direction:"right",index:0}]]);
  await run("move: odd answers",[["ui_move_tab",{tabId:"t1",to:"window"}],["ui_move_tab",{tabId:"t1",to:"window"}],["ui_move_tab",{tabId:"t1",to:"window"}]],{move_tab:(()=>{let n=0;return()=>[{ok:true,data:{project:"app",now:{panelId:"w1",area:"window",index:0},previous:{panelId:"p1",area:"sidebar",index:0}}},{ok:true,data:{project:"app",now:{panelId:"w1",area:"window",index:0,position:{row:1,col:"x"}},previous:{panelId:"p1",area:"dock",index:1},previousPanelClosed:true,window:"w2"}},{ok:false,error:"a phone has no windows"}][n++];})()});

  // No screen at all: a socket that is no viewer is never asked, and the call answers at once.
  await run("no device",[["ui_get_state",{}],open({kind:"terminal"}),["ui_focus_tab",{tabId:"t1"}]],undefined,{viewer:false});

  // Two tabs on one chat: only the one that sent the message is asked.
  let observer=null;const seenByOther=[];
  const attach=async id=>{
    observer=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/__assistant__/chat/"+id+"?providerId=claude&clientId="+OTHER+"&token="+encodeURIComponent(token));
    observer.onmessage=e=>{const f=JSON.parse(e.data);if(f.type==="assistant_ui")seenByOther.push(f.op);};
    await new Promise((resolve,reject)=>{observer.onopen=resolve;observer.onerror=reject;});
  };
  // The reference settles a request on any socket of its session, so only the Rust run answers from the wrong socket first.
  const forge=async f=>{
    if(label!=="rust"||f.op!=="open_tab")return;
    observer.send(JSON.stringify({type:"assistant_ui_result",requestId:f.requestId,ok:true,data:{tabId:"forged",project:"app",previousProject:null}}));
    await Bun.sleep(300);
  };
  try{
    const out=await run("strict delivery",[["ui_get_state",{}],open({kind:"terminal"}),["ui_focus_tab",{tabId:"t1"}]],undefined,{onChat:attach},forge);
    assert.ok(!out.results.some(t=>t.includes("forged")),"an answer from the tab that was not asked settled the call: "+JSON.stringify(out.results));
    assert.deepEqual(seenByOther,[],"the other tab was asked");
    rec("the other tab was never asked",seenByOther);
  }finally{observer?.close();}

  // The tab that sent the message reconnects (same `clientId`, a new socket) before the call arrives: the request goes to that
  // tab alone, never to the other viewer, which is what the clientId is kept for.
  {
    const id=await kit.chat();
    const url=suffix=>"ws://127.0.0.1:"+port+"/ws/project/__assistant__/chat/"+id+"?providerId=claude&token="+encodeURIComponent(token)+suffix;
    const open=suffix=>new Promise((resolve,reject)=>{const ws=new WebSocket(url(suffix));ws.onopen=()=>resolve(ws);ws.onerror=reject;});
    const items=[["ui_get_state",{}],["ui_focus_tab",{tabId:"t1"}]];
    const seenOther=[],asked=[],results=[];
    const other=await open("&clientId="+OTHER);
    other.onmessage=e=>{const f=JSON.parse(e.data);if(f.type==="assistant_ui")seenOther.push(f.op);};
    const first=await open("&clientId="+TAB);
    let second=null;
    try{
      await new Promise((resolve,reject)=>{
        const timer=setTimeout(()=>reject(Error("reconnect turn timed out")),60000);
        const answerAs=async(e)=>{
          const f=JSON.parse(e.data);
          if(f.type==="assistant_ui"){
            asked.push({op:f.op,args:f.args});
            second.send(JSON.stringify({type:"assistant_ui_result",requestId:f.requestId,...defaults[f.op](f.args)}));
          }
          if(f.type==="tool_result")results.push(toolText(f.output));
          if(f.type==="done"){clearTimeout(timer);resolve();}
        };
        first.onmessage=async e=>{
          if(JSON.parse(e.data).type!=="session_state"||second)return;
          first.send(JSON.stringify({type:"message",content:"ASSISTANT: seq "+JSON.stringify(items),permissionMode:"bypassPermissions",clientMessageId:crypto.randomUUID()}));
          first.close();
          second=await open("&clientId="+TAB);
          second.onmessage=answerAs;
        };
      });
    }finally{other.close();second?.close();first.close();}
    assert.deepEqual(seenOther,[],"the other tab was asked after the sender reconnected");
    assert.equal(results.length,items.length,JSON.stringify(results));
    rec("strict delivery after a reconnect",{calls:items.map(([t,input],i)=>[t,input,results[i]]),asked,other:seenOther});
  }

  // Consume-once audit through the grid route.
  const web={Authorization:"Bearer "+token,"Content-Type":"application/json","x-ppm-client":"web"};
  const grid=async id=>(await fetch("http://127.0.0.1:"+port+"/api/db/connections/"+id+"/grid",{method:"POST",headers:web,body:JSON.stringify({table:"items"})})).status;
  const audited=()=>{try{const d=new Database(home+"/query-audit.db",{readonly:true});try{return d.query("SELECT actor,source,status,connection_id,operation FROM query_log ORDER BY id").all();}finally{d.close();}}catch{return [];}};
  const mark=audited().length;
  const since=()=>audited().slice(mark);
  rec("grid: the user's own browsing",[await grid(shop),since()]);
  await run("audit: open a table",[open({kind:"database",target:{connectionId:shop,table:"items"}})]);
  rec("grid: first page after an open",[await grid(shop),since()]);
  rec("grid: the next page",[await grid(shop),since()]);
  await run("audit: refused opens note nothing",[open({kind:"database",target:{connectionId:hidden,table:"items"}}),open({kind:"database",target:{connectionId:shop,table:"a\nb"}}),open({kind:"database",target:{connectionId:shop}})]);
  rec("grid: after refused opens",[await grid(shop),since().length]);
  await run("audit: two opens of one table",[open({kind:"database",target:{connectionId:shop,table:"items"}}),open({kind:"database",target:{connectionId:shop,table:"items"}})]);
  rec("grid: two audited pages, then none",[await grid(shop),await grid(shop),await grid(shop),since().length]);
  assert.equal(since().filter(r=>r.actor==="agent").length,3,"one audit per open of a table");
  return kit.log;
});
