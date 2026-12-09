import assert from "node:assert/strict";
import {mkdirSync,existsSync,readFileSync,writeFileSync} from "node:fs";
import {Database} from "bun:sqlite";
const reference=[];
for(const [port,home,file,sql] of [
    [8305,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
    [8303,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"]
]){
    assert.ok(home.startsWith("/scratch/"));
    const db=new Database(home+"/"+file,{readonly:true});
    const {token}=db.query(sql).get(); db.close();
    const project="/scratch/specs-"+port;
    mkdirSync(project);
    async function post(path,body){
        const r=await fetch("http://127.0.0.1:"+port+"/api/"+path,{method:"POST",headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},body:JSON.stringify(body)});
        return [r.status,await r.json()];
    }
    assert.equal((await post("projects",{name:"demo",path:project}))[0],201);
    async function get(slug){
        const r=await fetch("http://127.0.0.1:"+port+"/api/project/demo/specs/"+slug,{headers:{Authorization:"Bearer "+token}});
        return [r.status,await r.json()];
    }
    const create=b=>post("project/demo/specs",b);
    const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/global?token="+encodeURIComponent(token));
    await new Promise((resolve,reject)=>{ws.onopen=resolve;ws.onerror=reject;});
    const events=[];
    ws.onmessage=({data})=>{const e=JSON.parse(data);if(e.type==="spec:changed")events.push(e);};
    const options=[{},{kind:"quick"},{workflow:"design-first"},{kind:"bugfix"}];
    for(const [i,opts] of options.entries()){
        const [status,r]=await create({title:"Fixture",...opts});
        assert.equal(status,201,JSON.stringify(r));
        const {updatedAt,...view}=r.data;
        assert.match(updatedAt,/^\d{4}-.*\.\d{3}Z$/);
        assert.equal(view.slug,i===0?"fixture":"fixture-"+(i+1));
        assert.deepEqual(await get(view.slug),[200,r]);
        if(port===8305)reference.push(view);else assert.deepEqual(view,reference[i]);
        for(let n=0;n<100&&!events.length;n++) await Bun.sleep(10);
        assert.deepEqual(events.shift(),{type:"spec:changed",projectName:"demo",slug:view.slug});
    }
    const sessionId="fixture-spec-driver";
    const bound=await create({title:"Bound",sessionId});
    assert.equal(bound[0],201);
    const lookup=await fetch("http://127.0.0.1:"+port+"/api/project/demo/specs/by-session/"+sessionId,{headers:{Authorization:"Bearer "+token}});
    assert.deepEqual(await lookup.json(),{ok:true,data:{slug:"bound",taskId:null,providerId:null}});
    assert.deepEqual(await create({title:"Another",sessionId}),[409,{ok:false,error:'This chat already drives the spec "bound"'}]);
    console.log("PASS spec driver binding and duplicate rejection",port);
    writeFileSync(project+"/specs/fixture/requirements.md","# Edited requirements\n\nUI: yes\n");
    const [editedStatus,edited]=await get("fixture");
    assert.equal(editedStatus,200,JSON.stringify(edited));
    assert.equal(edited.data.phases.requirements.status,"invalid");
    const {updatedAt:stamp,...editedView}=edited.data;
    if(port===8305)reference.push(editedView);else assert.deepEqual(editedView,reference[4]);
    assert.deepEqual(await get("absent"),[404,{ok:false,error:"Spec not found: absent"}]);
    console.log("PASS re-read edited documents and evaluate their current review gates",port);
    const index=await fetch("http://127.0.0.1:"+port+"/api/project/demo/specs",{headers:{Authorization:"Bearer "+token}});
    assert.equal(index.status,200);
    const summaries=(await index.json()).data.map(({updatedAt,...v})=>v).sort((a,b)=>a.slug.localeCompare(b.slug));
    assert.equal(summaries.length,5);
    if(port===8305)reference.push(summaries);else assert.deepEqual(summaries,reference.at(-1));
    const attach = body => post("project/demo/specs/fixture/session",body);
    assert.deepEqual(await attach({sessionId:"  "}),[400,{ok:false,error:"sessionId is required"}]);
    const attached=await attach({sessionId:"  attached-driver  "});
    assert.equal(attached[0],200);
    assert.equal(attached[1].data.sessionId,"attached-driver");
    assert.deepEqual(await get("fixture"),attached);
    assert.deepEqual(await get("by-session/attached-driver"),[200,{ok:true,data:{slug:"fixture",taskId:null,providerId:null}}]);
    console.log("PASS attach driver and resolve persisted binding",port);
    const reset = id => post("project/demo/specs/fixture-2/tasks/"+id+"/reset",{});
    assert.deepEqual(await reset("bad"),[400,{ok:false,error:"Unknown task"}]);
    assert.deepEqual(await reset("1"),await get("fixture-2"));
    const saved=home+"/specs/"+new Bun.CryptoHasher("sha256").update(project).digest("hex").slice(0,16)+"/fixture-2.json";
    const state=JSON.parse(readFileSync(saved));
    state.tasks["1"]={status:"running"};
    writeFileSync(saved,JSON.stringify(state));
    assert.equal((await get("fixture-2"))[1].data.tasks[0].status,"running");
    const cleared=await reset("1");
    assert.deepEqual(cleared,await get("fixture-2"));
    assert.equal(cleared[1].data.tasks[0].status,"todo");
    assert.deepEqual(JSON.parse(readFileSync(saved)).tasks,{});
    console.log("PASS reset persisted task and accept repeated reset",port);
    const interrupted=JSON.parse(readFileSync(saved));
    interrupted.run={active:true};
    writeFileSync(saved,JSON.stringify(interrupted));
    const stop=()=>post("project/demo/specs/fixture-2/stop",{});
    for(let n=0;n<2;n++){
        const [status,response]=await stop();
        assert.equal(status,200);
        assert.equal(response.data.message,"Stopped.");
        assert.equal(response.data.spec.run,null);
        assert.deepEqual(response.data.spec,(await get("fixture-2"))[1].data);
        assert.equal("run" in JSON.parse(readFileSync(saved)),false);
    }
    console.log("PASS stop a persisted run after restart and repeat stop",port);
    async function setChecks(checks) {
        const response=await fetch("http://127.0.0.1:"+port+"/api/project/demo/specs/fixture/checks",{
            method:"PUT",headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},
            body:JSON.stringify({checks})
        });
        return [response.status,await response.json()];
    }
    assert.deepEqual(await setChecks("invalid"),[400,{ok:false,error:"checks must be standard or thorough"}]);
    for(const value of ["thorough","standard"]){
        const result=await setChecks(value);
        assert.equal(result[0],200);
        assert.equal(result[1].data.checks,value);
        assert.deepEqual(await get("fixture"),result);
        assert.deepEqual(await setChecks(value),result);
    }
    console.log("PASS change spec checks during review and preserve revision on retry",port);
    const change=(phase,note)=>post("project/demo/specs/fixture-2/request-changes/"+phase,{note});
    assert.deepEqual(await change("unknown","a"),[400,{ok:false,error:"Unknown phase"}]);
    assert.deepEqual(await change("design"," "),[400,{ok:false,error:"Say what should change"}]);
    for(let n=0;n<21;n++){
        const [status,r]=await change("drawing","  Revision "+n+"  ");
        assert.equal(status,200);
        assert.equal(r.data.changeRequests.at(-1).note,"Revision "+n);
    }
    const changes=(await get("fixture-2"))[1].data.changeRequests;
    assert.equal(changes.length,20);
    assert.equal(changes[0].note,"Revision 1");
    assert.equal(changes.at(-1).phase,"drawing");
    console.log("PASS retain the latest twenty change requests",port);
    const run=id=>post("project/demo/specs/fixture-2/tasks/"+id+"/run",{});
    assert.deepEqual(await run("bad"),[400,{ok:false,error:"Unknown task"}]);
    assert.deepEqual(await run("99"),[404,{ok:false,error:"Unknown task"}]);
    const blocked=(await get("fixture-2"))[1].data.tasks[0].blockedReason;
    assert.ok(blocked);
    assert.deepEqual(await run("1"),[409,{ok:false,error:blocked}]);
    console.log("PASS spec chat handoff rejects unknown and blocked tasks",port);
    const [chatStatus,chat]=await post("project/demo/chat/sessions",{providerId:"claude",title:"Spec driver"});
    assert.equal(chatStatus,201);
    const driver=chat.data.id;
    assert.equal((await post("project/demo/specs/fixture-2/session",{sessionId:driver}))[0],200);
    const approved=JSON.parse(readFileSync(saved));
    for(const phase of ["requirements","design","tasks"]){
        const doc=readFileSync(project+"/specs/fixture-2/"+phase+".md","utf8");
        approved.approvals[phase]={hash:new Bun.CryptoHasher("sha256").update(doc).digest("hex"),at:new Date().toISOString()};
    }
    writeFileSync(saved,JSON.stringify(approved));
    const ready=(await get("fixture-2"))[1].data;
    assert.equal(ready.tasks[0].next,"start");
    assert.deepEqual(await run("1"),[200,{ok:true,data:{message:"Task 1 was handed to the spec's chat.",spec:ready}}]);
    const wanted="Run task 1: "+ready.tasks[0].title+".";
    const historyUrl="http://127.0.0.1:"+port+"/api/project/demo/chat/sessions/"+driver+"/messages?providerId=claude";
    let messages=[];
    for(let attempt=0;attempt<150;attempt++){
        const res=await fetch(historyUrl,{headers:{Authorization:"Bearer "+token}});
        messages=(await res.json()).data?.messages??[];
        if(messages.some(m=>m.role==="assistant" && m.content==="Reply to: "+wanted)) break;
        await Bun.sleep(100);
    }
    assert.deepEqual(messages.filter(m=>m.role==="user").map(m=>m.content),[wanted]);
    assert.ok(messages.some(m=>m.role==="assistant" && m.content==="Reply to: "+wanted));
    console.log("PASS spec handoff delivered the exact task to the bound chat",port);
    ws.close();
    console.log("PASS sequential spec names, complete create responses and events",port);
    const runAll=(body)=>post("project/demo/specs/fixture-2/run",body);
    const [runStatus,handed]=await runAll({});
    assert.equal(runStatus,200,JSON.stringify(handed));
    assert.equal(handed.data.message,"The tasks were handed to the spec's chat.");
    const [waveStatus,wave]=await runAll({mode:"sessions",providerId:"claude"});
    assert.equal(waveStatus,200,JSON.stringify(wave));
    assert.equal(wave.data.message,"Running from wave 1.");
    let child;
    for(let n=0;n<100 && !child;n++){
        const current=(await get("fixture-2"))[1].data;
        child=current.tasks[0].run?.sessionId;
        if(!child)await Bun.sleep(20);
    }
    assert.ok(child && child!==driver);
    const links=async id=>(await (await fetch("http://127.0.0.1:"+port+"/api/project/demo/chat/sessions/"+id+"/links",{headers:{Authorization:"Bearer "+token}})).json()).data;
    assert.deepEqual(await links(child),[{sessionId:driver,relations:["parent"]}]);
    assert.ok((await links(driver)).some(r=>r.sessionId===child && r.relations.includes("child")));
    const [,stopped]=await post("project/demo/specs/fixture-2/stop",{});
    assert.equal(stopped.data.spec.tasks[0].status,"todo");
    assert.equal(stopped.data.spec.runLive,false);
    assert.equal(stopped.data.spec.run.active,false);
    const startTask=()=>post("project/demo/specs/fixture-2/tasks/1/start",{});
    const [startedStatus,started]=await startTask();
    assert.equal(startedStatus,200,JSON.stringify(started));
    assert.equal(started.data.spec.tasks[0].status,"running");
    assert.equal(started.data.message,"Task 1 started. Implement it, then call task_done with a short summary.");
    assert.equal((await startTask())[0],409);
    const finishTask=()=>post("project/demo/specs/fixture-2/tasks/1/done",{summary:"Verified"});
    const [finishedStatus,finished]=await finishTask();
    assert.equal(finishedStatus,200,JSON.stringify(finished));
    assert.equal(finished.data.spec.tasks[0].run.summary,"Verified");
    assert.equal(finished.data.spec.tasks[0].done,true);
    assert.deepEqual(finished.data.spec,(await get("fixture-2"))[1].data);
    assert.equal((await finishTask())[0],409);
    if(port===8303){
        const base="a".repeat(63);
        const stateRoot=home+"/specs/"+new Bun.CryptoHasher("sha256").update(project).digest("hex").slice(0,16);
        async function checked(body){
            const [status,r]=await create(body);assert.equal(status,201,JSON.stringify(r));
            const slug=r.data.slug;
            assert.ok(existsSync(project+"/specs/"+slug+"/requirements.md"));
            assert.equal(JSON.parse(readFileSync(stateRoot+"/"+slug+".json")).title,body.title);
            return slug;
        }
        assert.equal(await checked({title:"First",slug:base}),base);
        assert.equal(await checked({title:"Second",slug:base}),"a".repeat(61)+"-2");
        const both=await Promise.all([checked({title:"Same title"}),checked({title:"Same title"})]);
        assert.deepEqual(both.sort(),["same-title","same-title-2"]);
        console.log("PASS full-length explicit slug and concurrent directory reservation",port);
    }
    for (const [slug,quick] of [["fixture",false],["fixture-2",true]]) {
        const testSlug="submission-"+slug;
        assert.equal((await create({title:testSlug,...(quick?{kind:"quick"}:{})}))[0],201);
        const send=phase=>post("project/demo/specs/"+testSlug+"/submit/"+phase,{});
        assert.deepEqual(await send("bogus"),[400,{ok:false,error:"Unknown phase"}]);
        const [status,body]=await send("requirements");
        assert.equal(status,200,JSON.stringify(body));
        assert.equal(body.data.spec.phases.requirements.submitted,!quick);
        assert.equal(body.data.spec.phases.requirements.status,quick?"approved":"draft");
        assert.deepEqual(body.data.spec,(await get(testSlug))[1].data);
        if (!quick) {
            const approve=()=>post("project/demo/specs/"+testSlug+"/approve/requirements",{});
            const [status,approved]=await approve();
            assert.equal(status,200);
            assert.equal(approved.data.message,"requirements approved.");
            assert.equal(approved.data.spec.phases.requirements.status,"approved");
            assert.equal(approved.data.spec.phases.design.text,readFileSync(project+"/specs/"+testSlug+"/design.md","utf8"));
            assert.deepEqual(approved.data.spec,(await get(testSlug))[1].data);
            const undo = () => post("project/demo/specs/"+testSlug+"/undo-manager-approval/requirements",{});
            assert.deepEqual(await undo(),[409,{ok:false,error:"requirements was approved by you, not by the manager."}]);
            const stateFile=saved.replace("/fixture-2.json","/"+testSlug+".json");
            const managerState=JSON.parse(readFileSync(stateFile,"utf8"));
            managerState.approvals.requirements.by={kind:"manager",sessionId:"fixture-manager"};
            writeFileSync(stateFile,JSON.stringify(managerState));
            const historyDb=new Database(home+"/"+file);
            const addRecord=historyDb.query("INSERT INTO manager_approvals(project_key,manager_session_id,spec_slug,action,phase,reason,at) VALUES(?,?,?,'approve','requirements','fixture',?)");
            for(const at of [1,2])addRecord.run(project,"fixture-manager",testSlug,at);
            const [undoStatus, undone]=await undo();
            assert.deepEqual(historyDb.query("SELECT undone_at IS NOT NULL AS undone FROM manager_approvals WHERE spec_slug=? ORDER BY at").all(testSlug),[{undone:0},{undone:1}]);
            const records=historyDb.query("SELECT id FROM manager_approvals WHERE spec_slug=? ORDER BY at").all(testSlug);
            const undoRecord=id=>post("assistant/managers/demo/spec-actions/"+id+"/undo",{});
            assert.deepEqual(await undoRecord(records[1].id),[409,{ok:false,error:"That approval was already taken back."}]);
            writeFileSync(stateFile,JSON.stringify(managerState));
            assert.deepEqual(await undoRecord(records[0].id),[200,{ok:true,data:{message:"requirements is waiting for your approval again."}}]);
            assert.equal((await undoRecord("missing"))[0],404);
            historyDb.close();
            assert.equal(undoStatus,200,JSON.stringify(undone));
            assert.equal(undone.data.spec.phases.requirements.submitted,true);
            assert.equal((await approve())[0],200);
            const design=project+"/specs/"+testSlug+"/design.md";
            writeFileSync(design,readFileSync(design,"utf8").replace("suite: bun test","suite: printf fixture"));
            const check=()=>post("project/demo/specs/"+testSlug+"/suite/check",{});
            assert.equal((await check())[1].data.ok,false);
            assert.equal((await post("project/demo/specs/"+testSlug+"/approve/design",{}))[0],200);
            const [checked,suite]=await check();
            assert.equal(checked,200);
            assert.equal(suite.data.ok,true,JSON.stringify(suite.data));
            assert.deepEqual(suite.data.spec.suite.newFailures,[]);
            assert.equal(suite.data.spec.suite.output,"fixture");
            if(port===8303){
                writeFileSync(design,readFileSync(design,"utf8")+"\nChanged after review.\n");
                const previous=suite.data.spec.suite;
                const [,rejected]=await check();
                assert.equal(rejected.data.ok,false);
                assert.deepEqual(rejected.data.spec.suite,previous);
            }
        }
    }
    const thorough="baseline-case";
    const created=await create({title:thorough,checks:"thorough"});
    assert.equal(created[0],201);
    const action=path=>post("project/demo/specs/"+thorough+"/"+path,{});
    assert.equal((await action("approve/requirements"))[0],200);
    const designFile=project+"/specs/"+thorough+"/design.md";
    writeFileSync(designFile,readFileSync(designFile,"utf8").replace("suite: bun test","suite: printf baseline"));
    assert.equal((await action("approve/design"))[0],200);
    const tasksFile=project+"/specs/"+thorough+"/tasks.md";
    writeFileSync(tasksFile,"# Tasks\n\n- [ ] 1. Fixture\n  - _Requirements: 1.1_\n  - _Files: result.txt_\n  - _Test: check.test.js_\n");
    const taskApproval=await action("approve/tasks");
    assert.equal(taskApproval[0],200,JSON.stringify(taskApproval));
    const [,afterBaseline]=await action("suite/check");
    assert.equal(afterBaseline.data.ok,true);
    assert.equal(afterBaseline.data.spec.baseline.output,"baseline");
    assert.equal((await action("tasks/1/start"))[0],200);
    const red=()=>action("tasks/1/red");
    const green=()=>action("tasks/1/green");
    assert.equal((await red())[0],409);
    writeFileSync(project+"/check.test.js",'import {test,expect} from "bun:test";import {existsSync} from "node:fs";test("marker exists",()=>expect(existsSync("result.txt")).toBe(true));');
    if(port===8303){
        const file=project+"/check.test.js";
        const original=readFileSync(file,"utf8");
        writeFileSync(file,original+'\nawait Bun.sleep(800);');
        const pending=red();
        let busy=false;
        for(let i=0;i<80;i++){
            const current=(await get(thorough))[1].data;
            if(current.tasks[0].testing?.kind==="red"){busy=true;break;}
            await Bun.sleep(15);
        }
        assert.ok(busy);
        writeFileSync(file,original);
        assert.equal((await pending)[0],409);
        assert.equal((await get(thorough))[1].data.tasks[0].status,"running");
    }
    const [redStatus,redResult]=await red();
    assert.equal(redStatus,200,JSON.stringify(redResult));
    assert.equal(redResult.data.spec.tasks[0].status,"red");
    const [stillRed]=await green();
    assert.equal(stillRed,409);
    writeFileSync(project+"/result.txt","done");
    const [greenStatus,greenResult]=await green();
    assert.equal(greenStatus,200,JSON.stringify(greenResult));
    assert.equal(greenResult.data.spec.tasks[0].status,"done");
    assert.equal(greenResult.data.message,"Green: task 1 done. Whole suite: no new failures.");
    console.log("PASS Thorough task approval starts the baseline before suite comparison",port);
    // A task's files may sit in a repository beside the project (`../sibling/...`): TS joins the path
    // onto the project and hashes whatever is there, with no confinement.
    const sibling=project+"-sibling";
    mkdirSync(sibling);
    const beside="sibling-case";
    assert.equal((await create({title:beside,checks:"thorough"}))[0],201);
    const act=path=>post("project/demo/specs/"+beside+"/"+path,{});
    assert.equal((await act("approve/requirements"))[0],200);
    const besideDesign=project+"/specs/"+beside+"/design.md";
    writeFileSync(besideDesign,readFileSync(besideDesign,"utf8").replace("suite: bun test","suite: printf baseline"));
    assert.equal((await act("approve/design"))[0],200);
    const siblingTest="../"+sibling.split("/").pop()+"/sibling.test.js";
    writeFileSync(project+"/specs/"+beside+"/tasks.md","# Tasks\n\n- [ ] 1. Sibling\n  - _Requirements: 1.1_\n  - _Files: "+siblingTest+"_\n  - _Test: "+siblingTest+"_\n");
    assert.equal((await act("approve/tasks"))[0],200);
    assert.equal((await act("suite/check"))[1].data.ok,true);
    const [siblingStart,siblingStarted]=await act("tasks/1/start");
    assert.equal(siblingStart,200,JSON.stringify(siblingStarted));
    const [missingStatus,missing]=await act("tasks/1/red");
    assert.equal(missingStatus,409);
    assert.match(missing.error,/Write the test file first: \.\.\/specs-\d+-sibling\/sibling\.test\.js\./);
    writeFileSync(sibling+"/sibling.test.js",'import {test,expect} from "bun:test";test("fails",()=>expect(1).toBe(2));');
    const [siblingRed,siblingRedResult]=await act("tasks/1/red");
    assert.equal(siblingRed,200,JSON.stringify(siblingRedResult));
    assert.equal(siblingRedResult.data.spec.tasks[0].status,"red");
    console.log("PASS a task may name its test files in a sibling repository",port);
    const [sessionStatus,session]=await post("project/demo/chat/sessions",{providerId:"claude",title:"New session",spec:{kind:"bugfix",title:"  Fix startup  ",checks:"thorough"}});
    assert.equal(sessionStatus,201);
    assert.deepEqual(session.data.spec,{slug:"fix-startup"});
    const sessionSpec=(await get("fix-startup"))[1].data;
    assert.equal(sessionSpec.sessionId,session.data.id);
    assert.equal(sessionSpec.kind,"bugfix");
    assert.equal(sessionSpec.checks,"thorough");
    const [ordinaryStatus,ordinary]=await post("project/demo/chat/sessions",{providerId:"claude",spec:{kind:"unknown"}});
    assert.equal(ordinaryStatus,201);
    assert.equal(ordinary.data.spec,undefined);
    console.log("PASS a new chat binds its spec and an unknown spec kind leaves an ordinary chat",port);
}
