import assert from "node:assert/strict";
import {existsSync,mkdirSync,readFileSync,symlinkSync,writeFileSync} from "node:fs";
import {Database} from "bun:sqlite";

for(const [port,home,file,sql] of [
    [8305,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
    [8303,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"]
]){
    assert.ok(home.startsWith("/scratch/"));
    const db=new Database(home+"/"+file,{readonly:true});
    const {token}=db.query(sql).get();
    db.close();
    const project="/scratch/resources-"+port;
    const root=project+"/.claude/skills";
    const outside="/scratch/kit-"+port;
    mkdirSync(root,{recursive:true});
    mkdirSync(outside);
    const url="http://127.0.0.1:"+port+"/api/ai-resources";
    async function call(method,suffix,data){
        const query=method==="GET"?"?"+new URLSearchParams({project,...data}):"";
        const res=await fetch(url+suffix+query,{method,headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},body:method==="GET"?undefined:JSON.stringify({project,...data})});
        return [res.status,await res.json()];
    }
    const path=root+"/kit/SKILL.md";
    writeFileSync(outside+"/SKILL.md","from kit");
    symlinkSync(outside,root+"/kit");
    assert.deepEqual(await call("GET","/content",{path}),[200,{ok:true,data:{content:"from kit"}}]);
    assert.deepEqual(await call("PUT","/content",{path,content:"updated"}),[200,{ok:true,data:true}]);
    assert.equal(readFileSync(outside+"/SKILL.md","utf8"),"updated");
    assert.equal((await call("DELETE","",{path,type:"skill"}))[0],200);
    assert.equal(existsSync(root+"/kit"),false);
    assert.equal(readFileSync(outside+"/SKILL.md","utf8"),"updated");
    const params={type:"skill",name:"local",scope:"project"};
    const local=root+"/local/SKILL.md";
    assert.deepEqual(await call("POST","",params),[201,{ok:true,data:{filePath:local}}]);
    assert.equal((await call("POST","",params))[0],400);
    assert.equal((await call("POST","/duplicate",{...params,name:"copy",path:local}))[0],201);
    assert.ok(readFileSync(root+"/copy/SKILL.md","utf8").includes("name: copy"));
    const low=project+"/.claude/commands";
    const high=project+"/.ppm/commands";
    for(const dir of [low,high]){
        mkdirSync(dir,{recursive:true});
        writeFileSync(dir+"/same.md","---\ndescription: Fixture command\n---\nbody");
    }
    const [listStatus,listing]=await call("GET","",{});
    assert.equal(listStatus,200);
    const entries=listing.data.groups.find(g=>g.type==="command").items.filter(i=>i.name==="same");
    assert.equal(entries.length,2);
    assert.deepEqual(entries.map(i=>[i.source,i.filePath,i.shadowed,i.readOnly]),[
        ["project-ppm",high+"/same.md",false,false],["project-claude",low+"/same.md",true,false]
    ]);
    assert.equal(entries[0].overrides,1);
    assert.deepEqual(entries[1].shadowedBy,{name:"same",source:"project-ppm"});
    assert.ok(listing.data.stats.shadowed>=1);
    console.log("PASS AI resources listing and shadowed definitions",port);
    symlinkSync(outside,root+"/local/nested");
    assert.equal((await call("DELETE","",{path:local,type:"skill"}))[0],200);
    assert.ok(existsSync(outside+"/SKILL.md"));
    assert.equal((await call("GET","/content",{path:outside+"/SKILL.md"}))[0],400);
    console.log("PASS AI resource create, duplicate, lexical read/write and symlink-safe delete",port);
    if(port===8303){
        writeFileSync(root+"/SKILL.md","root fixture");
        assert.equal((await call("DELETE","",{path:root+"/SKILL.md",type:"skill"}))[0],400);
        assert.equal(readFileSync(root+"/SKILL.md","utf8"),"root fixture");
        console.log("PASS refuse recursive deletion of a managed resource root",port);
    }
}
