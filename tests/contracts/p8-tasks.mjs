import assert from "node:assert/strict";
import { mkdirSync } from "node:fs";
import { Database } from "bun:sqlite";

let referenceRows;
for (const [port,home,file,query] of [
    [8305,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
    [8303,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
]) {
    assert(home.startsWith("/scratch/"));
    const db=new Database(home+"/"+file);
    const {token}=db.query(query).get();
    const headers={Authorization:"Bearer "+token,"Content-Type":"application/json"};
    async function call(path,body,method=body?"POST":"GET") {
        const result=await fetch("http://127.0.0.1:"+port+"/api/"+path,{
            headers,method,body:body&&JSON.stringify(body),
        });
        return [result.status,await result.json()];
    }
    const key="/scratch/task-project-"+port;
    mkdirSync(key);
    assert.equal((await call("projects",{name:"task-project",path:key}))[0],201);
    const base={name:"task-project",projectKey:key,enabled:false,hasManager:false,open:0,now:0,snoozed:0};
    assert.deepEqual((await call("tasks/projects"))[1].data.find(p=>p.name===base.name),base);
    const settings="tasks/projects/task-project/settings";
    assert.deepEqual((await call(settings))[1].data,{
        project:{...base,enabledBy:null,checkIntervalMin:30},statuses:[],members:[],fieldDefs:[],
    });
    assert.deepEqual(await call("tasks/projects/unknown/settings"),[404,{ok:false,code:"project_not_found",error:"No PPM project named unknown"}]);
    db.query("INSERT INTO task_projects(project_key,project_path,enabled,enabled_by) VALUES(?,?,1,'user')").run(key,key);
    db.query("INSERT INTO task_statuses(id,project_key,name,base_group) VALUES('s',?,'To do','not_started')").run(key);
    const insert=db.query("INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,created_at,updated_at,snoozed_until,due_date) VALUES(?,?,?,'fixture','s','later','should',0,0,?,?)");
    insert.run("due",key,1,null,"2000-01-01");
    insert.run("snoozed",key,2,"2099-01-01",null);
    insert.run("awake",key,3,"2000-01-01",null);
    const data=(await call(settings))[1].data;
    assert.deepEqual(data.project,{...base,enabled:true,enabledBy:"user",checkIntervalMin:30,open:2,now:1,snoozed:1});
    assert.deepEqual(data.statuses,[{id:"s",projectKey:key,name:"To do",baseGroup:"not_started",closedAs:null,position:0}]);
    const listed=(await call("tasks?project=task-project&snoozed=1"))[1].data;
    assert.deepEqual(listed.tasks.map(t=>t.id),["due","snoozed","awake"]);
    assert.deepEqual((await call("tasks?type=task&group=not_started&q=fixture"))[1].data.tasks.map(t=>t.id),["due","awake"]);
    assert.deepEqual((await call("tasks?group=invalid"))[0],400);
    assert.deepEqual((await call("tasks?person=nobody"))[1].data.tasks,[]);
    const normalized=listed.tasks.map(t=>({...t,projectKey:"fixture"}));
    if(port===8305) referenceRows=normalized;
    else assert.deepEqual(normalized,referenceRows);
    console.log("PASS populated task list, complete DTOs, filters and priority order",port);
    const put=body=>call(settings,body,"PUT");
    assert.equal((await put({checkIntervalMin:9,statuses:{update:[{id:"foreign"}]}}))[0],404);
    assert.equal((await call(settings))[1].data.project.checkIntervalMin,30);
    const saved=(await put({checkIntervalMin:9,members:{add:[{name:"  Alice  ",githubLogin:" alice "}]},
        fields:{upsert:[{key:"stage",type:"select",label:"Stage",options:["a","b","a"]}]},
        statuses:{add:[{name:"Finished",baseGroup:"closed"}]}}))[1].data;
    assert.equal(saved.members[0].name,"Alice");
    assert.equal(saved.members[0].githubLogin,"alice");
    assert.deepEqual(saved.fieldDefs[0].options,["a","b"]);
    const closed=saved.statuses.find(row=>row.name==="Finished");
    assert.equal(closed.closedAs,"done");
    const changed=(await put({members:{update:[{id:saved.members[0].id,archived:true}]},
        fields:{delete:["stage"]},statuses:{update:[{id:closed.id,name:"Closed"}]}}))[1].data;
    assert(changed.members[0].archivedAt>0);
    assert.deepEqual(changed.fieldDefs,[]);
    assert.equal(changed.statuses.find(row=>row.id===closed.id).name,"Closed");
    const invalid=await put({enabled:false,checkIntervalMin:241});
    assert.equal(invalid[0],400);
    assert.equal((await call(settings))[1].data.project.enabled,true);
    const disabled=(await put({enabled:false}))[1].data;
    assert.equal(disabled.project.open,0);
    assert.equal((await put({checkIntervalMin:10}))[0],404);
    assert.equal((await put({enabled:true}))[1].data.project.open,2);
    console.log("PASS settings transaction, definitions, ownership and switch persistence",port);
    insert.run("facade",key,4,null,null);
    const action=(kind,body)=>call("tasks/facade/"+kind,body);
    const raced=await Promise.all([action("close",{revision:1}),action("close",{revision:1})]);
    assert.deepEqual(raced.map(r=>r[0]).sort(),[200,409]);
    assert.equal(raced.find(r=>r[0]===409)[1].revision,2);
    const done=raced.find(r=>r[0]===200)[1].data;
    assert.equal(done.task.closedAs,"done");
    assert.equal(done.task.revision,2);
    assert.equal(done.managerPrompt,false);
    const noop=await action("close",{revision:2});
    assert.equal(noop[1].data.task.revision,2);
    const again=await action("reopen",{revision:"2"});
    assert.equal(again[1].data.task.baseGroup,"not_started");
    assert.equal(again[1].data.task.closedAt,null);
    assert.equal(again[1].data.task.revision,3);
    assert.deepEqual(db.query("SELECT kind FROM task_history WHERE task_id='facade' ORDER BY id").all().map(r=>r.kind),["closed","reopened"]);
    console.log("PASS concurrent close, stale revision, idempotent close, reopen and history",port);
    db.close();
    console.log("PASS project task settings and due, snoozed and resurfaced counts",port);
}
