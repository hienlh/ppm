import assert from "node:assert/strict";
import { mkdirSync } from "node:fs";
import { Database } from "bun:sqlite";

for (const [port,home,file,query] of [
    [8305,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
    [8303,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
]) {
    assert(home.startsWith("/scratch/"));
    const db=new Database(home+"/"+file);
    const {token}=db.query(query).get();
    const headers={Authorization:"Bearer "+token,"Content-Type":"application/json"};
    async function call(path,body) {
        const result=await fetch("http://127.0.0.1:"+port+"/api/"+path,{
            headers,method:body?"POST":"GET",body:body&&JSON.stringify(body),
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
    db.close();
    console.log("PASS project task settings and due, snoozed and resurfaced counts",port);
}
