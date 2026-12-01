// Paired contract for the Assistant's schedule tools (schedules_list, schedule_get, schedule_save, schedule_delete,
// schedule_run_now) against the pinned TypeScript. Regression assertions, each also compared step by step with the reference:
//  - path confinement / private data: a schedule is changed only when its folder IS a registered project (never a folder
//    inside one, never the Assistant's own project); reads name the project or null and never ask;
//  - matching approvals: the card shows the whole prompt, the cron with its next runs and zone, the mode (with a warning in
//    bypass) and exactly the values that will be stored; only an Allow changes anything; a Deny or a stopped turn leaves
//    every schedule as it was; a schedule edited while the card waited stops the call (`stale`);
//  - chat schedules and script schedules are not changed or run from here;
//  - Full mode: a user-started turn needs no card, the eleventh action of a turn asks again.
import assert from "node:assert/strict";
import {mkdirSync} from "node:fs";
import {assertNoCard,runPaired} from "./p8-assistant-tools-lib.mjs";

const H=process.env.HOME;
const P=H+"/proj-sched";
const CRON="0 7 * * 1-5";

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
  // Deliberate difference: the reference pauses without a card in a turn that has read nothing untrusted (`isCleanTurn`); this
  // build has no such tracking, so a pause always asks. Both end paused.
  const pause=await save({id:id("Morning"),enabled:false});
  if(kit.label==="rust"){
    assert.equal(pause.cards.length,1);
    assert.equal(pause.cards[0].summary.headline,'Pause the schedule "Early" in "alpha"');
  }else assertNoCard(pause,"pause in a clean turn");
  rec("edit: after a pause",await schedules());
  rec("edit: turn on",await save({id:id("Morning"),enabled:true}));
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
  // Deliberate difference: the reference puts the stored script on a card only PPM itself may allow (`reviewInPpm`); this build
  // has no such card, so it refuses to change a script beyond pausing or renaming it, and to run one, before anyone is asked.
  if(kit.label==="rust"){
    const out=await turn("seq "+JSON.stringify([
      ["schedule_save",{id:id("Script"),cron:"0 9 * * *"}],["schedule_save",{id:id("Script"),enabled:true}],
      ["schedule_save",{id:id("Script"),project:"beta"}],["schedule_run_now",{id:id("Script")}],
    ]));
    assertNoCard(out,"a script schedule");
    assert.equal(out.results.length,4);
    for(const r of out.results)assert.ok(r.startsWith("This build cannot show a script schedule's stored script"),r);
    assert.equal((await schedules()).find(s=>s.id===id("Script")).enabled,0,"nothing was changed");
  }
  rec("edit: pausing or renaming a script is allowed",await save({id:id("Script"),name:"Script renamed"}));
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
  rec("run now: after everything",await schedules());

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
