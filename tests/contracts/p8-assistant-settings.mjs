// Paired Assistant settings contract: the same requests against Rust (8343) and TypeScript (8345), each on its own
// disposable home. Covers PUT /api/assistant/settings (validation order, secret keeping, origin binding, keys a body
// leaves out), GET /api/assistant/settings-changes and POST .../:id/undo. The change-log rows are seeded straight into
// each database (the tools that write them are reached through the Assistant's MCP endpoint, which is not on HTTP);
// an undo then writes through the real pane routes on both sides. Transcripts are normalised (clock values, generated
// ids, the provider list, which depends on the binaries on PATH) and must be identical, step by step.
import assert from "node:assert/strict";
import {Database} from "bun:sqlite";

const servers=[
  ["rust",Number(process.env.PPM_RS_PORT),process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
  ["ts",Number(process.env.PPM_RS_PORT)+2,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
];
// The next-step box's two questions (ppm/155), the suggestions under a chat and "open for you" (ppm/152) and the learning
// ones (ppm/154: the run reviewer, the daily card, auto-save, archiving unused lessons) and find_references (ppm/245) only
// ppm-rs asks: left out of the
// feature-intros answers.
const RUST_ONLY_INTROS=["next-step-box-2026-12","next-step-fallback-2026-12","next-message-suggestions-2026-12","open-for-user-2026-12",
  "learning-2026-12","learning-daily-card-2026-12","learning-auto-save-2026-12","learning-unused-archive-2026-12",
  "find-references-2026-12"];
// Voice replies' intro text is ppm-rs's own (ppm/156: the browser voice reads with nothing to install, which the TS
// text, "Once the voice engine is installed…", no longer says). Each side's body is still compared, against the text that
// side is meant to serve: the body is replaced by one placeholder only when it is exactly that text, so any other wording
// (a ppm-rs body that went back to the TS text, a TS body that changed) stays in the transcript and fails the comparison.
const OWN_TEXT_INTROS={"voice-replies-2026-12":{
  rust:"Every answer has a Listen button beside Reply that reads it aloud with your browser's or phone's own voice, with nothing to install (or with the PPM voice on this computer, if you install it in Settings → Voice). Turn this on to have the answer to each voice message read aloud by itself, in the tab you sent it from. Voice notes on the PPM Assistant's Telegram bot need the PPM voice. The written answer stays as it is.",
  ts:"Once the voice engine is installed (Settings → Voice Input), every answer has a Listen button beside Reply that reads a short spoken version of it on this machine. Turn this on to have the answer to each voice message read aloud and played by itself, and sent as a voice note on the PPM Assistant's Telegram bot. The written answer stays as it is; each spoken version uses one short Claude Haiku call.",
}};
const norm=(value,side)=>JSON.parse(JSON.stringify(value,(key,v)=>key==="providers"&&Array.isArray(v)?"<providers>"
    :OWN_TEXT_INTROS[v?.id]&&v.body===OWN_TEXT_INTROS[v.id][side]?{...v,body:"<own text>"}
    :RUST_ONLY_INTROS.includes(key)?undefined
    :Array.isArray(v)?v.filter(x=>!RUST_ONLY_INTROS.includes(x)&&!RUST_ONLY_INTROS.includes(x?.id)):v)
  .replace(/"(at|undoneAt)":\d+/g,'"$1":"T"')
  .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g,"UUID"));
const DAY=86_400_000;

async function scenario(label,port,token,home,file){
  const log=[];
  const base="http://127.0.0.1:"+port;
  const headers={Authorization:"Bearer "+token,"Content-Type":"application/json"};
  const call=async(method,path,body,raw)=>{
    const response=await fetch(base+path,{method,headers,body:raw!==undefined?raw:body===undefined?undefined:JSON.stringify(body)});
    let json=null;try{json=await response.json();}catch{}
    return [response.status,json];
  };
  const rec=(name,value)=>log.push([name,norm(value,label)]);
  const put=(body,raw)=>call("PUT","/api/assistant/settings",body,raw);
  const settings=async()=>(await call("GET","/api/assistant/settings"))[1].data.settings;
  const server=(name,extra={})=>({name,transport:"stdio",command:"run",...extra});

  assert.equal((await fetch(base+"/api/assistant/settings",{method:"PUT",body:"{}"})).status,401);
  assert.equal((await fetch(base+"/api/assistant/settings-changes")).status,401);
  assert.equal((await fetch(base+"/api/assistant/settings-changes/1/undo",{method:"POST"})).status,401);

  // PUT: bodies that are not settings.
  rec("put not json",await put(undefined,"{"));
  rec("put empty body",await put(undefined,""));
  rec("put null",await put(undefined,"null"));
  rec("put array",await put([]));
  rec("put string",await put(undefined,'"x"'));

  // PUT: every problem at once, in the order the reference reports them.
  rec("put many errors",await put({
    default_provider:"a b",instructions:3,mcp_servers:[server("a",{command:""}),{name:"b",transport:"http",url:"ftp://x"},{name:"c",transport:"pipe"},5],
    manager_default_mode:"x",manager_template:3,restart_news:"x",auto_readonly_commands:1,act_on_own:"y",timezone:"Nowhere/Land",permission_mode:"x",
    db_write_connections:[1,"a",0],settings_tools:"x",providers:{"a b":{},ok:{model:3,effort:"x"},fine:5},persona:{name:3,address_forms:[{self:"a"},5],soul:3},
    quiet_hours:{enabled:1,start:"9",end:"25:00"},digest:{enabled:"x",time:"1"},report_file_dirs:["rel","//unc","/ok",3],
  }));
  rec("put persona too long",await put({persona:{name:"n".repeat(33),soul:"s".repeat(2001),address_forms:Array.from({length:13},(_,i)=>({user:"u"+i}))}}));
  rec("put instructions too long",await put({instructions:"x".repeat(8001)}));
  rec("put instructions limit",await put({instructions:"x".repeat(8000)}));
  rec("put template too long",await put({manager_template:"é".repeat(8193)}));
  rec("put too many servers",await put({mcp_servers:Array.from({length:21},(_,i)=>server("s"+i))}));
  rec("put limit of servers",await put({mcp_servers:Array.from({length:20},(_,i)=>server("s"+i))}));
  for(const name of ["","a b","-a","a__b","ppm-assistant","PPM_Assistant_","ppm-sessions-","x".repeat(49)])rec("put server name "+name.slice(0,12),await put({mcp_servers:[server(name)]}));
  rec("put duplicate names",await put({mcp_servers:[server("x"),server("X"),server("x_")]}));
  rec("put server shapes",await put({mcp_servers:[
    server("a",{args:"x"}),server("b",{args:[1]}),server("c",{args:Array.from({length:65},()=>"a")}),server("d",{env:[]}),server("e",{env:{"1x":"v"}}),server("f",{env:{K:3}}),
    server("g",{env:{K:"v".repeat(8193)}}),{name:"h",transport:"http",url:"not a url"},{name:"i",transport:"http",url:"https://x",headers:{"X-A":"a\nb","bad key":"v"}},
    {name:"j",transport:"http",url:"https://x",headers:Object.fromEntries(Array.from({length:33},(_,i)=>["H"+i,"v"]))},
  ]}));
  rec("put a clean save",await put({mcp_servers:[]}));

  // Secrets: kept on a blank for the same server, never reused for another origin or transport.
  const saved=await put({mcp_servers:[
    server("tools",{env:{KEY:"secret-a"}}),{name:"web",transport:"http",url:"https://a.example/x",headers:{Authorization:"Bearer one"}},
  ]});
  rec("put with secrets",saved);
  const [stdioId,httpId]=saved[1].data.settings.mcp_servers.map(s=>s.id);
  rec("put blank keeps (rename, same origin)",await put({mcp_servers:[
    server("renamed",{id:stdioId,env:{KEY:""}}),{id:httpId,name:"web",transport:"http",url:"https://a.example/y",headers:{Authorization:""}},
  ]}));
  rec("put blank for a new key",await put({mcp_servers:[server("renamed",{id:stdioId,env:{KEY:"",OTHER:""}})]}));
  for(const url of ["https://b.example/x","https://a.example:8443/x","http://a.example/x"])rec("put origin moved "+url,await put({mcp_servers:[{id:httpId,name:"web",transport:"http",url,headers:{Authorization:""}}]}));
  rec("put origin moved but retyped",await put({mcp_servers:[{id:httpId,name:"web",transport:"http",url:"https://b.example/x",headers:{Authorization:"Bearer two"}}]}));
  rec("put transport switched",await put({mcp_servers:[{id:stdioId,name:"renamed",transport:"http",url:"https://a.example",headers:{KEY:""}}]}));
  rec("put blank under an unknown id",await put({mcp_servers:[server("n",{id:"not-stored",env:{KEY:""}})]}));
  rec("put id used twice",await put({mcp_servers:[server("p",{id:httpId,env:{K:"1"}}),server("q",{id:httpId,env:{K:"2"}})]}));
  rec("get masks",await call("GET","/api/assistant/settings"));

  // Keys a body leaves out keep their saved value; a key named decides it.
  rec("put sets many",await put({
    digest:{enabled:false,time:"06:30"},quiet_hours:{enabled:true,start:"21:00",end:"06:00"},persona:{name:" Mi\u2028Bot ",address_forms:[{user:"anh",self:"em",when:"always"}],soul:"calm"},
    act_on_own:true,restart_news:false,manager_default_mode:"plan",manager_template:"# rules",db_write_connections:[3,3,2],report_file_dirs:["/a","/a","~/b","C:\\c"],
    timezone:"Asia/Ho_Chi_Minh",permission_mode:"full",settings_tools:true,instructions:"hello",providers:{claude:{model:" opus ",effort:"max"},codex:{effort:"low"},x:{}},
  }));
  rec("put leaves keys out",await put({instructions:"second"}));
  rec("put null un-chooses",await put({permission_mode:null,settings_tools:false,timezone:"",act_on_own:null,db_write_connections:null,persona:null}));
  rec("get after nulls",await call("GET","/api/assistant/settings"));
  rec("put main_session is kept",await put({main_session:{provider_id:"claude",session_id:"abc"},instructions:"third"}));
  rec("feature intros after settings",await call("GET","/api/feature-intros"));
  rec("put permission_mode ask",await put({permission_mode:"ask"}));
  rec("put settings_tools on",await put({settings_tools:true}));
  rec("feature intros after switches",await call("GET","/api/feature-intros"));

  // Settings changes: empty, argument checks, undo.
  const now=Date.now();
  rec("changes empty",await call("GET","/api/assistant/settings-changes"));
  for(const id of ["0","abc","1.5","-1","99","1e0"])rec("undo before any "+id,await call("POST","/api/assistant/settings-changes/"+id+"/undo"));

  const db=new Database(home+"/"+file);
  const insert=db.query("INSERT INTO assistant_setting_changes (at,session_id,origin,approval,kind,key,label,before_json,after_json,before_text,after_text,note,undoes,undone_at,undone_by) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)");
  const row=(key,label,before,after,extra={})=>insert.run(extra.at??now,extra.session??"s1",extra.origin??"ppm",extra.approval??"full",extra.kind??"setting",key,label,
    before===undefined?null:JSON.stringify(before),after===undefined?null:JSON.stringify(after),extra.beforeText??null,extra.afterText??null,extra.note??null,extra.undoes??null,extra.undoneAt??null,extra.undoneBy??null);
  // The settings the rows describe, as they stand now.
  for(const [method,path,body] of [
    ["PUT","/api/settings/device-name",{device_name:"New"}],["PUT","/api/settings/config-key",{key:"log_level",value:"warn"}],
    ["PUT","/api/settings/theme",{style:"slate",mode:"dark"}],["PUT","/api/notifications/settings",{delay_seconds:5}],
    ["PATCH","/api/settings/files",{useIgnoreFiles:false}],
  ])rec("arrange "+path,await call(method,path,body));
  row("device_name","General → Device name","Old","New",{beforeText:"Old",afterText:"New"});                       // 1 undoable
  row("log_level","General → Log level","info","debug",{beforeText:"info",afterText:"debug",origin:"telegram",approval:"card"}); // 2 moved (now warn)
  row("theme.mode","Appearance → Light or dark","light","dark",{beforeText:"Light",afterText:"Dark"});                 // 3 undoable
  row("notifications.delay_seconds","Notifications → Wait before notifying",60,5,{beforeText:"60 seconds",afterText:"5 seconds"}); // 4 undoable
  row("files.use_ignore_files","File Filters → Follow .gitignore",true,false,{beforeText:"On",afterText:"Off"});          // 5 undoable
  row("device_name","General → Device name","Older","Old",{beforeText:"Older",afterText:"Old",undoneAt:now,undoneBy:99});  // 6 undone
  row("whisper","Voice Input → Whisper",undefined,undefined,{kind:"install",note:"downloaded"});                          // 7 install
  row("whisper","Voice Input → Whisper",undefined,undefined,{kind:"uninstall"});                                          // 8 uninstall
  row("device_name","General → Device name",undefined,"New",{beforeText:null,afterText:"New"});                          // 9 no old value
  row("device_name","General → Device name","x".repeat(101),"New");                                                       // 10 old value invalid
  row("auth.token","General → Access token","a","b");                                                                      // 11 refused setting
  row("session_trace.retention_days","Storage → Keep session traces for",0,30);                                           // 12 invalid old
  row("device_name","General → Device name","Newer","Old",{undoes:6});                                                    // 13 an undo row
  row("assistant.digest.time","PPM Assistant → Morning digest time","08:00","06:30",{beforeText:"08:00",afterText:"06:30"}); // 14 undoable
  row("assistant.instructions","PPM Assistant → Instructions","","third",{approval:"card"});                                // 15 undoable
  row("old","Old row","a","b",{at:now-91*DAY});                                                                            // 16 old (pruned only on write)
  db.close();

  rec("changes listed",await call("GET","/api/assistant/settings-changes"));
  for(const query of ["limit=2","limit=0","limit=abc","limit=","limit=1.5","limit=600","limit=3&limit=9"])rec("changes "+query,await call("GET","/api/assistant/settings-changes?"+query));

  // Undo: a moved value is left alone, the others are put back through the pane's own route.
  for(const id of [2,6,7,8,9,10,11,12,13])rec("undo blocked "+id,await call("POST","/api/assistant/settings-changes/"+id+"/undo"));
  for(const id of [1,3,4,5,14])rec("undo "+id,await call("POST","/api/assistant/settings-changes/"+id+"/undo"));
  rec("undo again",await call("POST","/api/assistant/settings-changes/1/undo"));
  rec("changes after undo",await call("GET","/api/assistant/settings-changes?limit=500"));
  rec("theme after undo",await call("GET","/api/settings/theme"));
  rec("notifications after undo",await call("GET","/api/notifications/settings"));
  rec("assistant after undo",[200,{digest:(await settings()).digest,instructions:(await settings()).instructions}]);

  // A write that now fails leaves the change undoable; a refused value is never offered.
  rec("arrange moved",await call("PUT","/api/settings/device-name",{device_name:"Moved"}));
  const again=new Database(home+"/"+file);
  again.query("INSERT INTO assistant_setting_changes (at,origin,approval,kind,key,label,before_json,after_json) VALUES (?,'ppm','full','setting','device_name','General → Device name',?,?)").run(Date.now(),JSON.stringify("Old"),JSON.stringify("Moved"));
  again.close();
  rec("undo after another change",await call("POST","/api/assistant/settings-changes/17/undo"));
  rec("changes final",await call("GET","/api/assistant/settings-changes?limit=3"));
  return log;
}

const logs=[];
for(const [label,port,home,file,query] of servers){
  assert.ok(home&&home.startsWith("/scratch/"),"scratch home required");
  const db=new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(query).get();
  db.close();
  const log=await scenario(label,port,token,home,file);
  console.log("RAN assistant settings scenario",label,port,log.length,"steps");
  logs.push([label,log]);
}
const [[,rust],[,ts]]=logs;
assert.equal(rust.length,ts.length);
for(let i=0;i<rust.length;i++){
  try{assert.deepEqual(rust[i],ts[i]);}
  catch(error){console.error("step",i,rust[i][0]);console.error("rust",JSON.stringify(rust[i][1]));console.error("ts  ",JSON.stringify(ts[i][1]));throw error;}
}
console.log("PASS Assistant settings PUT, settings changes and undo match the reference");
