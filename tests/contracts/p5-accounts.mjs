// Run inside the disposable two-listener namespace with independent, empty data homes.
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { mkdtempSync } from "node:fs";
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
async function compare(path,method='GET',body,login=true,normalize=v=>v) {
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
    if(value && typeof value==="object") return Object.fromEntries(Object.entries(value).map(([key,v]) => [key,key==="createdAt" && Number.isInteger(v) ? "timestamp" : normal(v)]));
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
    assert.equal(result.data.imported,provider==="accounts"?1:0);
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
}
console.log("PASS Claude OAuth PKCE, retry, single use, enrollment and refresh");
async function codexLifecycle(client) {
  const req=(path,method="GET",body)=>client("/api/codex-accounts"+path,method,body,true);
  const evidence=[];
  const names=new Map();
  function normal(v){
    if(Array.isArray(v))return v.map(normal);
    if(v && typeof v==="object") return Object.fromEntries(Object.entries(v).map(([k,x])=>[names.get(k)??k,k==="home"?"HOME/"+x.split("/").map(p=>names.get(p)??p).at(-1):k==="addedAt"?"timestamp":normal(x)]));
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
