// Run inside the disposable two-listener namespace with independent, empty data homes.
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { mkdtempSync,existsSync,rmSync,writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";


const listeners = [
  [Number(process.env.PPM_TS_PORT || 8305), process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
  [Number(process.env.PPM_RS_PORT || 8303), process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
];
const clients = listeners.map(([port, home, file, query]) => {
  assert(home?.startsWith("/scratch/"), "run in the scratch namespace");
  const db = new Database(join(home,file), {readonly:true});
  const {token} = db.query(query).get();
  db.close();
  const request = async (path,method,body,login) => {
    const r=await fetch('http://127.0.0.1:'+port+path,{method,headers:{'Content-Type':'application/json',...(login?{Authorization:'Bearer '+token}:{})},body:body===undefined?undefined:JSON.stringify(body)});
    return [r.status,await r.json()];
  };
  return Object.assign(request,{password:token});
});
const failures=[];
// The Claude and Antigravity Daily guard (ppm/232) is ppm-rs only: TS has no usage-cap layer, so its Claude records and usage
// have no `dailyGuardEnabled` / `dailyGuard`. `docs/deviations.md` records it. Codex carries both on both sides.
const RS_ONLY_GUARD_KEYS=["dailyGuardEnabled","dailyGuard"];
const withoutGuard=v=>Array.isArray(v)?v.map(withoutGuard):v&&typeof v==="object"?Object.fromEntries(Object.entries(v).filter(([k])=>!RS_ONLY_GUARD_KEYS.includes(k)).map(([k,x])=>[k,withoutGuard(x)])):v;
async function compare(path,method='GET',body,login=true,normalize0=v=>v) {
  const normalize=path.startsWith("/api/accounts")?v=>withoutGuard(normalize0(v)):normalize0;
  const [a,b]=await Promise.all(clients.map(c=>c(path,method,body,login)));
  try {assert.deepEqual(normalize(b),normalize(a)); console.log('PASS',method,path);}
  catch {failures.push(path);console.log('FAIL',method,path,'HTTP',a[0],b[0]);}
}
for (const path of ["/api/accounts", "/api/accounts/active", "/api/accounts/usage", "/api/accounts/unknown/usage", "/api/accounts/unknown/usage-history", "/api/codex-accounts", "/api/codex-accounts/usage"]) await compare(path);
for (const path of ["/api/accounts/pick", "/api/codex-accounts/pick"]) await compare(path,"POST",{});
for (const body of [{strategy:"bogus"}, {strategy:"fill-first",maxRetry:-1},
  {maxRetry:4,cooldownEnabled:"yes"}, {strategy:"lowest-usage",maxRetry:2,cooldownEnabled:true},
  {strategy:"round-robin",maxRetry:0,cooldownEnabled:false}]) {
  await compare("/api/accounts/settings","PUT",body);
  await compare("/api/accounts/settings");
}
for (const strategy of ["bad","fill-first","lowest-usage","round-robin"]) {
  await compare("/api/codex-accounts/strategy","PUT",{strategy});
  await compare("/api/codex-accounts");
}
assert.deepEqual(failures,[]);
async function lifecycle(call) {
  const request = (path,method="GET",body) => call("/api/accounts"+path,method,body,true);
  const transcript=[];
  const names=new Map();
  function normal(value) {
    if(Array.isArray(value)) return value.map(normal);
    // ppm-rs only, each recorded in `docs/deviations.md`: the Claude and Antigravity Daily guard (ppm/232), and the fields
    // 0.28.0-beta.2 added to an account (usage caps ppm/273, duplicate login and usage cooldown ppm/327).
    if(value && typeof value==="object") return Object.fromEntries(Object.entries(value).filter(([key]) => !["dailyGuardEnabled","dailyGuard","capState","sameAccountAs","usageCooldownSeconds"].includes(key)).map(([key,v]) => [key,key==="createdAt" && Number.isInteger(v) ? "timestamp" : normal(v)]));
    return names.get(value) ?? value;
  }
  for(const name of ["alice","bob"]){
    const response=await request("","POST",{apiKey:"fixture-"+name,label:name});
    assert.equal(response[0],200);
    const id=response[1].data.id;
    assert.match(id,/^[0-9a-f-]{36}$/);
    names.set(id,name);
    transcript.push(normal(response));
  }
  const [a,b]=names.keys();
  for(const [path,method,body] of [
    ["","GET"],["/active","GET"],["/pick","POST",{}],["/pick","POST",{}],
    ["/"+a+"/verify","POST",{}],["/"+a,"PATCH",{label:"  renamed  "}],
    ["/"+b,"PATCH",{status:"disabled"}],["/settings","GET"],["/pick","POST",{}],
    ["","POST",{apiKey:"fixture-bob"}],["/"+b,"PATCH",{status:"active"}],
    ["/"+a,"DELETE"],["/"+b,"DELETE"],["","GET"]
  ]) transcript.push(normal(await request(path,method,body)));
  return transcript;
}
const [expected,actual]=await Promise.all(clients.map(lifecycle));
assert.deepEqual(actual,expected);
console.log("PASS manual Claude enrollment, rotation, park, re-add, rename, verify and deletion");
for(const provider of ["accounts","codex-accounts"]){
  const base="/api/"+provider;
  await compare(base+"/import","POST",{});
  await compare(base+"/import","POST",{data:"invalid"});
  await compare(base+"/import","POST",{data:"invalid",password:"fixture-backup"});
  await compare(base+"/export","POST",{password:"fixture-backup"});
  const exports=await Promise.all(clients.map(async c=>{
    if(provider==="accounts") assert.equal((await c(base,"POST",{apiKey:"fixture-alice"},true))[0],200);
    else assert.equal((await c(base+"/api-key","POST",{apiKey:"fixture-room",label:"Transfer"},true))[0],201);
    const [status,blob]=await c(base+"/export","POST",{ppmPassword:c.password,password:"fixture-backup"},true);
    assert.equal(status,200);
    assert.equal(blob.kdf,"scrypt");
    assert.equal(blob.version,1);
    return JSON.stringify(blob);
  }));
  for(const [i,c] of clients.entries()){
    const send=(password)=>c(base+"/import","POST",{data:exports[1-i],password},true);
    assert.equal((await send("wrong"))[1].error,"Wrong password or corrupted backup");
    if(provider==="accounts"){
      const account=(await c(base,"GET",undefined,true))[1].data[0];
      await c(base+"/"+account.id,"DELETE",undefined,true);
    }
    const [status,result]=await send("fixture-backup");
    assert.equal(status,200);
    assert.equal(result.data.imported,1);
    if(provider==="codex-accounts"){
      const again=await send("fixture-backup");
      assert.equal(again[1].data.skipped,1);
      const records=(await c(base,"GET",undefined,true))[1].data.accounts;
      assert.equal(records.length,2);
      for(const record of records)await c(base+"/"+record.id,"DELETE",undefined,true);
    }
  }
}
assert.deepEqual(failures,[]);
console.log("PASS encrypted backups cross-import in both directions; wrong passwords refused");
for(const client of clients){
  const req=(u,method="GET",body)=>client("/api/accounts/"+u,method,body,true);
  const [s,v]=await req("oauth/url");
  assert.equal(s,200);
  const {url,state}=v.data;
  const params=new URL(url).searchParams;
  assert.equal(params.get("state"),state);
  assert.match(state,/^[0-9a-f]{32}$/);
  assert.equal(params.get("code_challenge_method"),"S256");
  assert.match(params.get("code_challenge"),/^[\w-]{43}$/);
  const exchange=code=>req("oauth/exchange","POST",{code,state});
  assert.equal((await exchange("wrong"))[0],400);
  const [status,account]=await exchange("fixture-code#"+state);
  assert.equal(status,200);
  assert.equal(account.data.label,"Fixture (Team)");
  assert.equal(account.data.email,"oauth@example.invalid");
  assert.equal((await exchange("fixture-code"))[0],410);
  assert.equal((await req("oauth/refresh/"+account.data.id,"POST",{}))[0],200);
  for(const [p,input] of [["test-raw-token",{token:"sk-ant-oat-fixture"}],[account.data.id+"/test-token",{}]]){
    const [code,ans]=await req(p,"POST",input);assert.equal(code,200);
    assert.equal((ans.data.accessToken??ans.data).status,"valid");
  }
  const [code,claim]=await req(account.data.id+"/limit-reset","POST",{grantId:"demo"});
  assert.equal(code,200,JSON.stringify(claim));assert.equal(claim.data.result,"reset");assert.equal(claim.data.kind,"session");
  assert.deepEqual(claim.data.usage.limitResets?.grants?.map(g=>g.id),["demo"],"the usage read lists the account's free limit resets");
  const [,picked]=await req("pick","POST",{});
  assert(picked.data && picked.data.id!==account.data.id,"prefer the other account when the five-hour window is full");
  const ids=[account.data.id];
  const [testStatus,testExport]=await req("test-export","POST",{ppmPassword:client.password,accountIds:ids});
  assert.equal(testStatus,200);assert.equal(testExport.data[0].postExportTokenFull,"sk-ant-oat-fixture");
  const [backupStatus,backup]=await req("export","POST",{ppmPassword:client.password,password:"fixture-full-transfer",accountIds:ids,includeRefreshToken:true,refreshBeforeExport:true});
  assert.equal(backupStatus,200);
  const [importStatus,imported]=await req("import","POST",{data:JSON.stringify(backup),password:"fixture-full-transfer"});
  assert.equal(importStatus,200);assert.deepEqual(imported.data,{imported:1,refreshed:1});
}
console.log("PASS Claude OAuth PKCE, retry, single use, enrollment and refresh");
async function codexLifecycle(client) {
  const req=(path,method="GET",body)=>client("/api/codex-accounts"+path,method,body,true);
  const evidence=[];
  const names=new Map();
  function normal(v){
    if(Array.isArray(v))return v.map(normal);
    if(v && typeof v==="object") return Object.fromEntries(Object.entries(v).filter(([k])=>k!=="capState").map(([k,x])=>[names.get(k)??k,k==="home"?"HOME/"+x.split("/").map(p=>names.get(p)??p).at(-1):k==="addedAt"?"timestamp":normal(x)]));
    return names.get(v)??v;
  }
  async function call(path,method,body){const r=await req(path,method,body);evidence.push(normal(r));return r}
  for(const label of ["full","room"]){
    const [status,v]=await req("/api-key","POST",{apiKey:"fixture-"+label,label});
    assert.equal(status,201,JSON.stringify(v));names.set(v.data.id,label);evidence.push(normal(v.data));
  }
  const [full,room]=names.keys();
  await call("");await call("/pick","POST",{});await call("/usage");
  await call("/"+room,"PATCH",{status:"disabled"});await call("/pick","POST",{});
  await call("/"+room,"PATCH",{dailyGuardEnabled:false});
  await call("/"+full+"/reset-credit","POST",{creditId:"fixture-credit"});
  for(const method of ["device","browser"]){
    const route="/"+method+"-login";
    const [status,v]=await req(route,"POST",{label:method});
    assert.equal(status,200,JSON.stringify(v));
    const id=v.data.id;names.set(id,method);evidence.push(normal(v));
    if(method==="browser"){
      await call(route+"/"+id+"/callback","POST",{callbackUrl:"http://localhost:1455/auth/callback?code=synthetic&state=wrong"});
      await call(route+"/"+id+"/callback","POST",{callbackUrl:"http://localhost:1455/auth/callback?code=synthetic&state=fixture-state"});
    }
    let final;
    for(let n=0;n<100;n++){
      final=(await req(route+"/"+id+"/status"))[1].data;
      if(final.state!=="pending")break;
      await Bun.sleep(100);
    }
    assert.equal(final.state,"done",JSON.stringify(final));
    evidence.push(normal(final));
    await call(route+"/"+id,"DELETE");await call(route+"/"+id+"/status");
  }
  await call("/"+full,"DELETE");await call("/"+room,"DELETE");
  return evidence;
}
const codexTS=await codexLifecycle(clients[0]);
const codexRS=await codexLifecycle(clients[1]);
for(const [i,row] of codexTS.entries()) assert.deepEqual(codexRS[i],row,"Codex lifecycle step "+i);
console.log("PASS Codex API key, device and browser enrollment, scope, rotation, reset and cancel");
let mounted=0;
for(const [family,router] of [["accounts","accountsRoutes"],["codex-accounts","codexAccountsRoutes"]]){
  const reference=await Bun.file("/oracle/src/server/routes/"+family+".ts").text();
  const entries=reference.matchAll(new RegExp(router+'\\.(get|post|patch|delete|put)\\("([^"]+)"',"g"));
  for(const [,verb,suffix] of entries){
    const method=verb.toUpperCase();
    const path="/api/"+family+(suffix==="/"?"":suffix);
    const statuses=await Promise.all(listeners.map(async([port],i)=>{
      const response=await fetch("http://127.0.0.1:"+port+path.replace(":id","unknown"),{
        method,redirect:"manual",headers:{Authorization:"Bearer "+clients[i].password,"Content-Type":"application/json"},
        body:method==="GET"?undefined:JSON.stringify({accountId:1})
      });
      await response.arrayBuffer();
      return response.status;
    }));
    console.log("P10ROUTE",method,path,...statuses);
    assert.equal(statuses[0],statuses[1],method+" "+path);
    assert.notEqual(statuses[1],501);
    mounted++;
  }
}
assert.equal(mounted,40);
for(const [i,client] of clients.entries()){
  const root=mkdtempSync(join(tmpdir(),"account-chat-"));
  assert.equal((await client("/api/projects","POST",{name:"account-test",path:root},true))[0],201);
  for(const provider of ["claude","codex"]){
    const base=provider==="claude"?"/api/accounts":"/api/codex-accounts";
    const labels=provider==="claude"?["alice","bob"]:["room","next"];
    const enrolled=[];
    for(const label of labels){
      const [,v]=await client(base+(provider==="codex"?"/api-key":""),"POST",{apiKey:"fixture-"+label,label},true);
      enrolled.push(v.data.id);
    }
    const route="/api/project/account-test/chat/sessions";
    let session=(await client(route,"POST",{providerId:provider,accountId:enrolled[0]},true))[1].data.id;
    async function turn(content="account identity"){
      const ws=new WebSocket("ws://127.0.0.1:"+listeners[i][0]+"/ws/project/account-test/chat/"+session+"?providerId="+provider+"&token="+encodeURIComponent(client.password));
      try{return await new Promise((resolve,reject)=>{
        let sent=false,answer="";const seen=[];
        const timer=setTimeout(()=>reject(Error("fixture turn timeout "+provider+" "+seen.join(","))),15000);
        ws.onmessage=event=>{
          const f=JSON.parse(event.data);seen.push(f.type);
          if(f.type==="session_migrated")session=f.newSessionId;
          if(f.type==="session_state"&&!sent){sent=true;ws.send(JSON.stringify({type:"message",content,clientMessageId:crypto.randomUUID()}));}
          if(f.type==="text")answer+=f.content;
          if(f.type==="error" || f.type==="done"){clearTimeout(timer); f.type==="done"?resolve(answer):reject(Error("fixture chat error "+JSON.stringify(f)));}
        };
      })}finally{ws.close()}
    }
    assert.equal(await turn(),labels[0],provider+" initial child identity");
    const [switched,result]=await client(route+"/"+session+"/account","PUT",{accountId:enrolled[1]},true);
    assert.equal(switched,200,JSON.stringify(result));
    for(const flag of ["turn-started","turn-release"])rmSync("/scratch/"+flag,{force:true});
    const running=turn("pause-account-turn");
    for(let n=0;n<400&&!existsSync("/scratch/turn-started");n++)await Bun.sleep(25);
    assert(existsSync("/scratch/turn-started"),"second account child accepted the message");
    const records=(await client(base,"GET",undefined,true))[1].data;
    for(const record of (provider==="claude"?records:records.accounts)){
      if(record.id!==enrolled[0])assert.equal((await client(base+"/"+record.id,"PATCH",{status:"disabled"},true))[0],200);
    }
    writeFileSync("/scratch/turn-release","");
    assert.equal(await running,labels[1],provider+" in-flight turn completes under its original account");
    assert.equal(await turn(),labels[i===1?0:1],provider+" child after bound account parked");
    if(provider==="codex"){
      const [,full]=await client(base+"/api-key","POST",{apiKey:"fixture-full",label:"Full"},true);
      enrolled.push(full.data.id);
    }else{
      const oauth=records.find(r=>r.email==="oauth@example.invalid");
      assert.equal((await client(base+"/"+oauth.id,"PATCH",{status:"active"},true))[0],200);
    }
    session=(await client(route,"POST",{providerId:provider},true))[1].data.id;
    assert.equal(await turn(),labels[0],provider+" new chat with one eligible and one exhausted account");
    console.log("PASS chat switch",provider,i);
    for(const id of enrolled)await client(base+"/"+id,"DELETE",undefined,true);
  }
}
await (await import("./account-retry.mjs")).retries(clients,listeners.map(v=>v[0]));
{const guard=await import("./account-daily-guard.mjs");await guard.dailyGuard(clients,listeners.map(v=>v[0]));await guard.dailyGuardEveryTurn(clients,listeners.map(v=>v[0]));await guard.modelListing(clients);}
