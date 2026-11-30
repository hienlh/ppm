import assert from "node:assert/strict";
import { mkdirSync } from "node:fs";
import { Database } from "bun:sqlite";

for (const [port,home,file,query] of [
    [8305,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
    [8303,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
]){
    assert(home.startsWith("/scratch/"));
    const db=new Database(home+"/"+file);
    const {token}=db.query(query).get();
    const headers={Authorization:"Bearer "+token,"Content-Type":"application/json"};
    async function call(path="",method="GET",body){
        const result=await fetch("http://127.0.0.1:"+port+"/api/group-chat"+path,{method,headers,body:body&&JSON.stringify(body)});
        return [result.status,await result.json()];
    }
    const projectPath="/scratch/group-"+port;
    mkdirSync(projectPath);
    const projectName = "group-contract";
    const registration = await fetch(`http://127.0.0.1:${port}/api/projects`, {
        method:"POST", headers, body:JSON.stringify({name:projectName,path:projectPath})
    });
    assert.ok(registration.ok, await registration.text());
    const listing="?projectPath="+encodeURIComponent(projectPath);
    const base={projectPath,projectName,name:"Daily"};
    const leader={role:"leader",name:"Lead"};
    const helper={role:"member",name:"Reader"};
    const create=members=>call("","POST",{...base,members});
    assert.deepEqual((await call(listing))[1].data,[]);
    for (const invalid of [{projectName:"unregistered"}, {projectPath:"/scratch"}]) {
        const response = await call("", "POST", {...base,...invalid,members:[leader]});
        if (port === 8303) {
            assert.deepEqual(response, [400,{ok:false,error:"projectName and projectPath must match a registered project"}]);
            assert.equal(db.query("SELECT count(*) n FROM chat_groups WHERE name=?").get(base.name).n,0);
        } else {
            assert.equal(response[0], 200);
            await call("/"+response[1].data.id,"DELETE");
        }
    }
    console.log("PASS group creation checks registered name and working directory",port);
    const duplicate=await create([leader,{role:"leader",name:"Second lead"}]);
    if(port===8303){
        assert.deepEqual(duplicate,[400,{ok:false,error:"group must include exactly one leader"}]);
        assert.deepEqual((await call(listing))[1].data,[]);
    }else{
        assert.equal(duplicate[0],200);
        const id=duplicate[1].data.id;
        assert.equal((await call("/"+id))[1].data.members.filter(m=>m.role==="leader").length,2);
        await call("/"+id,"DELETE");
    }
    const malformed=await create([leader,{name:"Broken",role:"unknown"}]);
    assert.deepEqual(malformed,[400,{ok:false,error:"each member needs a name and a valid role"}]);
    const leftovers=(await call(listing))[1].data;
    if(port===8303){assert.deepEqual(leftovers,[]);}
    else{
        assert.equal(leftovers.length,1);
        assert.equal((await call("/"+leftovers[0].id))[1].data.members.length,1);
        await call("/"+leftovers[0].id,"DELETE");
    }
    console.log("PASS duplicate leaders and malformed later member, including persisted rows",port);
    const [status,created]=await create([leader,helper]);
    assert.equal(status,200,JSON.stringify(created));
    const group=created.data;
    assert.equal(group.status,"idle");assert.equal(group.maxTurns,10);
    assert.equal(group.maxCostUsd,5);assert.equal(group.projectPath,projectPath);
    const path="/"+group.id;
    const members=(await call(path))[1].data.members;
    const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/project/fixture/group/${group.id}?token=${encodeURIComponent(token)}`);
    const frames = [];
    async function receive() {
        const deadline = Date.now()+30000;
        while (Date.now()<deadline && ws.readyState!==WebSocket.CLOSED) {
            if (frames.length) return frames.shift();
            await Bun.sleep(10);
        }
        throw new Error("Missing group socket frame on "+port);
    }
    ws.onmessage = event => frames.push(JSON.parse(event.data));
    try {
        const state = await receive();
        assert.equal(state.type, "group_state");
        assert.equal(state.status, "idle");
        assert.equal(state.groupId, group.id);
        assert.deepEqual(state.members, members.map(({id,name,role,status,color}) => ({id,name,role,status,color})));
        ws.send(JSON.stringify({type:"ready"}));
        ws.send("{");
        assert.deepEqual(await receive(), {type:"error",message:"invalid JSON"});
        ws.send(JSON.stringify({type:"message",content:" "}));
        assert.deepEqual(await receive(), {type:"error",message:"empty message"});
        await call(path,"PATCH",{maxTurns:1});
        if(port===8303){
            db.query("UPDATE chat_groups SET project_path=? WHERE id=?").run("/scratch/vanished-group-directory",group.id);
            ws.send(JSON.stringify({type:"message",content:"historic missing"}));
            assert.deepEqual(await receive(),{type:"error",message:"Group working directory is no longer a directory"});
        }
        const historicPath=projectPath+"-historic";
        mkdirSync(historicPath);
        db.query("UPDATE chat_groups SET project_path=? WHERE id=?").run(historicPath,group.id);
        ws.send(JSON.stringify({type:"message",content:"@Lead reply to the group"}));
        const events=[];
        while(events.at(-1)?.type!=="group_done"){
            const frame=await receive();
            assert.notEqual(frame.type,"error",JSON.stringify(frame));
            events.push(frame);
        }
        const posts=events.filter(e=>e.type==="group_message").map(e=>e.message);
        assert.deepEqual(posts.map(p=>p.fromMember),["user","Lead"]);
        assert.ok(posts[1].data.full);
        assert.equal(events.at(-1).turns,1);
        assert.equal(events.at(-1).reason,"cap_reached");
        await call(path,"PATCH",{maxTurns:2});
        assert.deepEqual(await call(path+"/message","POST",{content:"@Reader @Lead @Reader both reply"}),[200,{ok:true,data:{started:true}}]);
        const replies=[];
        for (;;) {
            const frame=await receive();
            assert.notEqual(frame.type,"error",JSON.stringify(frame));
            if(frame.type==="group_message" && frame.message.fromMember!=="user") replies.push(frame.message);
            if(frame.type==="group_done"){
                assert.equal(frame.reason,"cap_reached");
                assert.equal(frame.turns,2);
                break;
            }
        }
        assert.deepEqual(replies.sort((a,b)=>a.turnIndex-b.turnIndex).map(m=>m.fromMember),["Reader","Lead"]);
        await call(path,"PATCH",{maxTurns:3});
        ws.send(JSON.stringify({type:"message",content:"Please choose a speaker"}));
        const routed=[];
        for (;;) {
            const frame=await receive();
            assert.notEqual(frame.type,"error",JSON.stringify(frame));
            if(frame.type==="group_message" && frame.message.fromMember!=="user") routed.push(frame.message.fromMember);
            if(frame.type==="group_done") {
                assert.equal(frame.reason,"no_more_mentions");
                break;
            }
        }
        assert.deepEqual(routed,["Reader"]);
        assert.deepEqual(await call(path+"/stop","POST"),[200,{ok:true,data:{status:"paused"}}]);
        assert.equal((await call(path))[1].data.status,"paused");
        const before=(await call(path+"/feed"))[1];
        assert.deepEqual(await call(path+"/resume","POST"),[200,{ok:true,data:{status:"active"}}]);
        assert.equal((await call(path))[1].data.status,"idle");
        assert.deepEqual((await call(path+"/feed"))[1],before);
        db.query("UPDATE chat_groups SET project_path=? WHERE id=?").run(projectPath,group.id);
    } finally {
        ws.close();
    }
    console.log("PASS group socket greeting and input errors",port);
    const transcriptRef=(await call(path+"/feed"))[1].data.messages.find(m=>m.fromMember==="Lead").fullSessionRef;
    const transcriptUrl="/transcript?sessionRef="+encodeURIComponent(transcriptRef);
    const own=await call(path+transcriptUrl);
    assert.equal(own[0],200,JSON.stringify(own));
    assert.ok(own[1].data.messages.some(m=>m.role==="assistant" && m.content.includes("Reply to:")));
    assert.equal(own[1].data.config.cwd,projectPath+"-historic");
    const missing=[404,{ok:false,error:"Transcript not found"}];
    assert.deepEqual(await call(path+"/transcript?sessionRef=no-fixture-here"),missing);
    if(port===8303) {
        const another=(await create([leader]))[1].data.id;
        assert.deepEqual(await call("/"+another+transcriptUrl),missing);
        await call("/"+another,"DELETE");
    }
    console.log("PASS own-group transcript and unavailable reference",port);
    const lead=members.find(m=>m.role==="leader");
    const reader=members.find(m=>m.role==="member");
    assert.equal((await call(path+"/members/"+lead.id,"DELETE"))[0],400);
    assert.equal((await call(path+"/members/"+reader.id,"PATCH",{role:"leader"}))[1].data.role,"leader");
    assert.equal((await call(path+"/members/"+lead.id,"DELETE"))[0],200);
    assert.equal((await call(path+transcriptUrl))[0],200);
    assert.equal((await call(path+"/members/"+reader.id,"DELETE"))[0],400);
    const added=await call(path+"/members","POST",{role:"leader",name:" Next "});
    assert.equal(added[1].data.name,"Next");
    const patched=await call(path,"PATCH",{maxTurns:3});
    assert.equal(patched[1].data.maxTurns,3);
    assert.equal(patched[1].data.members.filter(m=>m.role==="leader").length,1);
    for(let i=0;i<4;i++){
        db.query("INSERT INTO chat_group_messages(id,group_id,from_member,kind,turn_index,summary) VALUES(?,?,'user','chat',?,?)")
          .run("msg-"+i,group.id,i,"text "+i);
    }
    const feed=(await call(path+"/feed?limit=2&sinceTurn=0"))[1].data.messages;
    assert.deepEqual(feed.map(m=>m.turnIndex),[2,3]);
    assert.equal((await call(path,"DELETE"))[0],200);
    assert.deepEqual((await call(listing))[1].data,[]);
    assert.equal(db.query("SELECT count(*) n FROM chat_group_members WHERE group_id=?").get(group.id).n,0);
    assert.equal(db.query("SELECT count(*) n FROM chat_group_messages WHERE group_id=?").get(group.id).n,0);
    db.close();
    console.log("PASS group membership, leadership transfer, feed window and cascade deletion",port);
}
