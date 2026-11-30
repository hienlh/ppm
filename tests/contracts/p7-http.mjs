import assert from "node:assert/strict";
import {Database} from "bun:sqlite";

import {mkdirSync,writeFileSync,existsSync} from "node:fs";
const id = "@ppm/ext-git-graph";
const results = [];
mkdirSync("/scratch/ppm-install-fixture");
writeFileSync("/scratch/ppm-install-fixture/package.json",JSON.stringify({name:"ppm-install-fixture",version:"1.0.0",main:"index.ts",ppm:{displayName:"Installed fixture"}}));
writeFileSync("/scratch/ppm-install-fixture/index.ts","export function activate(){}");
for (const [port, home, file, query] of [
  [8305, process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  [8303, process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
]) {
  assert(home.startsWith("/scratch/"));
  const db = new Database(home + "/" + file, {readonly:true});
  const {token} = db.query(query).get();
  db.close();
  const url = "http://127.0.0.1:" + port + "/api/extensions/contributions";
  assert.equal((await fetch(url)).status, 401);
  const result = await fetch(url, {headers:{Authorization:"Bearer " + token}});
  assert.equal(result.status, 200);
  const {ok, data} = await result.json();
  assert.equal(ok, true);
  async function call(method,path,body) {
    const res=await fetch(new URL("/api/extensions"+path,url),{method,
      headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},
      body:body===undefined?undefined:JSON.stringify(body)});
    return [res.status,await res.json()];
  }
  const [installCode,installed]=await call("POST","/install",{name:"ppm-install-fixture"});
  assert.equal(installCode,201,JSON.stringify(installed));assert.equal(installed.data.id,"ppm-install-fixture");
  assert.equal((await call("DELETE","/ppm-install-fixture"))[0],200);
  assert(!existsSync(home+"/extensions/node_modules/ppm-install-fixture"));
  assert(existsSync("/scratch/ppm-install-fixture/package.json"));
  console.log("PASS offline fixture package installation and removal",port);
  const dir="/scratch/ext-"+port;
  mkdirSync(dir);
  const name="local-tree-fixture";
  writeFileSync(dir+"/package.json",JSON.stringify({name,version:"1.0.0",main:"index.ts",ppm:{displayName:"Local Tree"},contributes:{commands:[{command:"tree.inspect",title:"Inspect tree"}]}}));
  writeFileSync(dir+"/index.ts",`export function activate(context,api){
    context.subscriptions.push(api.commands.registerCommand("tree.inspect",async op=>{
      if(op==="set"){await context.globalState.update("count",17);return true;}
      if(op==="get")return context.globalState.get("count");
      if(op==="secret")return await api.workspace.getConfiguration("auth").get("token",null);
      if(op==="projects")return await api.ppm.chat.listProjects();
      if(op==="invalid")try{await api.ppm.notify({title:"",body:"fixture"});}catch(e){return e.code;}
      return 42;
    }));
  }`);
  assert.equal((await call("POST","/dev-link",{path:dir}))[0],201);
  const lookup=async()=> (await call("GET","/"+name))[1].data;
  assert.equal((await lookup()).activated,true);
  const [execStatus,executed]=await call("POST","/commands/execute",{command:"tree.inspect"});
  assert.equal(execStatus,200);assert.equal(executed.data.result,42);
  assert.equal(executed.data.extensionId,name);
  const inspect=async op=>(await call("POST","/commands/execute",{command:"tree.inspect",args:[op]}))[1].data.result;
  assert.equal(await inspect("set"),true);
  assert.equal(await inspect("secret"),null);
  assert(Array.isArray(await inspect("projects")));
  assert.equal(await inspect("invalid"),"BAD_REQUEST");
  assert((await call("GET",""))[1].data.some(e=>e.id===name && !e.bundled));
  assert.equal((await call("PATCH","/"+name,{enabled:false}))[1].data.enabled,false);
  assert.equal((await lookup()).activated,false);
  assert.equal((await call("POST","/commands/execute",{command:"tree.inspect"}))[1].code,"NOT_ACTIVE");
  assert(!(await call("GET","/contributions"))[1].data.commands.some(c=>c.extId===name));
  assert.equal((await call("PATCH","/"+name,{enabled:true}))[1].data.activated,true);
  assert.equal(await inspect("get"),17,"global state survives reactivation");
  assert((await call("GET","/contributions"))[1].data.commands.some(c=>c.extId===name));
  assert.equal((await call("DELETE","/"+name))[0],200);
  assert.equal((await call("GET","/"+name))[0],404);
  assert(existsSync(dir+"/index.ts"));
  console.log("PASS local dev-link, list, detail, disable, enable, contributions and removal",port);
  const commands = data.commands.filter(c => c.extId === id);
  assert(commands.some(c => c.command === "git-graph.view"));
  results.push({commands, keys:data.keybindings.filter(c => c.extId === id),
    menu:data.menus.commandPalette.filter(c => c.extId === id), settings:data.configuration[id]});
}
assert.deepEqual(results[1], results[0]);
console.log("PASS paired extension contributions, Git Graph setting defaults and pre-login auth");
