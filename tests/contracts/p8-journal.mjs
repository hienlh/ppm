import assert from "node:assert/strict";
import {Database} from "bun:sqlite";
import {mkdirSync} from "node:fs";
import {execFileSync} from "node:child_process";
for (const [port,home,file,query] of [
  [8305,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  [8303,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
]){
  assert(home.startsWith("/scratch/"));
  const db=new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(query).get();
  db.close();
  const headers={Authorization:"Bearer "+token,"Content-Type":"application/json"};
  const call=async(method,path,body)=>{
    const response=await fetch("http://127.0.0.1:"+port+"/api/"+path,{method,headers,body:body&&JSON.stringify(body)});
    return [response.status,await response.json()];
  };
  if(process.env.RESTARTED){
    const settings=(await call("GET","journal/settings"))[1].data;
    assert.equal(settings.summaryTime,"20:47");assert.equal(settings.dailySummary,false);
    const saved=(await call("GET","journal/day/2026-11-30?project=journal"))[1].data.page;
    if(saved.updatedBy.kind==="daily_job"){assert(saved.body.includes("summary fixture note"));}else{assert.equal(saved.body,"one\ntwo");assert.equal(saved.revision,3);}
    console.log("PASS journal settings and page survived restart",port);
    continue;
  }
  assert.equal((await call("PUT","journal/settings",{summaryTime:"24:00"}))[0],400);
  const settings=(await call("PUT","journal/settings",{dailySummary:false,summaryTime:"20:47"}))[1].data;
  assert.equal(settings.dailySummary,false);assert.equal(settings.summaryTime,"20:47");
  mkdirSync("/scratch/notes-"+port);
  assert.equal((await call("POST","projects",{name:"journal",path:"/scratch/notes-"+port}))[0],201);
  const path="journal/day/2026-11-30?project=journal";
  assert.equal((await call("GET",path))[1].data.page.revision,0);
  const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/global?token="+encodeURIComponent(token));
  try{
    await new Promise((resolve,reject)=>{ws.onopen=resolve;ws.onerror=reject;});
    const event=new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>reject(Error("Second device missed journal edit")),4000);
      ws.onmessage=({data})=>{const frame=JSON.parse(data);if(frame.type==="journal:changed"){clearTimeout(timer);resolve(frame);}};
    });
    const [status,edited]=await call("PUT",path,{body:"one\r\ntwo",revision:0});
    assert.equal(status,200);assert.equal(edited.data.body,"one\ntwo");
    assert.equal(edited.data.revision,1);
    assert.deepEqual(edited.data.updatedBy,{kind:"user",label:"You"});
    assert.equal((await event).project,"journal");
    const [stale,e]=await call("PUT",path,{body:"stale",revision:0});
    assert.equal(stale,409);assert.equal(e.code,"stale");assert.equal(e.revision,1);
    assert.equal((await call("GET","journal/day/2026-11-30?project=all"))[1].data.pages[0].body,"one\ntwo");
    const history="journal/day/2026-11-30/history?project=journal";
    const first=(await call("GET",history))[1].data.items[0];
    assert.equal(first.previousBody,"");assert.equal(first.kind,"edit");
    const undo=await call("POST","journal/history/"+first.id+"/undo");
    assert.equal(undo[1].data.body,"");assert.equal(undo[1].data.revision,2);
    const [undone,original]=(await call("GET",history))[1].data.items;
    assert.equal(undone.undoOf,first.id);assert.equal(original.undoneBy,undone.id);
    assert.equal((await call("POST","journal/history/"+undone.id+"/undo"))[1].data.body,"one\ntwo");
    const older="2026-11-29";
    await call("PUT","journal/day/"+older+"?project=all",{revision:0,body:"Summary"});
    const firstDay=(await call("GET","journal/days?project=all&limit=1"))[1].data;
    assert.deepEqual(firstDay,{days:[{day:"2026-11-30",summary:false,projects:["journal"]}],nextBefore:"2026-11-30"});
    const olderDays=(await call("GET","journal/days?project=all&before="+firstDay.nextBefore))[1].data;
    assert.deepEqual(olderDays,{days:[{day:older,summary:true,projects:[]}],nextBefore:null});
    const day=(await call("GET","journal/today"))[1].data.day;
    const projectDay="journal/day/"+day+"?project=journal";
    const current=(await call("GET",projectDay))[1].data.page;
    await call("PUT",projectDay,{revision:current.revision,body:"summary fixture note"});
    assert.equal((await call("POST","journal/summary",{day:"2999-01-01"}))[0],400);
    const gitDir="/scratch/journal-git-"+port;
    mkdirSync(gitDir);execFileSync("git",["init","-q",gitDir]);
    execFileSync("git",["-C",gitDir,"-c","user.name=Fixture","-c","user.email=fixture@example.test","commit","--allow-empty","-qm","Fixture journal commit"]);
    assert.equal((await call("POST","projects",{name:"git-only",path:gitDir}))[0],201);
    mkdirSync("/scratch/task-source-"+port);
    await call("POST","projects",{name:"task-only",path:"/scratch/task-source-"+port});
    await call("PUT","tasks/projects/task-only/settings",{enabled:true});
    const task=await call("POST","tasks",{project:"task-only",title:"Journal synthetic task source",links:[{kind:"jira",ref:"TEST-11"}]});
    assert.equal(task[0],200);
    const [statusRun,run]=await call("POST","journal/summary",{day});
    assert.equal(statusRun,200);assert.deepEqual({...run.data,written:[...run.data.written].sort()},{day,written:["git-only","journal","task-only"],allProjects:true,failed:[]});
    const saved=(await call("GET",projectDay))[1].data.page;
    assert.match(saved.body,/## Summary/);assert(saved.body.includes("summary fixture note"));
    assert.equal(saved.updatedBy.kind,"daily_job");
  }finally{ws.close();}
  console.log("PASS journal edit, second-device event, stale revision and all-projects page",port);
}
