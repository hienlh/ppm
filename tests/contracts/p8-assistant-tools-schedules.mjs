// Paired contract for the Assistant's schedule tools (schedules_list, schedule_get, schedule_save, schedule_delete,
// schedule_run_now, schedule_propose_script) and project-chat session_schedule_* tools against the pinned TypeScript.
// Regression assertions, each also compared step by step with the reference:
//  - path confinement / private data: a schedule is changed only when its folder IS a registered project (never a folder
//    inside one, never the Assistant's own project); reads name the project or null and never ask;
//  - matching approvals: the card shows the whole prompt or stored script, the cron with its next runs and zone, the mode
//    (with a warning in bypass / unattended script) and exactly the values that will be stored; only an Allow changes
//    anything; a Deny or a stopped turn leaves every schedule as it was; a schedule or template file edited while the card
//    waited stops the call (`stale`);
//  - clean-turn pause runs without a card; untrusted-turn pause asks;
//  - script schedules show the stored script with `reviewInPpm` (never allowed via `chat_answer_approval`);
//  - project-chat `session_schedule_*` tools stay confined to their own chat/project and are hidden from Assistant chats;
//  - Full mode: a user-started turn needs no card, the eleventh action of a turn asks again.
import assert from "node:assert/strict";
import {mkdirSync,rmSync,symlinkSync,writeFileSync} from "node:fs";
import {assertNoCard,runPaired,toolText} from "./p8-assistant-tools-lib.mjs";

const H=process.env.HOME;
const P=H+"/proj-sched";
const CRON="0 7 * * 1-5";
const SCRIPT_CRON="0 0 8 * * *";
const SAMPLE_SCRIPT="export default async function main(ctx) {\n  ctx.log('tick', ctx.inputs.env);\n}\n";
const sessionCall=(name,input={})=>`TOOL: ${JSON.stringify({name:`mcp__ppm-sessions__${name}`,input})}`;

await runPaired("Assistant schedule tools",async kit=>{
  const {call,rec,mode,turn,tool,refusals}=kit;
  for(const dir of ["alpha","beta","stray","stray/inner"])mkdirSync(P+"/"+dir,{recursive:true});
  await call("POST","/api/projects",{path:P+"/alpha",name:"alpha"});
  await call("POST","/api/projects",{path:P+"/beta",name:"beta"});

  const schedules=async()=>((await call("GET","/api/schedules"))[1].data??[]).map(s=>({
    id:s.id,name:s.name,kind:s.kind,cron:s.cron_expr,folder:s.project_path,prompt:s.prompt,mode:s.permission_mode,maxTurns:s.max_turns,
    timeoutMs:s.timeout_ms,enabled:s.enabled,by:s.created_by_session_id?"a chat":null,
  }));
  const save=(input,onCard)=>turn(tool("schedule_save",input),onCard);
  const del=(input,onCard)=>turn(tool("schedule_delete",input),onCard);
  const runNow=(input,onCard)=>turn(tool("schedule_run_now",input),onCard);
  const idOf=name=>schedules().then(l=>l.find(s=>s.name===name)?.id);

  assert.equal(await mode("ask"),200);

  // Reads ask nobody.
  const empty=await turn("seq "+JSON.stringify([["schedules_list",{}],["schedule_get",{id:1}]]));
  assertNoCard(empty,"reads");
  rec("reads: nothing yet",empty);

  // schedule_save: create. The card shows what will be stored; only Allow stores it.
  const made=await save({name:"Morning",cron:CRON,project:"alpha",prompt:"Summarise the overnight changes."});
  assert.equal(made.cards.length,1);
  assert.equal(made.cards[0].summary.body.text,"Summarise the overnight changes.");
  assert.equal(made.cards[0].summary.warning,"Every run executes every tool without asking, with nobody watching.","the default mode is bypass, and the card says so");
  rec("create: allow",made);
  rec("create: after allow",await schedules());
  const full=await save({name:" Options ",cron:"*/30 * * * *",project:"beta",prompt:"p",permissionMode:"plan",maxTurns:5,timeoutMinutes:2.5,enabled:false});
  assert.equal(full.cards.length,1);
  rec("create: with every option",full);
  rec("create: after options",await schedules());
  const denied=await save({name:"Denied",cron:CRON,project:"alpha",prompt:"x"},()=>false);
  assert.equal(denied.cards.length,1);
  rec("create: deny",denied);
  rec("create: stopped while the card waits",{...(await save({name:"Stopped",cron:CRON,project:"alpha",prompt:"x"},()=>"cancel")),done:undefined});
  rec("create: after deny and stop",await schedules());
  const bigPrompt="line one\n"+"p".repeat(5000);
  const bigCard=await save({name:"Big",cron:CRON,project:"alpha",prompt:bigPrompt},()=>false);
  assert.equal(bigCard.cards[0].summary.body.text,bigPrompt,"the prompt is shown whole, never cut");
  rec("create: a long prompt is shown whole",bigCard);

  await refusals("create: refused","schedule_save",[
    ["nothing",{}],
    ["only a name",{name:"x"}],
    ["no prompt",{name:"x",cron:CRON,project:"alpha"}],
    ["blank name",{name:"  ",cron:CRON,project:"alpha",prompt:"x"}],
    ["name with a newline",{name:"a\nb",cron:CRON,project:"alpha",prompt:"x"}],
    ["name too long",{name:"n".repeat(201),cron:CRON,project:"alpha",prompt:"x"}],
    ["blank cron",{name:"x",cron:" ",project:"alpha",prompt:"x"}],
    ["cron not text",{name:"x",cron:5,project:"alpha",prompt:"x"}],
    ["cron too long",{name:"x",cron:"* ".repeat(101),project:"alpha",prompt:"x"}],
    ["cron with too few fields",{name:"x",cron:"* * *",project:"alpha",prompt:"x"}],
    ["cron out of range",{name:"x",cron:"61 * * * *",project:"alpha",prompt:"x"}],
    ["cron with words",{name:"x",cron:"every day",project:"alpha",prompt:"x"}],
    ["unknown project",{name:"x",cron:CRON,project:"nope",prompt:"x"}],
    ["the Assistant's own project",{name:"x",cron:CRON,project:"__assistant__",prompt:"x"}],
    ["a project named by its folder",{name:"x",cron:CRON,project:P+"/alpha",prompt:"x"}],
    ["a folder inside a project",{name:"x",cron:CRON,project:P+"/alpha/../stray",prompt:"x"}],
    ["blank prompt",{name:"x",cron:CRON,project:"alpha",prompt:"  "}],
    ["prompt not text",{name:"x",cron:CRON,project:"alpha",prompt:5}],
    ["prompt too long",{name:"x",cron:CRON,project:"alpha",prompt:"p".repeat(20001)}],
    ["unknown mode",{name:"x",cron:CRON,project:"alpha",prompt:"x",permissionMode:"yolo"}],
    ["negative turns",{name:"x",cron:CRON,project:"alpha",prompt:"x",maxTurns:-1}],
    ["too many turns",{name:"x",cron:CRON,project:"alpha",prompt:"x",maxTurns:10001}],
    ["fractional turns",{name:"x",cron:CRON,project:"alpha",prompt:"x",maxTurns:1.5}],
    ["timeout too short",{name:"x",cron:CRON,project:"alpha",prompt:"x",timeoutMinutes:0.1}],
    ["timeout too long",{name:"x",cron:CRON,project:"alpha",prompt:"x",timeoutMinutes:10081}],
    ["timeout not a number",{name:"x",cron:CRON,project:"alpha",prompt:"x",timeoutMinutes:"soon"}],
    ["enabled not a boolean",{name:"x",cron:CRON,project:"alpha",prompt:"x",enabled:"yes"}],
    ["a script schedule",{kind:"script",name:"x",cron:CRON,project:"alpha",prompt:"x"}],
    ["a chat schedule",{kind:"session",name:"x",cron:CRON,project:"alpha",prompt:"x"}],
    ["an id that is not a number",{id:"one",name:"x"}],
    ["an id that is not whole",{id:1.5,name:"x"}],
    ["an id nobody has",{id:9999,name:"x"}],
  ],schedules);

  // Seed what the tools must not change: a schedule in a folder that is no project, and (when the route takes them) a
  // chat schedule and a script schedule.
  const strayMade=await call("POST","/api/schedules",{name:"Stray",cron_expr:CRON,project_path:P+"/stray",prompt:"stray prompt",permission_mode:"default",max_turns:null,timeout_ms:1800000,enabled:true});
  rec("seed: a schedule in an unregistered folder",strayMade);
  const insideMade=await call("POST","/api/schedules",{name:"Inside",cron_expr:CRON,project_path:P+"/alpha/../stray/inner",prompt:"inner prompt",permission_mode:"default",max_turns:null,timeout_ms:1800000,enabled:true});
  rec("seed: a schedule in a folder inside another",insideMade);
  const scriptMade=await call("POST","/api/schedules",{kind:"script",name:"Script",cron_expr:"0 8 * * *",project_path:P+"/alpha",prompt:"",script:"export default async function(ctx){ctx.log('hi');}",timeout_ms:60000,enabled:false});
  rec("seed: a script schedule",scriptMade);
  const sessionMade=await call("POST","/api/schedules",{kind:"session",name:"Chat",cron_expr:CRON,project_path:P+"/alpha",prompt:"remind me",target_session_id:(await call("POST","/api/project/alpha/chat/sessions",{providerId:"claude",title:"Target"}))[1]?.data?.id,enabled:true});
  rec("seed: a chat schedule",sessionMade);
  const all=await schedules();
  rec("seed: every schedule",all);
  const id=name=>all.find(s=>s.name===name)?.id??99999;

  // Reads: every schedule is visible, the project is named or null; the whole prompt and the runs come with schedule_get.
  const reads=await turn("seq "+JSON.stringify([
    ["schedules_list",{}],["schedules_list",{project:"alpha"}],["schedules_list",{project:"beta"}],["schedules_list",{project:"nope"}],
    ["schedule_get",{id:id("Morning")}],["schedule_get",{id:id("Stray"),runs:0}],["schedule_get",{id:id("Morning"),runs:51}],
    ["schedule_get",{id:9999}],["schedule_get",{}],["schedule_get",{id:id("Morning"),runs:"three"}],
  ]));
  assertNoCard(reads,"reads");
  rec("reads: list and get",reads);

  // schedule_save: edit.
  const rename=await save({id:id("Morning"),name:"Early"});
  assert.equal(rename.cards.length,1);
  assert.deepEqual(rename.cards[0].input,{id:id("Morning"),project:"alpha",name:"Early"});
  rec("edit: rename",rename);
  rec("edit: after rename",await schedules());
  const pause=await save({id:id("Morning"),enabled:false});
  assertNoCard(pause,"pause in a clean turn");
  rec("edit: pause in clean turn",pause);
  rec("edit: after a pause",await schedules());
  rec("edit: turn on",await save({id:id("Morning"),enabled:true}));
  // Reading an outside-text tool taints the turn, so a subsequent pause must ask on a card.
  const untrustedPause=await turn("seq "+JSON.stringify([["schedules_list",{}],["schedule_save",{id:id("Morning"),enabled:false}]]),()=>false);
  assert.equal(untrustedPause.cards.length,1,"pause after untrusted read must ask");
  assert.equal(untrustedPause.cards[0].summary.headline,'Pause the schedule "Early" in "alpha"');
  rec("edit: pause after untrusted read asks",untrustedPause);
  rec("edit: cron",await save({id:id("Morning"),cron:"30 6 * * *"}));
  rec("edit: prompt",await save({id:id("Morning"),prompt:"A different prompt."}));
  rec("edit: mode and limits",await save({id:id("Morning"),permissionMode:"acceptEdits",maxTurns:3,timeoutMinutes:10}));
  rec("edit: no turn limit",await save({id:id("Morning"),maxTurns:0}));
  rec("edit: move to another project",await save({id:id("Morning"),project:"beta"}));
  rec("edit: after the edits",await schedules());
  rec("edit: deny",await save({id:id("Morning"),name:"Denied rename"},()=>false));
  rec("edit: stopped",{...(await save({id:id("Morning"),name:"Stopped rename"},()=>"cancel")),done:undefined});
  rec("edit: after deny and stop",await schedules());
  rec("edit: changed while the card waited",await save({id:id("Morning"),name:"Racing"},async()=>{
    await call("PATCH","/api/schedules/"+id("Morning"),{prompt:"changed by someone else"});return true;
  }));
  rec("edit: after a change while waiting",await schedules());
  rec("edit: the scheduler's own writes are not an edit",await save({id:id("Morning"),name:"Quiet"},async()=>{
    await call("PATCH","/api/schedules/"+id("Morning"),{name:(await schedules()).find(s=>s.id===id("Morning")).name});return true;
  }));
  await refusals("edit: refused","schedule_save",[
    ["nothing would change",{id:id("Morning"),name:"Quiet"}],
    ["the same values",{id:id("Morning"),enabled:true,cron:"30 6 * * *"}],
    ["a folder that is no project",{id:id("Stray"),name:"x"}],
    ["a folder inside a project",{id:id("Inside"),name:"x"}],
    ["a chat schedule",{id:id("Chat"),name:"x"}],
  ],schedules);
  // Editing a script beyond renaming or pausing shows the stored script with `reviewInPpm`.
  const scriptEnableCard=await save({id:id("Script"),enabled:true},()=>false);
  assert.equal(scriptEnableCard.cards.length,1);
  assert.equal(scriptEnableCard.cards[0].summary.body.format,"code");
  assert.ok(scriptEnableCard.cards[0].summary.reviewInPpm);
  rec("edit: script turn on shows stored script",scriptEnableCard);
  const scriptRetimeCard=await save({id:id("Script"),cron:"0 9 * * *"},()=>false);
  assert.equal(scriptRetimeCard.cards[0].summary.body.format,"code");
  assert.ok(scriptRetimeCard.cards[0].summary.reviewInPpm);
  rec("edit: script retime shows stored script",scriptRetimeCard);
  const scriptMoveCard=await save({id:id("Script"),project:"beta"},()=>false);
  assert.equal(scriptMoveCard.cards[0].summary.body.format,"code");
  assert.ok(scriptMoveCard.cards[0].summary.reviewInPpm);
  rec("edit: script move shows stored script",scriptMoveCard);
  const scriptRename=await save({id:id("Script"),name:"Script renamed"});
  assert.equal(scriptRename.cards.length,1);
  assert.equal(scriptRename.cards[0].summary.reviewInPpm,undefined,"renaming a script does not add reviewInPpm");
  rec("edit: pausing or renaming a script is allowed",scriptRename);
  rec("edit: after the script rename",await schedules());

  // schedule_delete.
  const deleted=await del({id:id("Options")},()=>false);
  assert.equal(deleted.cards.length,1);
  rec("delete: deny",deleted);
  rec("delete: stopped",{...(await del({id:id("Options")},()=>"cancel")),done:undefined});
  rec("delete: after deny and stop",await schedules());
  rec("delete: changed while the card waited",await del({id:id("Options")},async()=>{
    await call("PATCH","/api/schedules/"+id("Options"),{name:"Options (edited)"});return true;
  }));
  rec("delete: allow",await del({id:id("Options")}));
  rec("delete: after allow",await schedules());
  await refusals("delete: refused","schedule_delete",[
    ["no id",{}],["an id nobody has",{id:9999}],["a folder that is no project",{id:id("Stray")}],["a folder inside a project",{id:id("Inside")}],
  ],schedules);
  rec("delete: a chat schedule can be removed",await del({id:id("Chat")}));

  // schedule_run_now.
  const run=await runNow({id:id("Morning")},()=>false);
  assert.equal(run.cards.length,1);
  rec("run now: deny",run);
  rec("run now: stopped",{...(await runNow({id:id("Morning")},()=>"cancel")),done:undefined});
  rec("run now: changed while the card waited",await runNow({id:id("Morning")},async()=>{
    await call("PATCH","/api/schedules/"+id("Morning"),{prompt:"edited after the card"});return true;
  }));
  await refusals("run now: refused","schedule_run_now",[
    ["no id",{}],["an id nobody has",{id:9999}],["a folder that is no project",{id:id("Stray")}],
  ],schedules);
  const scriptRunCard=await runNow({id:id("Script")},()=>false);
  assert.equal(scriptRunCard.cards.length,1);
  assert.equal(scriptRunCard.cards[0].summary.body.format,"code");
  assert.ok(scriptRunCard.cards[0].summary.reviewInPpm);
  rec("run now: script shows stored script",scriptRunCard);
  rec("run now: after everything",await schedules());

  // schedule_propose_script (Assistant MCP): inline fields, .ppm-schedule.json template, confinement, stale detection.
  const propose=(input,onCard)=>turn(tool("schedule_propose_script",input),onCard);
  const alphaTpl=P+"/alpha/watch.ppm-schedule.json";
  const betaTpl=P+"/beta/beta-watch.ppm-schedule.json";
  const strayTpl=P+"/stray/outside.ppm-schedule.json";
  const badExtFile=P+"/alpha/not-a-template.json";
  const promptTpl=P+"/alpha/prompt-only.ppm-schedule.json";
  const escapeLink=P+"/alpha/escape.ppm-schedule.json";
  const initialTpl=JSON.stringify({
    ppmScheduleTemplate:1,
    kind:"script",
    name:"Template Watch",
    description:"Watches alpha",
    mode:"tick",
    cron:SCRIPT_CRON,
    script:SAMPLE_SCRIPT,
    inputs:[{key:"env",label:"Env",type:"text",default:"dev"},{key:"limit",label:"Limit",type:"number",default:5}],
    values:{env:"staging",limit:10},
    timeoutMs:180000,
    permissionMode:"default",
  },null,2);
  writeFileSync(alphaTpl,initialTpl);
  writeFileSync(betaTpl,JSON.stringify({ppmScheduleTemplate:1,kind:"script",mode:"tick",name:"Beta Watch",cron:SCRIPT_CRON,script:SAMPLE_SCRIPT}));
  writeFileSync(strayTpl,JSON.stringify({ppmScheduleTemplate:1,kind:"script",mode:"tick",name:"Stray Watch",cron:SCRIPT_CRON,script:SAMPLE_SCRIPT}));
  writeFileSync(badExtFile,JSON.stringify({ppmScheduleTemplate:1,kind:"script",mode:"tick",name:"Wrong Ext",cron:SCRIPT_CRON,script:SAMPLE_SCRIPT}));
  writeFileSync(promptTpl,JSON.stringify({ppmScheduleTemplate:1,kind:"prompt",mode:"tick",name:"Prompt Only",cron:CRON,prompt:"hi"}));
  rmSync(escapeLink,{force:true});
  symlinkSync(strayTpl,escapeLink);

  await refusals("propose_script: refused","schedule_propose_script",[
    ["missing project",{name:"NoProj",cron:SCRIPT_CRON,script:SAMPLE_SCRIPT}],
    ["unknown project",{project:"nope",name:"X",cron:SCRIPT_CRON,script:SAMPLE_SCRIPT}],
    ["secret value given",{project:"alpha",name:"Sec",cron:SCRIPT_CRON,script:SAMPLE_SCRIPT,inputs:[{key:"tok",label:"Tok",type:"secret"}],inputValues:{tok:"secret123"}}],
    ["required secret input",{project:"alpha",name:"ReqSec",cron:SCRIPT_CRON,script:SAMPLE_SCRIPT,inputs:[{key:"tok",label:"Tok",type:"secret",required:true}]}],
    ["file and inline fields",{project:"alpha",file:alphaTpl,name:"Both"}],
    ["file outside registered projects",{project:"alpha",file:strayTpl}],
    ["symlink escaping registered projects",{project:"alpha",file:escapeLink}],
    ["wrong file suffix",{project:"alpha",file:badExtFile}],
    ["prompt template refused",{project:"alpha",file:promptTpl}],
    ["invalid timezone",{project:"alpha",name:"BadTz",cron:SCRIPT_CRON,timezone:"Mars/Olympus",script:SAMPLE_SCRIPT}],
    ["too frequent cron",{project:"alpha",name:"Fast",cron:"* * * * * *",script:SAMPLE_SCRIPT}],
  ],schedules);

  const inlineArgs={
    project:"alpha",
    name:"Inline Watch",
    description:"Checks alpha daily",
    cron:SCRIPT_CRON,
    timezone:"UTC",
    script:SAMPLE_SCRIPT,
    inputs:[{key:"env",label:"Env",type:"text",default:"dev"}],
    inputValues:{env:"prod"},
    timeoutMinutes:4,
    permissionMode:"default",
  };
  const propDeny=await propose(inlineArgs,()=>false);
  assert.equal(propDeny.cards.length,1);
  assert.equal(propDeny.cards[0].summary.body.format,"code");
  assert.ok(propDeny.cards[0].summary.reviewInPpm);
  rec("propose_script: inline deny",propDeny);
  rec("propose_script: inline stop",{...(await propose(inlineArgs,()=>"cancel")),done:undefined});
  const propAllow=await propose(inlineArgs,()=>true);
  assert.equal(propAllow.cards.length,1);
  rec("propose_script: inline allow",propAllow);
  const tplAllow=await propose({project:"alpha",file:alphaTpl,timezone:"UTC",inputValues:{env:"override"}},()=>true);
  assert.equal(tplAllow.cards.length,1);
  assert.equal(tplAllow.cards[0].input.file,alphaTpl);
  rec("propose_script: file allow with inputValues override",tplAllow);
  const tplStale=await propose({project:"alpha",file:alphaTpl,timezone:"UTC"},async()=>{
    writeFileSync(alphaTpl,initialTpl.replace("Watches alpha","Tampered while waiting"));
    return true;
  });
  rec("propose_script: stale when file changes while waiting",tplStale);
  writeFileSync(alphaTpl,initialTpl);
  // Also verify script edit stale when inputValues change while card waits.
  const inlineId=(await schedules()).find(s=>s.name==="Inline Watch")?.id;
  assert.ok(inlineId);
  const scriptStaleInputs=await save({id:inlineId,name:"Still Inline",cron:"0 0 9 * * *"},async()=>{
    await call("PATCH","/api/schedules/"+inlineId,{inputValues:{env:"mutated"}});
    return true;
  });
  rec("edit: script stale when inputValues change while waiting",scriptStaleInputs);

  // ppm-sessions session_schedule_* tools in an ordinary project chat, hidden from Assistant.
  assert.equal((await call("PUT","/api/settings/ai",{ppm_tools:{
    session_schedule_create:true,session_schedule_list:true,session_schedule_delete:true,
    session_schedule_set_enabled:true,session_schedule_propose_script:true,session_schedule_claim:true,
  }}))[0],200);
  const projectTurn=(project,sessionId,line,onCard)=>new Promise((resolve,reject)=>{
    const ws=new WebSocket("ws://127.0.0.1:"+kit.port+"/ws/project/"+encodeURIComponent(project)+"/chat/"+encodeURIComponent(sessionId)+"?providerId=claude&token="+encodeURIComponent(kit.token));
    const out={cards:[],results:[],done:null};
    let sent=false;
    const timer=setTimeout(()=>{ws.close();reject(Error("project turn timed out: "+line));},45000);
    ws.onmessage=async e=>{
      const f=JSON.parse(e.data);
      if(f.type==="session_state"&&!sent){
        sent=true;
        ws.send(JSON.stringify({type:"message",content:line,permissionMode:"bypassPermissions",clientMessageId:crypto.randomUUID()}));
      }
      if(f.type==="approval_request"){
        out.cards.push({tool:f.tool,input:f.input,summary:f.summary});
        const ans=await onCard(f);
        if(ans)await call("POST","/api/sessions-collab/approvals/"+encodeURIComponent(f.requestId),{answer:ans});
      }
      if(f.type==="tool_result")out.results.push(toolText(f.output));
      if(f.type==="done"){out.done=f.resultSubtype??null;clearTimeout(timer);ws.close();resolve(out);}
    };
  });
  const chatA=(await call("POST","/api/project/alpha/chat/sessions",{providerId:"claude",title:"Alpha Worker"}))[1].data.id;
  const chatA2=(await call("POST","/api/project/alpha/chat/sessions",{providerId:"claude",title:"Alpha Peer"}))[1].data.id;

  // Assistant chat cannot use session_schedule_list even when switches are on.
  const asstNoSched=await projectTurn("__assistant__",await kit.chat(),sessionCall("session_schedule_list",{}));
  assert.equal(asstNoSched.cards.length,0,"assistant cannot call session_schedule_list");
  rec("session_schedule: hidden from Assistant",asstNoSched);

  const ownCreate=await projectTurn("alpha",chatA,sessionCall("session_schedule_create",{cron:"0 8 * * 1-5",prompt:"Daily standup check",timezone:"UTC",name:"Standup"}));
  assert.equal(ownCreate.cards.length,0);
  rec("session_schedule: create own reminder",ownCreate);
  const ownId=JSON.parse(ownCreate.results[0]).id;

  const ownList=await projectTurn("alpha",chatA,sessionCall("session_schedule_list",{}));
  assert.equal(ownList.cards.length,0);
  rec("session_schedule: list own + projectSchedules",ownList);

  const ownOff=await projectTurn("alpha",chatA,sessionCall("session_schedule_set_enabled",{id:ownId,enabled:false}));
  assert.equal(ownOff.cards.length,0);
  rec("session_schedule: pause own reminder unasked",ownOff);

  const ownDel=await projectTurn("alpha",chatA,sessionCall("session_schedule_delete",{id:ownId}));
  assert.equal(ownDel.cards.length,0);
  rec("session_schedule: delete own reminder",ownDel);

  const claimOk=await projectTurn("alpha",chatA,sessionCall("session_schedule_claim",{id:id("Script")}));
  rec("session_schedule: claim unowned project script",claimOk);
  const claimSteal=await projectTurn("alpha",chatA2,sessionCall("session_schedule_claim",{id:id("Script")}));
  rec("session_schedule: second chat cannot steal claimed script",claimSteal);
  const claimOtherProj=await projectTurn("alpha",chatA,sessionCall("session_schedule_claim",{id:id("Morning")}));
  rec("session_schedule: claim other project schedule reads as missing",claimOtherProj);

  // Project-chat propose_script: file in beta is refused; valid inline shows reviewInPpm card;
  // chat_answer_approval cannot allow a reviewInPpm card; Deny leaves nothing created; file Allow creates it; stale file stops it.
  const crossFile=await projectTurn("alpha",chatA,sessionCall("session_schedule_propose_script",{file:betaTpl}));
  assert.equal(crossFile.cards.length,0);
  rec("session_schedule: propose_script refuses other project's file",crossFile);

  let remoteAttempt=null;
  const chatPropDeny=await projectTurn("alpha",chatA,sessionCall("session_schedule_propose_script",{
    name:"Chat Watch",cron:SCRIPT_CRON,timezone:"UTC",script:SAMPLE_SCRIPT,
  }),async f=>{
    assert.equal(f.tool,"ppm:session_collab");
    assert.equal(f.input.kind,"schedule");
    assert.equal(f.input.action,"create_script");
    assert.ok(f.input.summary.reviewInPpm);
    remoteAttempt=await turn(tool("chat_answer_approval",{project:"alpha",sessionId:chatA,requestId:f.requestId,decision:"allow"}));
    return "deny";
  });
  assertNoCard(remoteAttempt,"chat_answer_approval refuses reviewInPpm before asking");
  rec("session_schedule: chat_answer_approval refuses allowing reviewInPpm card",remoteAttempt);
  rec("session_schedule: propose_script deny",chatPropDeny);

  const chatPropAllow=await projectTurn("alpha",chatA,sessionCall("session_schedule_propose_script",{
    file:alphaTpl,timezone:"UTC",inputValues:{env:"chat-run"},
  }),async()=>"allow_once");
  assert.equal(chatPropAllow.cards.length,1);
  rec("session_schedule: propose_script file allow",chatPropAllow);
  const chatScriptId=JSON.parse(chatPropAllow.results[0]).schedule.id;

  const chatPropStale=await projectTurn("alpha",chatA,sessionCall("session_schedule_propose_script",{
    file:alphaTpl,timezone:"UTC",
  }),async()=>{
    writeFileSync(alphaTpl,initialTpl.replace("Watches alpha","Changed in chat wait"));
    return "allow_once";
  });
  rec("session_schedule: propose_script stale file",chatPropStale);
  writeFileSync(alphaTpl,initialTpl);

  // session_schedule_set_enabled on project script: pause unasked, enable asks reviewInPpm card (deny then allow).
  const chatPauseScript=await projectTurn("alpha",chatA,sessionCall("session_schedule_set_enabled",{id:chatScriptId,enabled:false}));
  assert.equal(chatPauseScript.cards.length,0,"pausing a project script needs no card");
  rec("session_schedule: pause project script unasked",chatPauseScript);

  const chatEnableDeny=await projectTurn("alpha",chatA,sessionCall("session_schedule_set_enabled",{id:chatScriptId,enabled:true}),async f=>{
    assert.equal(f.input.kind,"schedule");
    assert.equal(f.input.action,"enable");
    assert.ok(f.input.summary.reviewInPpm);
    return "deny";
  });
  rec("session_schedule: enable project script deny",chatEnableDeny);

  const chatEnableAllow=await projectTurn("alpha",chatA,sessionCall("session_schedule_set_enabled",{id:chatScriptId,enabled:true}),async()=>"allow_once");
  rec("session_schedule: enable project script allow",chatEnableAllow);

  rec("after propose_script and session_schedule",await schedules());

  // Full mode: no card in a turn the user started; ten actions, then the next one asks.
  assert.equal(await mode("full"),200);
  const quiet=await save({id:id("Morning"),name:"Full mode rename"});
  assertNoCard(quiet,"full mode");
  rec("full: no card",quiet);
  const twelve=await turn("seq "+JSON.stringify(Array.from({length:12},(_,i)=>["schedule_save",{id:id("Morning"),maxTurns:20+i}])));
  rec("full: the eleventh action of a turn asks",{cards:twelve.cards.map(c=>c.input),results:twelve.results.length,done:twelve.done});
  rec("full: after the cap",await schedules());
  assert.equal(await mode("ask"),200);
  rec("ask again: card",await save({id:id("Morning"),name:"Ask again"}));
  rec("ask again: after",await schedules());
  return kit.log;
});
