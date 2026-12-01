import assert from "node:assert/strict";
import { mkdirSync,writeFileSync,readFileSync,existsSync,unlinkSync } from "node:fs";
import { Database } from "bun:sqlite";

// The harness picks the ports (PPM_RS_PORT for ppm-rs, two above for the reference); 8303 when it does not.
const RS_PORT = Number(process.env.PPM_RS_PORT || 8303);
for (const [port, home, file, query] of [
    [RS_PORT + 2, process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
    [RS_PORT, process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
]) {
    assert.ok(home.startsWith("/scratch/"));
    const db = new Database(home+"/"+file,{readonly:true});
    const {token} = db.query(query).get();
    const request = async (path, method, data) => {
        const response = await fetch(`http://127.0.0.1:${port}/api/${path}`,{
            method, headers:{ Authorization:"Bearer "+token, "Content-Type":"application/json" },
            body:data === undefined ? undefined : JSON.stringify(data)
        });
        return [response.status,await response.json()];
    };
    const settings = body => request("memory/settings","PUT",body);
    assert.deepEqual(await settings({embedding:{source:"unknown"}}),[400,{ok:false,error:'source must be "off", "local" or "api"'}]);
    assert.deepEqual(await settings({enabled:"false"}),[400,{ok:false,error:"enabled must be a boolean"}]);
    const marker = "fixture-key-"+port;
    const expected = [200,{ok:true,data:{enabled:false,embedding:{source:"off",has_api_key:true,api_model:"fixture-model"}}}];
    assert.deepEqual(await settings({enabled:false,embedding:{source:"off",api_key:marker,api_model:" fixture-model "}}),expected);
    assert.deepEqual(await settings({embedding:{api_key:" "}}),expected);
    if(port===RS_PORT){
        for(const [method,patch] of [["GET",undefined],["PUT",{memory:{embedding:{api_key:"replacement"}}}],["PUT",{memory:null}]]){
            const [status,body]=await request("settings/ai",method,patch);
            assert.equal(status,200);
            assert.equal(Object.hasOwn(body.data.memory.embedding,"api_key"),false);
            assert.equal(Object.hasOwn(body.data.memory.embedding,"has_api_key"),false);
        }
        assert.equal(db.query("SELECT json_extract(value,'$.memory.embedding.api_key') = ? AS preserved FROM settings WHERE key='ai'").get(marker).preserved,1);
    }
    assert.deepEqual(await settings({}),expected);
    const [statusCode,statusReply]=await request("memory/status","GET");
    assert.equal(statusCode,200,JSON.stringify(statusReply));
    const status=statusReply.data;
    assert.equal(status.root,home+"/memory");
    assert.deepEqual(status.counts,{project:0,global:0,archived:0});
    assert.deepEqual(Object.keys(status.providers).sort(),["antigravity","claude","codex"]);
    for(const provider of Object.values(status.providers)) assert.equal(provider.count,0);
    assert.deepEqual(status.embedding,{...expected[1].data.embedding,model:null,ready:false,
        reason:"No embedding source is set; search uses full text only",vectors:0,total:0,running:false,
        install:{state:"not-installed"}});
    console.log("PASS fresh memory status and public embedding metadata",port);
    if(port===RS_PORT){
        const dir=home+"/memory/global";
        mkdirSync(dir,{recursive:true});
        writeFileSync(dir+"/fixture.md","---\nname: Fixture\n---\nsearchable marker\n");
        const view=async()=>(await request("memory/status","GET"))[1].data;
        assert.deepEqual((await view()).counts,{project:0,global:1,archived:0});
        const index=new Database(home+"/memory/index.db",{readonly:true});
        assert.equal(index.query("SELECT count(*) AS n FROM memories_fts WHERE memories_fts MATCH 'searchable'").get().n,1);
        writeFileSync(dir+"/fixture.md","---\narchived: true\n---\nrevised marker\n");
        assert.deepEqual((await view()).counts,{project:0,global:0,archived:1});
        assert.equal(index.query("SELECT count(*) AS n FROM memories_fts WHERE memories_fts MATCH 'searchable'").get().n,0);
        unlinkSync(dir+"/fixture.md");
        assert.equal((await view()).counts.archived,0);
        assert.equal(index.query("SELECT count(*) AS n FROM memories_fts").get().n,0);
        index.close();
        console.log("PASS Markdown indexing, archive and removal",port);
    }
    const probe = fields => request("memory/embedding/test","POST",fields);
    assert.deepEqual(await probe({}),[400,{ok:false,error:"Choose Local model or API to test"}]);
    assert.deepEqual(await probe({source:"local"}),[200,{ok:true,data:{ok:false,error:"The local model is not installed"}}]);
    const localDir=home+"/memory-embed";
    mkdirSync(localDir,{recursive:true});
    writeFileSync(localDir+"/installed.json","{}");
    writeFileSync(localDir+"/embed-host.mjs",`
        import {createInterface} from "node:readline";
        const lines=createInterface({input:process.stdin});
        for await(const line of lines) {
            const req=JSON.parse(line);
            const valid=req.kind==="query" && req.texts[0].startsWith("query: PPM keeps");
            console.log(JSON.stringify({id:req.id,vectors:valid?[[1,2]]:[]}));
        }
    `);
    const local=await probe({source:"local"});
    assert.equal(local[1].data.dims,2,JSON.stringify(local));
    let received;
    const typed = "fixture-typed-"+port;
    const endpoint = Bun.serve({hostname:"127.0.0.1",port:0,async fetch(req){
        received = {path:new URL(req.url).pathname,body:await req.json(),usedStored:req.headers.get("authorization")==="Bearer "+marker};
        if(received.path==="/invalid/embeddings"){
            return Response.json({error:{message:`rejected ${typed} and ${marker}`}}, {status:400});
        }
        return Response.json({data:[{index:0,embedding:[0.1,0.2,0.3]}]});
    }});
    try {
        const base = endpoint.url.origin;
        const success = await probe({source:"api",api_model:"fixture-e5-small",api_url:base+"/v1/"});
        assert.equal(success[1].data.ok,true,JSON.stringify(success));
        assert.equal(success[1].data.dims,3);
        assert.deepEqual(received,{path:"/v1/embeddings",usedStored:true,body:{model:"fixture-e5-small",input:["query: PPM keeps memories that every provider can read."]}});
        const failure = await probe({source:"api",api_url:base+"/invalid",api_key:typed});
        assert.deepEqual(failure,[200,{ok:true,data:{ok:false,error:"Embedding API HTTP 400: rejected [REDACTED] and [REDACTED]"}}]);
        assert.deepEqual(await settings({}),expected);
    } finally {endpoint.stop(true);}
    console.log("PASS embedding API dimensions, E5 input and masked errors",port);
    const remove = () => request("memory/embedding/install","DELETE");
    assert.deepEqual(await remove(),[200,{ok:true,data:{state:"not-installed"}}]);
    assert.equal(existsSync(localDir),false);
    if(port===RS_PORT){
        const started=await request("memory/embedding/install","POST");
        assert.equal(started[1].data.state,"installing");
        const deadline=Date.now()+10000;
        while(!existsSync(localDir+"/installed.json") && Date.now()<deadline) await Bun.sleep(20);
        assert.equal(JSON.parse(readFileSync(localDir+"/installed.json","utf8")).package,"@huggingface/transformers@4.3.2");
        assert.equal(readFileSync("/scratch/memory-install-steps","utf8"),"packages\nwarm\n");
        assert.deepEqual(await remove(),[200,{ok:true,data:{state:"not-installed"}}]);
    }
    const sync=()=>request("memory/sync","POST");
    assert.deepEqual(await sync(),[409,{ok:false,error:"PPM memory is off"}]);
    const project="/scratch/memory-project-"+port;
    mkdirSync(project);
    const registered=await request("projects","POST",{name:"mem-proj",path:project});
    assert.equal(registered[0],201);
    const native="/scratch/home/.claude/projects/"+project.replace(/[^a-z0-9]/gi,"-")+"/memory";
    mkdirSync(native,{recursive:true});
    writeFileSync(native+"/topic.md","---\nname: Release notes\n---\npassword=fixture000123\n");
    writeFileSync(native+"/MEMORY.md","index only");
    await settings({enabled:true});
    const socket=new WebSocket("ws://127.0.0.1:"+port+"/ws/global?token="+encodeURIComponent(token));
    await new Promise((resolve,reject)=>{socket.onopen=resolve; socket.onerror=reject;});
    const changes=[];
    socket.onmessage=({data})=>{
        const frame=JSON.parse(data);
        if(frame.type==="memory:changed" && Array.isArray(frame.scopes)) changes.push(frame);
    };
    async function expectChange(scopes,projectPath) {
        for(let n=0;!changes.length && n<100;n++) await Bun.sleep(20);
        const event=changes.shift();
        assert.deepEqual(event?.scopes,scopes);
        if(projectPath) assert.equal(event.projectPath,projectPath);
    }
    const first=await sync();
    await expectChange(["project"],project);
    assert.equal(first[0],200,JSON.stringify(first));
    assert.equal(first[1].data.results.find(r=>r.projectPath===project)?.written,1,JSON.stringify(first));
    const second=await sync();
    assert.equal(second[1].data.results.find(r=>r.projectPath===project)?.written,0);
    const projectStatus=async()=>(await request("memory/status?project=mem-proj","GET"))[1].data;
    const imported=await projectStatus();
    assert.equal(imported.providers.claude.count,1);
    assert.equal(imported.providers.claude.redacted,2);
    assert.equal(imported.counts.project,1);
    const hash=new Bun.CryptoHasher("sha256").update(project).digest("hex").slice(0,16);
    const copy=readFileSync(home+"/memory/projects/"+hash+"/claude-topic.md","utf8");
    assert.ok(copy.includes("[REDACTED]"));
    assert.ok(!copy.includes("fixture000123"));
    unlinkSync(native+"/topic.md");
    assert.equal((await sync())[1].data.results.find(r=>r.projectPath===project).archived,1);
    await expectChange(["project"],project);
    assert.equal((await projectStatus()).counts.archived,1);
    console.log("PASS project Claude memory sync, redaction, repeated sync and archive",port);
    const codexDir="/scratch/home/.codex/memories";
    mkdirSync(codexDir,{recursive:true});
    writeFileSync(codexDir+"/memory_summary.md","v2\n# Shared conventions\nUse fixture data.\n");
    await sync();
    await expectChange(["global"]);
    socket.close();
    assert.equal((await projectStatus()).counts.global,1);
    const globalCopy=readFileSync(home+"/memory/global/codex-summary.md","utf8");
    assert.ok(globalCopy.includes("# Shared conventions"));
    assert.ok(!globalCopy.includes("v2\n#"));
    assert.equal((await sync())[1].data.results.reduce((n,r)=>n+r.written,0),0);
    unlinkSync(codexDir+"/memory_summary.md");
    await sync();
    assert.equal((await projectStatus()).counts.global,0);
    console.log("PASS shared Codex summary import and archive",port);
    const codexHome="/scratch/home/.codex";
    const generation=port===RS_PORT?2:1;
    const statePath=codexHome+"/state_"+generation+".sqlite";
    const stagePath=codexHome+"/memories_v2_"+generation+".sqlite";
    const stateDb=new Database(statePath,{create:true});
    stateDb.exec("CREATE TABLE threads(id TEXT,cwd TEXT,memory_mode TEXT)");
    const thread=stateDb.prepare("INSERT INTO threads VALUES(?,?,?)");
    thread.run("enabled1",project,"enabled");
    thread.run("disabled",project,"disabled");
    thread.run("foreign1","/scratch/other","enabled");
    const stage=new Database(stagePath,{create:true});
    stage.exec("CREATE TABLE stage1_outputs(thread_id TEXT,raw_memory TEXT,rollout_summary TEXT,source_updated_at INTEGER)");
    for(const id of ["enabled1","disabled","foreign1"]) stage.query("INSERT INTO stage1_outputs VALUES(?,?,?,?)").run(id,"Synthetic thread note","# Fixture summary",1700000000);
    stage.close();
    await sync();
    assert.equal((await projectStatus()).providers.codex.count,1);
    assert.equal((await projectStatus()).counts.project,1);
    const broken=new Database(stagePath);
    broken.exec("ALTER TABLE stage1_outputs RENAME TO temporarily_unavailable");
    broken.close();
    await sync();
    assert.ok((await projectStatus()).providers.codex.error);
    assert.equal((await projectStatus()).counts.project,1);
    const repaired=new Database(stagePath);
    repaired.exec("ALTER TABLE temporarily_unavailable RENAME TO stage1_outputs");
    repaired.close();
    stateDb.exec("UPDATE threads SET memory_mode='disabled'");
    stateDb.close();
    await sync();
    assert.equal((await projectStatus()).counts.project,0);
    console.log("PASS Codex project scope, disabled threads and unavailable source recovery",port);
    const knowledge="/scratch/home/.gemini/antigravity/knowledge/item-"+port;
    mkdirSync(knowledge+"/artifacts/nested",{recursive:true});
    writeFileSync(knowledge+"/metadata.json",JSON.stringify({title:" Fixture ",summary:" Generated "}));
    writeFileSync(knowledge+"/artifacts/nested/file.md","Fixture note.");
    await sync();
    const artifactCopy=readFileSync(home+"/memory/global/agy-item-"+port+".md","utf8");
    assert.ok(artifactCopy.includes("## nested/file.md\n\nFixture note."));
    assert.equal((await projectStatus()).providers.antigravity.count,1);
    assert.equal((await sync())[1].data.results.reduce((n,r)=>n+r.written,0),0);
    unlinkSync(knowledge+"/metadata.json");
    await sync();
    assert.equal((await projectStatus()).counts.global,0);
    console.log("PASS Antigravity global artifact import, repeated sync and archive",port);
    db.close();
    console.log("PASS memory settings validation, secret preservation and public shape",port);
}
