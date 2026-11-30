import assert from "node:assert/strict";
import { mkdirSync,writeFileSync,truncateSync,appendFileSync } from "node:fs";
import { Database } from "bun:sqlite";
assert.equal(process.env.HOME,"/scratch/home");
const root=process.env.HOME+"/.claude/teams";
mkdirSync(root,{recursive:true});
for(const [port,home,file,query] of [
    [8305,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
    [8303,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
]){
    const db=new Database(home+"/"+file,{readonly:true});
    const {token}=db.query(query).get();
    db.close();
    const call=async(path,method="GET")=>{
        const r=await fetch("http://127.0.0.1:"+port+"/api/teams"+path,{method,headers:{Authorization:"Bearer "+token}});
        return [r.status,await r.json()];
    };
    assert.deepEqual((await call(""))[1].data,[]);
    mkdirSync(root+"/fixture/inboxes",{recursive:true});
    writeFileSync(root+"/fixture/inboxes/writer.json",JSON.stringify([{text:'{"type":"idle_notification"}',from:"writer",timestamp:"2026-11-30T00:00:00Z"}]));
    const listed=(await call(""))[1].data;
    assert.equal(listed[0].implicit,true);
    assert.equal(listed[0].members[0].agentId,"writer@fixture");
    const detail=(await call("/fixture"))[1].data;
    assert.equal(detail.members[0].status,"idle");assert.equal(detail.messages[0].to,"writer");
    writeFileSync(root+"/fixture/config.json",JSON.stringify({name:"fixture",members:[{name:"lead"}]}));
    assert.equal((await call(""))[1].data[0].implicit,false);
    assert.equal((await call("/fixture"))[1].data.memberCount,2);
    assert.equal((await call("/invalid.name"))[0],400);
    const slug="/scratch/home/.claude/projects/-fixture";
    const team="session-"+port,dir=slug+"/"+team+"/subagents";
    mkdirSync(dir,{recursive:true});writeFileSync(slug+"/"+team+".jsonl","");
    writeFileSync(dir+"/agent-1.meta.json",JSON.stringify({name:"writer",model:"fixture",toolUseId:"spawn"}));
    const transcript=dir+"/agent-1.jsonl",ts="2026-11-30T00:00:00.000Z";
    const line=content=>JSON.stringify({type:"assistant",timestamp:ts,message:{content}})+"\n";
    const first=line([{type:"text",text:"Writing tests"}]);
    const second=line([{type:"tool_use",name:"SendMessage",id:"send",input:{to:"lead",message:"ready"}}]);
    writeFileSync(transcript,first+second.slice(0,-1));
    const address="/"+team+"/members/writer/transcript?projectPath=/fixture";
    const slice=(await call(address))[1].data;
    assert.deepEqual(slice,{member:"writer",events:[{type:"text",content:"Writing tests"}],nextBytes:Buffer.byteLength(first),restarted:false});
    appendFileSync(transcript,"\n");
    const next=(await call(address+"&sinceBytes="+slice.nextBytes))[1].data;
    assert.equal(next.events.length,1);assert.equal(next.events[0].tool,"SendMessage");
    const activity=(await call("/"+team+"/activity"))[1].data;
    assert.equal(activity.members[0].workState,"working");assert.equal(activity.members[0].lastNarrative,"Writing tests");
    assert.deepEqual(activity.outbound,[{from:"writer",to:"lead",text:"ready",timestamp:ts}]);
    assert.deepEqual((await call("/"+team+"/activity"))[1].data.outbound,activity.outbound);
    writeFileSync(transcript,first);
    assert.equal((await call(address+"&sinceBytes="+next.nextBytes))[1].data.restarted,true);
    assert.deepEqual((await call("/"+team+"/activity"))[1].data.outbound,[]);
    console.log("PASS member transcript cursors, partial records, rotation and outbound activity",port);
    if(port===8303){
        truncateSync(transcript,50*1024*1024+1);
        assert.equal((await call(address))[0],413);
        assert.equal((await call(address+"&sinceBytes="+(50*1024*1024+1)))[0],200);
        truncateSync(root+"/fixture/config.json",50*1024*1024+1);
        assert.equal((await call("/fixture"))[0],413);
    }
    assert.deepEqual((await call("/fixture","DELETE"))[1].data,{deleted:"fixture"});
    assert.equal((await call("/fixture"))[0],404);
    console.log("PASS named and implicit teams, inbox status, validated lookup and removal",port);
}
