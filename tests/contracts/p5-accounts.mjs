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
  return async (path,method,body,login) => {
    const r=await fetch('http://127.0.0.1:'+port+path,{method,headers:{'Content-Type':'application/json',...(login?{Authorization:'Bearer '+token}:{})},body:body===undefined?undefined:JSON.stringify(body)});
    return [r.status,await r.json()];
  };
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
for (const route of ["/api/accounts/import","/api/accounts/export","/api/accounts/test-export","/api/codex-accounts/import"]) {
  assert.equal((await clients[1](route,"POST",{},true))[0],501);
}
console.log("PASS credential management fails explicitly on Rust");
