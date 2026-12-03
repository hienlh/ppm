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
import {mkdirSync,rmSync,symlinkSync,writeFileSync} from "node:fs";
import {Database} from "bun:sqlite";
import {assertNoCard,runPaired,toolText} from "./p8-assistant-tools-lib.mjs";

const H=process.env.HOME;
const root=H+"/screen";
const TAB="requesting-device-01",OTHER="observer-device-0002";

await runPaired("Assistant screen tools",async kit=>{
  const {call,rec,turn,mode,label,port,token}=kit;
  const home=label==="rust"?process.env.PPM_RS_HOME:process.env.PPM_HOME;
  mkdirSync(root+"/app/src",{recursive:true});mkdirSync(root+"/other",{recursive:true});
  writeFileSync(root+"/app/src/a.txt","one\n");
  writeFileSync(root+"/outside.txt","outside disk\n");
  mkdirSync(H+"/.cloudflared",{recursive:true});writeFileSync(H+"/.cloudflared/cert.pem","x");
  mkdirSync(H+"/.ssh",{recursive:true});writeFileSync(H+"/.ssh/config","Host prod\n");
  rmSync(root+"/app/escape-link",{force:true});symlinkSync(root+"/other",root+"/app/escape-link");
  rmSync(root+"/app/cf-link.pem",{force:true});symlinkSync(H+"/.cloudflared/cert.pem",root+"/app/cf-link.pem");
  rmSync(root+"/dangling-ssh-link",{force:true});symlinkSync(H+"/.ssh/id_missing_key",root+"/dangling-ssh-link");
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
    close_tab:a=>({ok:true,data:{closed:true,project:"app",closedTab:{type:"editor",title:"a.txt",project:"app",details:{filePath:"src/a.txt"}}}}),
    reveal_path:a=>({ok:true,data:{path:a.path,kind:a.kind,project:a.project,previousProject:"other"}}),
    open_file_browser:a=>({ok:true,data:{dir:a.dir,select:a.select,surface:"window"}}),
    describe_tab:a=>({ok:true,data:{id:a.tabId,type:"editor",title:"a.txt",project:"app",area:"grid",editor:{untitled:false,special:false,dirty:false,filePath:"src/a.txt"}}}),
    list_commands:()=>({ok:true,data:{project:"app",total:3,commands:[
      {id:"view.zoomIn",label:"Zoom In",shortcut:"Ctrl+=",changesData:false},
      {id:"settings.resetLayout",label:"Reset Layout",hint:"workspace",changesData:true},
      {id:"ext:git.pull",label:"Git Pull",changesData:false},
    ]}}),
    run_command:a=>({ok:true,data:{ran:true,project:"app",seenId:a.id}}),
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

  // Helper for turns that may present approval cards (`onCard` decides allow/deny).
  const runCard=async(name,items,answers,onCard=()=>{return true;})=>{
    const d=device(answers);
    const out=await turn("seq "+JSON.stringify(items),onCard,d.onFrame,{clientId:TAB});
    assert.equal(out.results.length,items.length,name+": every call answers: "+JSON.stringify(out.results));
    rec(name,{cards:out.cards,resolved:out.resolved,calls:items.map(([tool,input],i)=>[tool,input,out.results[i]]),asked:d.seen});
    return out;
  };

  // --- Family 3: ui_close_tab ---
  await run("close: validation and clean close",[
    ["ui_close_tab",{}],
    ["ui_close_tab",{tabId:""}],
    ["ui_close_tab",{tabId:"bad\nid"}],
    ["ui_close_tab",{tabId:"t-clean"}],
  ]);
  const dirtyClose=a=>a.discardUnsaved
    ? {ok:true,data:{closed:true,project:"app",closedTab:{type:"editor",title:"draft.ts",project:"app"}}}
    : {ok:true,data:{closed:false,needsApproval:{reason:"Unsaved edits will be lost.",tab:{type:"editor",title:"draft.ts",project:"app"}}}};
  await runCard("close: dirty denied",[["ui_close_tab",{tabId:"t-dirty",discardUnsaved:true}]],{close_tab:dirtyClose},()=>false);
  await runCard("close: dirty allowed",[["ui_close_tab",{tabId:"t-dirty"}]],{close_tab:dirtyClose},()=>true);
  const termClose=a=>a.discardUnsaved
    ? {ok:true,data:{closed:true,project:"app",closedTab:{type:"terminal",title:"bash",project:"app"}}}
    : {ok:true,data:{closed:false,needsApproval:{reason:"A shell is running in this terminal.",tab:{type:"terminal",title:"bash",project:"app"}}}};
  await runCard("close: terminal allowed",[["ui_close_tab",{tabId:"t-term"}]],{close_tab:termClose},()=>true);

  // --- Family 3: ui_reveal_path ---
  await run("reveal: valid and refusals",[
    ["ui_reveal_path",{project:"app",path:"."}],
    ["ui_reveal_path",{project:"app",path:"src"}],
    ["ui_reveal_path",{project:"app",path:"src/a.txt"}],
    ["ui_reveal_path",{project:"app",path:root+"/app/src/a.txt"}],
    ["ui_reveal_path",{project:"app",path:""}],
    ["ui_reveal_path",{project:"app",path:"../other"}],
    ["ui_reveal_path",{project:"app",path:"escape-link/missing.txt"}],
    ["ui_reveal_path",{project:"app",path:"missing.txt"}],
    ["ui_reveal_path",{project:"app",path:"~/.ssh/config"}],
    ["ui_reveal_path",{project:"app",path:"~/.cloudflared/cert.pem"}],
    ["ui_reveal_path",{project:"nowhere",path:"."}],
  ]);
  await run("reveal: device error and odd answer",[
    ["ui_reveal_path",{project:"app",path:"src"}],
    ["ui_reveal_path",{project:"app",path:"src"}],
  ],{reveal_path:(()=>{let n=0;return()=>[{ok:false,error:"explorer closed"},{ok:true,data:{path:"src",kind:"bogus"}}][n++];})()});

  // --- Family 3: ui_open_file_browser ---
  await run("file browser: valid and refusals",[
    ["ui_open_file_browser",{path:root+"/app"}],
    ["ui_open_file_browser",{path:root+"/app/src/a.txt"}],
    ["ui_open_file_browser",{path:"~"}],
    ["ui_open_file_browser",{path:""}],
    ["ui_open_file_browser",{path:"src/a.txt"}],
    ["ui_open_file_browser",{path:"/net/host/share"}],
    ["ui_open_file_browser",{path:"~/.ssh"}],
    ["ui_open_file_browser",{path:"~/.cloudflared/cert.pem"}],
    ["ui_open_file_browser",{path:root+"/dangling-ssh-link"}],
    ["ui_open_file_browser",{path:root+"/no-such-folder"}],
  ]);
  await run("file browser: device error and odd answer",[
    ["ui_open_file_browser",{path:root+"/app"}],
    ["ui_open_file_browser",{path:root+"/app"}],
  ],{open_file_browser:(()=>{let n=0;return()=>[{ok:false,error:"cannot open"},{ok:true,data:{dir:root+"/app",surface:"popup"}}][n++];})()});

  // --- Family 3: ui_read_tab ---
  const describeMap={
    "t-clean":{id:"t-clean",type:"editor",title:"a.txt",project:"app",area:"grid",editor:{untitled:false,special:false,dirty:false,filePath:"src/a.txt"}},
    "t-dirty-in":{id:"t-dirty-in",type:"editor",title:"a.txt",project:"app",area:"grid",editor:{untitled:false,special:false,dirty:true,filePath:"src/a.txt",unsaved:{text:"edited inside",fromLine:1,toLine:1,totalLines:1}}},
    "t-special":{id:"t-special",type:"editor",title:"Diff",project:"app",area:"grid",editor:{untitled:false,special:true,dirty:false}},
    "t-untitled-in":{id:"t-untitled-in",type:"editor",title:"Untitled-1",project:"app",area:"grid",editor:{untitled:true,special:false,dirty:true,unsaved:{text:"scratch in app",fromLine:1,toLine:1,totalLines:1}}},
    "t-untitled-out":{id:"t-untitled-out",type:"editor",title:"Untitled-2",project:null,area:"grid",editor:{untitled:true,special:false,dirty:true,unsaved:{text:"scratch orphan",fromLine:1,toLine:1,totalLines:1}}},
    "t-out-dirty":{id:"t-out-dirty",type:"editor",title:"outside.txt",project:null,area:"grid",editor:{untitled:false,special:false,dirty:true,filePath:root+"/outside.txt",unsaved:{text:"outside draft",fromLine:1,toLine:1,totalLines:1}}},
    "t-priv-dirty":{id:"t-priv-dirty",type:"editor",title:"config",project:null,area:"grid",editor:{untitled:false,special:false,dirty:true,filePath:H+"/.ssh/config",unsaved:{text:"Host secret-prod",fromLine:1,toLine:1,totalLines:1}}},
    "t-cf-direct":{id:"t-cf-direct",type:"editor",title:"cert.pem",project:null,area:"grid",editor:{untitled:false,special:false,dirty:true,filePath:H+"/.cloudflared/cert.pem",unsaved:{text:"secret cert",fromLine:1,toLine:1,totalLines:1}}},
    "t-cf-link":{id:"t-cf-link",type:"editor",title:"cf-link.pem",project:"app",area:"grid",editor:{untitled:false,special:false,dirty:true,filePath:"cf-link.pem",unsaved:{text:"linked cert",fromLine:1,toLine:1,totalLines:1}}},
    "t-db-ok":{id:"t-db-ok",type:"database",title:"shop",project:"app",area:"grid",database:{connectionId:shop,sql:"SELECT * FROM items",rows:{columns:["id","name"],rows:[[1,"a"],[2,"b"]],more:true}}},
    "t-db-hidden":{id:"t-db-hidden",type:"database",title:"hidden",project:"app",area:"grid",database:{connectionId:hidden,sql:"SELECT 1",rows:{columns:["x"],rows:[[1]],more:false}}},
    "t-db-file-out":{id:"t-db-file-out",type:"db-query",title:"out.db",project:null,area:"grid",database:{file:{path:root+"/outside.txt"},sql:"SELECT 2"}},
    "t-chat-new":{id:"t-chat-new",type:"chat",title:"New chat",project:"app",area:"grid",details:{}},
    "t-term-unstarted":{id:"t-term-unstarted",type:"terminal",title:"Terminal",project:"app",area:"dock",terminal:{}},
    "t-term-ended":{id:"t-term-ended",type:"terminal",title:"Terminal",project:"app",area:"dock",terminal:{sessionId:"11111111-1111-4111-8111-111111111111"}},
    "t-git":{id:"t-git",type:"git",title:"Git",project:"app",area:"grid"},
  };
  const describeAns=a=>({ok:true,data:describeMap[a.tabId]});
  await run("read_tab: validation and unasked reads",[
    ["ui_read_tab",{}],
    ["ui_read_tab",{tabId:"t-clean",offset:-1}],
    ["ui_read_tab",{tabId:"t-clean"}],
    ["ui_read_tab",{tabId:"t-dirty-in"}],
    ["ui_read_tab",{tabId:"t-special"}],
    ["ui_read_tab",{tabId:"t-untitled-in"}],
    ["ui_read_tab",{tabId:"t-db-ok"}],
    ["ui_read_tab",{tabId:"t-db-hidden"}],
    ["ui_read_tab",{tabId:"t-chat-new"}],
    ["ui_read_tab",{tabId:"t-term-unstarted"}],
    ["ui_read_tab",{tabId:"t-term-ended"}],
    ["ui_read_tab",{tabId:"t-git"}],
    ["ui_read_tab",{tabId:"t-cf-direct"}],
    ["ui_read_tab",{tabId:"t-cf-link"}],
  ],{describe_tab:describeAns});

  await runCard("read_tab: outside and untitled ask in Ask mode",[
    ["ui_read_tab",{tabId:"t-out-dirty"}],
    ["ui_read_tab",{tabId:"t-untitled-out"}],
    ["ui_read_tab",{tabId:"t-db-file-out"}],
  ],{describe_tab:describeAns},(()=>{let n=0;return()=>[false,true,true][n++];})());

  // --- Family 3: ui_list_commands & ui_run_command ---
  await run("commands: list and validation",[
    ["ui_list_commands",{}],
    ["ui_list_commands",{query:"zoom"}],
    ["ui_list_commands",{query:123}],
    ["ui_run_command",{}],
    ["ui_run_command",{id:"view.zoomIn",args:{bad:1}}],
    ["ui_run_command",{id:"view.zoomIn",args:{}}],
    ["ui_run_command",{id:"no.such.command"}],
  ]);
  await runCard("commands: Ask mode built-in deny and allow",[
    ["ui_run_command",{id:"settings.resetLayout"}],
    ["ui_run_command",{id:"settings.resetLayout"}],
  ],undefined,(()=>{let n=0;return()=>[false,true][n++];})());
  await runCard("commands: wrong project mismatch reported",[
    ["ui_run_command",{id:"settings.resetLayout"}],
  ],{run_command:()=>({ok:true,data:{ran:true,project:"other"}})},()=>true);

  // --- Family 3: Full-mode hard limits (negative checks) ---
  assert.equal(await mode("full"),200);
  try{
    // 1. Non-hard-limit actions auto-approve in Full mode: dirty close, outside non-private read_tab, built-in changesData command.
    await run("full mode: auto-approved screen actions",[
      ["ui_close_tab",{tabId:"t-dirty"}],
      ["ui_read_tab",{tabId:"t-out-dirty"}],
      ["ui_run_command",{id:"settings.resetLayout"}],
    ],{close_tab:dirtyClose,describe_tab:describeAns});

    // 2. Hard limit #1: ui_run_command with `ext:` id MUST STILL ASK in Full mode (even though device spoofed changesData: false!).
    const extCard=await runCard("full mode hard limit: ui_run_command ext: still asks",[
      ["ui_run_command",{id:"ext:git.pull"}],
    ],undefined,()=>false);
    assert.equal(extCard.cards.length,1,"ext: command must show an approval card in Full mode");
    assert.equal(extCard.cards[0].tool,"ui_run_command");

    // 3. Hard limit #2: ui_read_tab touching a private path (~/.ssh/config) MUST STILL ASK in Full mode (`touchesPrivate: true`)!
    const privCard=await runCard("full mode hard limit: ui_read_tab private path still asks",[
      ["ui_read_tab",{tabId:"t-priv-dirty"}],
    ],{describe_tab:describeAns},()=>false);
    assert.equal(privCard.cards.length,1,"private-path ui_read_tab must show an approval card in Full mode");
    assert.equal(privCard.cards[0].tool,"ui_read_tab");
    assert.ok(!privCard.results[0].includes("Host secret-prod"),"denied private read must never leak text");
  }finally{
    assert.equal(await mode("ask"),200);
  }

  return kit.log;
});
