import assert from "node:assert/strict";
import {Database} from "bun:sqlite";
import {mkdirSync,writeFileSync,symlinkSync} from "node:fs";
import {LANGUAGE_SERVERS} from "/oracle/src/services/lsp/server-registry.ts";
const catalog=await Bun.file("/registry.json").json();
for(const ref of LANGUAGE_SERVERS){
  assert.equal(JSON.stringify(catalog.find(d=>d.id===ref.id).install),JSON.stringify(ref.install),ref.id+" pinned install plan");
}
const text='const foo = {alpha: 1, beta: 2};\nfoo.\nconst broken: string = 1;\n';
for(const [port,home,file,sql] of [
  [8305,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  [8303,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"]]){
  assert(home.startsWith("/scratch/"));
  const db=new Database(home+"/"+file,{readonly:true});const token=db.query(sql).get().token;db.close();
  const root="/scratch/lsp-"+port;
  mkdirSync(root);symlinkSync("/oracle/node_modules",root+"/node_modules");
  writeFileSync(root+"/tsconfig.json",'{"compilerOptions":{"strict":true}}');
  writeFileSync(root+"/test.ts",text);
  const base="http://127.0.0.1:"+port;
  const headers={Authorization:"Bearer "+token,"Content-Type":"application/json"};
  assert.equal((await fetch(base+"/api/projects",{method:"POST",headers,body:JSON.stringify({name:"lsptest",path:root})})).status,201);
  const mutate=async(path,serverId)=>{
    const response=await fetch(base+path,{method:"POST",headers,body:JSON.stringify({serverId})});
    return [response.status,await response.json()];
  };
  assert.deepEqual(await mutate("/api/lsp/install","unknown"),[400,{ok:false,error:"No such language server"}]);
  assert.equal((await mutate("/api/project/lsptest/lsp/install","gopls"))[0],200);
  const rows=(await (await fetch(base+"/api/lsp/servers",{headers})).json()).data.servers;
  assert(rows.some(s=>s.id==="gopls" && s.removable && s.origin==="ppm"));
  assert.equal((await mutate("/api/lsp/uninstall","gopls"))[0],200);
  assert.equal((await mutate("/api/lsp/uninstall","gopls"))[0],400);
  const ws=new WebSocket(base.replace("http:","ws:")+"/ws/project/lsptest/lsp?token="+encodeURIComponent(token));
  const frames=[];ws.onmessage=e=>frames.push(JSON.parse(e.data));
  async function take(test){
    for(let n=0;n<300;n++){let i=frames.findIndex(test);if(i>=0)return frames.splice(i,1)[0];await Bun.sleep(50);}
    throw Error("LSP timeout port "+port+" "+frames.map(f=>[f.t,f.method,f.reason,f.message]).join(";"));
  }
  const send=f=>ws.send(JSON.stringify(f));
  try{
    await take(f=>f.t==="hello");
    const path="test.ts",clientUri="inmemory://model/1";
    send({t:"open",path,text,clientUri,version:1});
    assert((await take(f=>f.t==="ready")).capabilities.completionProvider);
    const status=await (await fetch(base+"/api/project/lsptest/lsp/status?path=test.ts",{headers})).json();
    assert.equal(status.data.language,"typescript");
    assert(status.data.servers.some(s=>s.id==="typescript" && s.installed && s.origin==="project" && !s.removable));
    assert(status.data.running.some(s=>s.serverId==="typescript" && s.state==="ready" && s.subscribers===1 && s.rootPath===root));
    const catalog=await (await fetch(base+"/api/lsp/servers",{headers})).json();
    assert.equal(catalog.data.installDir,home+"/lsp-servers");
    assert(catalog.data.servers.length>10 && catalog.data.running.length>0);
    send({t:"change",path,version:3,changes:[{text:"dropped change"}]});
    await take(f=>f.t==="resync"&&f.path===path);
    send({t:"change",path,text,version:4});
    send({t:"request",path,id:7,method:"textDocument/completion",params:{textDocument:{uri:clientUri},position:{line:1,character:4}}});
    const result=(await take(f=>f.t==="response"&&f.id===7)).result;
    assert((result.items??result).some(i=>i.label==="alpha"));
    await take(f=>f.method==="textDocument/publishDiagnostics"&&f.params.uri===clientUri&&f.params.diagnostics.some(d=>d.code===2322));
    send({t:"close",path});
    console.log("PASS port",port,"real TypeScript completion, Monaco diagnostics URI, version gap and full resync");
  }finally{ws.close();}
}
