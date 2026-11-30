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
    const lead=members.find(m=>m.role==="leader");
    const reader=members.find(m=>m.role==="member");
    assert.equal((await call(path+"/members/"+lead.id,"DELETE"))[0],400);
    assert.equal((await call(path+"/members/"+reader.id,"PATCH",{role:"leader"}))[1].data.role,"leader");
    assert.equal((await call(path+"/members/"+lead.id,"DELETE"))[0],200);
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
