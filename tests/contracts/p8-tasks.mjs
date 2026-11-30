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
    if(process.env.RESTARTED){
        const result=await call("tasks?project=new-project");
        assert.equal(result[0],200);
        const task=result[1].data.tasks.find(row=>row.number===1);
        assert.equal(task.revision,5);
        assert.equal(task.workingSession.session.sessionId,task.workingSessionId);
        assert.equal(task.workingSession.session.title,"Choose");
        const history=db.query("SELECT count(*) n FROM task_history WHERE task_id=? AND changes_json LIKE '%workingSessionId%'").get(task.id);
        assert.equal(history.n,1);
        db.close();
        console.log("PASS task revision, handoff and single history event survived restart",port);
        continue;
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
    const another="/scratch/task-create-"+port;
    mkdirSync(another);
    await call("projects",{name:"new-project",path:another});
    assert.equal((await call("tasks",{project:"new-project",title:"off"}))[1].code,"tasks_off");
    await call("tasks/projects/new-project/settings",{enabled:true},"PUT");
    const createTask=body=>call("tasks",{project:"new-project",...body});
    const invalidTask=await createTask({title:"invalid",parentId:"facade"});
    assert.equal(invalidTask[1].code,"invalid");
    const answer=await createTask({title:"  Choose  ",decision:{options:["A","B"]},links:[
        {kind:"pr",ref:"https://github.com/owner/repo/pull/7"},
        {kind:"jira",ref:"https://issues.invalid/browse/test-42"},
    ],fields:{cost:20},tags:["one","one"],result:{text:"ready"}});
    assert.equal(answer[0],200,JSON.stringify(answer));
    const created=answer[1].data.task;
    assert.equal(created.title,"Choose");
    assert.equal(created.type,"decision");
    assert.equal(created.number,1);
    assert.equal(created.revision,1);
    assert.deepEqual(created.decision.options,[{id:"a",label:"A"},{id:"b",label:"B"}]);
    assert.deepEqual(created.tags,["one"]);
    assert.deepEqual(created.fields,{cost:20});
    assert.equal(created.result.by,"You");
    assert.deepEqual(created.links.map(l=>l.ref),["owner/repo#7","TEST-42"]);
    const siblings=await Promise.all([createTask({title:"one",parentId:created.id}),createTask({title:"two",parentId:created.id})]);
    assert.deepEqual(siblings.map(r=>r[1].data.task.number).sort(),[2,3]);
    console.log("PASS HTTP task creation, rollback, decision, canonical links and concurrent numbering",port);
    const edit=patch=>call("tasks/"+created.id,patch,"PATCH");
    assert.equal((await edit({revision:1,parentId:siblings[0][1].data.task.id}))[1].code,"invalid");
    assert.equal((await edit({revision:1,title:"half",decision:{options:[]}}))[1].code,"invalid");
    const edits=await Promise.all([edit({revision:1,notes:"first"}),edit({revision:1,notes:"second"})]);
    assert.deepEqual(edits.map(r=>r[0]).sort(),[200,409]);
    assert.equal(edits.find(r=>r[0]===200)[1].data.task.title,"Choose");
    const updated=await edit({revision:2,importance:"must",fields:{cost:null,estimate:3},links:[],decision:{options:["red","blue"]}});
    assert.equal(updated[0],200,JSON.stringify(updated));
    assert.equal(updated[1].data.task.revision,4);
    assert.deepEqual(updated[1].data.task.fields,{estimate:3});
    assert.deepEqual(updated[1].data.task.links,[]);
    assert.equal((await edit({revision:4,importance:"must"}))[1].data.task.revision,4);
    console.log("PASS HTTP task patch, optimistic concurrency, cycle rejection and decision rollback",port);
    const [detailCode,detail]=await call("tasks/"+created.id);
    assert.equal(detailCode,200,JSON.stringify(detail));
    assert.equal(detail.data.task.revision,4);
    assert.deepEqual(detail.data.children.map(t=>t.number),[2,3]);
    assert.equal(detail.data.jiraSite,"https://issues.invalid");
    assert.deepEqual(detail.data.linkStates,[]);
    const links=await call("tasks/link-states?ids="+created.id+",deadbeef,"+created.id);
    assert.deepEqual(links[1].data.tasks,{[created.id]:{linkStates:[],workingSession:{kind:"start_chat"}}});
    assert.equal((await call("tasks/deadbeef"))[1].code,"not_found");
    console.log("PASS task detail, children, persisted Jira site and batched link-state reads",port);
    const handoff="tasks/"+created.id+"/start-chat";
    const started=await call(handoff,{revision:4,title:"untrusted title"});
    assert.equal(started[0],200,JSON.stringify(started));
    const assigned=started[1].data;
    assert(assigned.sessionId);
    assert.equal(assigned.task.workingSessionId,assigned.sessionId);
    assert.equal(assigned.task.workingSession.kind,"session");
    assert.equal(assigned.task.workingSession.session.title,"Choose");
    assert.equal(assigned.task.revision,5);
    assert(assigned.task.handedOffAt>0);
    assert.equal((await call(handoff,{revision:4}))[0],409);
    const foreign=await call("tasks/facade",{revision:3,workingSessionId:assigned.sessionId},"PATCH");
    assert.equal(foreign[1].error,"The working session must be a chat of the task's own project");
    console.log("PASS task handoff, stored chat title, stale retry and cross-project rejection",port);
    const mover=siblings[1][1].data.task;
    const movePath="tasks/"+mover.id;
    const moved=await call(movePath+"/reorder",{revision:1,beforeId:siblings[0][1].data.task.id});
    assert.equal(moved[0],200,JSON.stringify(moved));
    assert(moved[1].data.task.rank<siblings[0][1].data.task.rank);
    const crossCell=await call(movePath+"/reorder",{revision:2,afterId:created.id});
    assert.equal(crossCell[1].code,"invalid");
    const url="https://fixture.invalid/docs";
    const added=await call(movePath+"/links",{revision:2,kind:"url",ref:url,label:"Docs"});
    assert.equal(added[0],200,JSON.stringify(added));
    const removed=await call(movePath+"/links/"+encodeURIComponent("url:"+url)+"?revision=3",null,"DELETE");
    assert.equal(removed[0],200,JSON.stringify(removed));
    assert.deepEqual(removed[1].data.task.links,[]);
    console.log("PASS within-cell reordering, cross-cell refusal and escaped link removal",port);
    const child=siblings[0][1].data.task;
    const childPath="tasks/"+child.id;
    const recorded=(await call(childPath+"/history"))[1].data;
    assert.equal(recorded.length,1);
    assert.equal(recorded[0].undoable,false);
    assert.equal((await call("tasks/history/"+recorded[0].id+"/undo",{}))[0],403);
    assert.deepEqual((await call(childPath+"/history?filter=ai"))[1].data,[]);
    db.query("UPDATE task_history SET actor_kind='chat',actor_session_id=?,actor_label='fixture' WHERE id=?").run(assigned.sessionId,recorded[0].id);
    const ai=(await call(childPath+"/history?filter=ai"))[1].data[0];
    assert.equal(ai.undoable,true);
    assert.equal(ai.actor.sessionId,assigned.sessionId);
    const undone=await call("tasks/history/"+ai.id+"/undo",{});
    assert.equal(undone[0],200,JSON.stringify(undone));
    assert(undone[1].data.task.deletedAt>0);
    assert.equal((await call(childPath))[0],404);
    assert.equal((await call("tasks/history/"+ai.id+"/undo",{}))[0],403);
    console.log("PASS filtered history and single-use undo of a synthetic AI task creation",port);
    db.close();
    console.log("PASS project task settings and due, snoozed and resurfaced counts",port);
}
