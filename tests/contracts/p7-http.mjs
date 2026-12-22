import assert from "node:assert/strict";
import {Database} from "bun:sqlite";

import {mkdirSync,writeFileSync,existsSync} from "node:fs";
const id = "@ppm/ext-git-graph";
const results = [];
let referenceModels;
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
  const project=await fetch(new URL("/api/projects",url),{method:"POST",headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},body:JSON.stringify({name:"tree",path:dir})});
  assert.equal(project.status,201);
  for(const [headers,status] of [[{},401],[{Authorization:"Bearer "+token},401],[{Origin:"http://example.invalid"},403]]){
    assert.equal((await fetch(new URL("/api/ext-mcp",url),{method:"POST",headers})).status,status);
  }
  writeFileSync(dir+"/package.json",JSON.stringify({name,version:"1.0.0",main:"index.ts",ppm:{displayName:"Local Tree"},contributes:{commands:[{command:"tree.inspect",title:"Inspect tree"}]}}));
  writeFileSync(dir+"/index.ts",`export function activate(context,api){
    let tabResult,lastOrigin;
    context.subscriptions.push(api.commands.registerCommand("tree.inspect",async op=>{
      if(op?.open){tabResult=await api.ppm.chat.openTab(op.open);return tabResult;}
      if(op==="origin")return lastOrigin;
      if(op==="tabResult")return tabResult;
      if(op==="bind"){
        const reg=api.ppm.mcp.registerToolset({id:"sample",title:"Fixture",tools:[{name:"echo",description:"Return fixture marker",inputSchema:{type:"object",properties:{marker:{type:"string"}}}}]},(name,args,ctx)=>{lastOrigin=ctx.turnOrigin;return {text:"echo "+ctx.sessionId+" "+args.marker+" "+ctx.turnOrigin};});
        context.subscriptions.push(reg);
        await reg.registered;
        const session=await api.ppm.chat.createSession({projectName:"tree",providerId:"claude",title:"Bound fixture",bindable:true});
        await api.ppm.chat.bind(session.sessionId,{toolsets:["sample"],toolPolicy:{readRoots:[],writeRoots:[]},instructions:"Echo the fixture marker."});
        return await api.ppm.chat.getBinding(session.sessionId);
      }
      if(op?.send)return await api.ppm.chat.send(op.send,{content:op.content,permissionMode:"default"});
      if(op?.cancel){await api.ppm.chat.cancel(op.cancel);return true;}
      if(op?.state)return await api.ppm.chat.state(op.state);
      if(op?.answer)return await api.ppm.chat.lastAssistantText(op.answer);
      if(op==="set"){await context.globalState.update("count",17);return true;}
      if(op==="get")return context.globalState.get("count");
      if(op==="secret")return await api.workspace.getConfiguration("auth").get("token",null);
      if(op==="structured")return await api.ppm.ai.complete({provider:"codex",model:"gpt-5.1-codex-mini",system:"",prompt:"structured retry fixture",jsonSchema:{type:"object",properties:{marker:{type:"string"}},required:["marker"],additionalProperties:false}});
      if(op==="cancelCompletion"){
        const controller=new AbortController();
        const call=api.ppm.ai.complete({provider:"claude",model:"haiku",system:"",prompt:"wait for extension cancel fixture"},{signal:controller.signal});
        controller.abort();
        try{await call;}catch(e){return e.code;}
      }
      if(op==="codexCompletion")return await api.ppm.ai.complete({provider:"codex",model:"gpt-5.1-codex-mini",system:"Answer briefly",prompt:"one-shot fixture"});
      if(op==="claudeCompletion")return await api.ppm.ai.complete({provider:"claude",model:"haiku",system:"Answer briefly",prompt:"one-shot fixture"});
      if(op==="invalidCompletion")try{await api.ppm.ai.complete({provider:"unsupported",model:"test",system:"",prompt:"fixture"});}catch(e){return {code:e.code,message:e.message};}
      if(op==="models")return await api.ppm.ai.listModels();
      if(op==="usage")return await api.ppm.usage.get();
      if(op==="presence")return await api.ppm.presence.get();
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
  assert.deepEqual(await inspect("invalidCompletion"),{code:"BAD_REQUEST",message:"provider must be one of claude, codex"});
  assert.equal(await inspect("cancelCompletion"),"ABORTED");
  assert.deepEqual((await inspect("structured")).json,{marker:"ok"});
  const codexCompletion=await inspect("codexCompletion");
  assert.equal(codexCompletion.text,"loopback Codex fixture");
  assert.equal(codexCompletion.provider,"codex");
  const completion=await inspect("claudeCompletion");
  assert.equal(completion.provider,"claude");
  assert.equal(completion.model,"haiku");
  assert.equal(completion.text,"Scripted session");
  assert(Number.isInteger(completion.inputTokens) && Number.isInteger(completion.outputTokens));
  const models=await inspect("models");
  assert(models.claude.includes("claude-opus-5-5") && Array.isArray(models.codex));
  models.claude.sort(); // ppm-rs lists them by family (ppm/242), TS in its table's order
  if(referenceModels)assert.deepEqual(models,referenceModels);else referenceModels=models;
  const usage=await inspect("usage");
  assert.deepEqual(usage.accounts,[]);
  assert(Number.isFinite(Date.parse(usage.now)));
  assert.deepEqual(await inspect("presence"),{active:false,idleMs:null,lastInputAt:null,activeWindowMs:600000});
  const activity=new WebSocket("ws://127.0.0.1:"+port+"/ws/global?token="+encodeURIComponent(token));
  try{
    await new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>reject(Error("presence input timeout")),5000);
      activity.onmessage=e=>{
        const frame=JSON.parse(e.data);
        if(frame.type==="global_ready"){
          activity.send(JSON.stringify({type:"presence:input"}));
          activity.send(JSON.stringify({type:"ping"}));
        }
        if(frame.type==="pong"){clearTimeout(timer);resolve();}
      };
    });
    const after=await inspect("presence");
    assert(after.active && after.idleMs>=0 && Number.isFinite(Date.parse(after.lastInputAt)));
  }finally{activity.close();}
  const binding=await inspect("bind");
  assert.deepEqual(await inspect({state:binding.sessionId}),{running:false,phase:"idle"});
  assert.equal(await inspect({answer:binding.sessionId}),null);
  assert.deepEqual(binding.toolsets,["sample"]);
  assert.deepEqual(await inspect({send:binding.sessionId,content:"EXT: unattended"}),{sessionId:binding.sessionId,queued:false});
  let finished=false;
  for(let i=0;i<200;i++){
    if((await inspect({state:binding.sessionId})).phase==="idle" && (await inspect({answer:binding.sessionId}))==="DONE"){finished=true;break;}
    await Bun.sleep(50);
  }
  assert(finished,"headless tool turn finishes without a tab");
  assert.equal(await inspect("origin"),"extension");
  const createForeign=await fetch(new URL("/api/project/tree/chat/sessions",url),{method:"POST",
    headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},body:JSON.stringify({providerId:"claude",title:"Personal fixture chat"})});
  assert.equal(createForeign.status,201);
  const foreign=(await createForeign.json()).data.id;
  assert.deepEqual(await inspect({open:foreign}),{opened:false});
  for(const op of [{state:foreign},{answer:foreign},{cancel:foreign},{send:foreign,content:"fixture only"}]){
    const [status,response]=await call("POST","/commands/execute",{command:"tree.inspect",args:[op]});
    assert.equal(status,500);assert.match(response.error,/not created by this extension/);
    assert.equal(response.data,undefined);
  }
  const connect=async()=>{
    const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/extensions?token="+encodeURIComponent(token));
    const frames=[];
    ws.onopen=()=>ws.send(JSON.stringify({type:"ready"}));
    ws.onmessage=e=>frames.push(JSON.parse(e.data));
    for(let i=0;i<200 && !frames.some(f=>f.type==="contributions:update");i++)await Bun.sleep(25);
    const clientId=frames.find(f=>f.type==="client:hello")?.clientId;
    assert(clientId);
    return {ws,frames,clientId};
  };
  const a=await connect(),b=await connect();
  try{
    a.ws.send(JSON.stringify({type:"command:execute",command:"tree.inspect",args:[{open:foreign}]}));
    for(let i=0;i<200 && !a.frames.some(f=>f.type==="tab:open");i++)await Bun.sleep(25);
    const tab=a.frames.find(f=>f.type==="tab:open");
    assert.equal(tab?.metadata.sessionId,foreign);
    assert.equal(tab.clientId,a.clientId);
    assert(!b.frames.some(f=>f.type==="tab:open" && f.clientId===b.clientId));
    assert.deepEqual(await inspect("tabResult"),{opened:true});
    console.log("PASS personal chat opens in invoking browser; extension reads denied",port);
  }finally{a.ws.close();b.ws.close();}
  const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/tree/chat/"+binding.sessionId+"?providerId=claude&token="+encodeURIComponent(token));
  const frames=[];
  try{
    await new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>reject(Error("bound turn timeout "+port+" "+frames.map(f=>f.type).join(","))),30000);
      ws.onmessage=e=>{
        const f=JSON.parse(e.data);frames.push(f);
        if(f.type==="session_state")ws.send(JSON.stringify({type:"message",content:"EXT: fixture-only",permissionMode:"default",clientMessageId:crypto.randomUUID()}));
        if(f.type==="approval_request")ws.send(JSON.stringify({type:"approval_response",requestId:f.requestId,approved:true}));
        if(f.type==="done"){clearTimeout(timer);resolve();}
      };
    });
  }finally{ws.close();}
  assert(!frames.some(f=>f.type==="approval_request"),"bound policy decides the extension tool");
  assert(frames.some(f=>f.type==="tool_result" && JSON.stringify(f.output).includes("echo "+binding.sessionId+" fixture-only")),JSON.stringify(frames.filter(f=>["error","tool_result","done"].includes(f.type))));
  assert.equal(typeof await inspect({answer:binding.sessionId}),"string");
  assert.equal(await inspect("origin"),"ws");
  const cancelWs=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/tree/chat/"+binding.sessionId+"?providerId=claude&token="+encodeURIComponent(token));
  let cancelRequested=false;
  try {
    await new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>reject(Error("extension cancel timed out on "+port)),30000);
      cancelWs.onmessage=async e=>{
        const f=JSON.parse(e.data);
        if(f.type==="session_state")cancelWs.send(JSON.stringify({type:"message",content:"wait for extension cancel fixture",clientMessageId:crypto.randomUUID()}));
        if(f.type==="text"){clearTimeout(timer);reject(Error("cancelled turn returned text"));}
        if(f.type==="phase_changed" && f.phase==="thinking" && !cancelRequested){cancelRequested=true;try{assert.equal(await inspect({cancel:binding.sessionId}),true);}catch(err){clearTimeout(timer);reject(err);}}
        if(cancelRequested && f.type==="phase_changed" && f.phase==="idle"){clearTimeout(timer);resolve();}
      };
    });
  } finally {cancelWs.close();}
  assert.equal((await inspect({state:binding.sessionId})).running,false);
  console.log("PASS session-bound extension MCP tool returns the bound chat ID",port);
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
