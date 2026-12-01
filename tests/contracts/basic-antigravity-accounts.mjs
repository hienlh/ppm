import {Database} from "bun:sqlite";
import {compare,call,finish,HOMES} from "/contracts/basic-lib.mjs";
import assert from "node:assert/strict";
const root="/api/antigravity-accounts";
await compare("empty account table",root,"GET");
for(const side of ["ts","rs"]){
  const db=new Database(HOMES[side]+(side==="ts"?"/ppm.db":"/ppm-rs.db"));
  db.query("INSERT INTO antigravity_accounts(id,label,email,home,added_at) VALUES (?,?,?,?,?)")
    .run("fixture-account","Fixture","fixture@example.invalid","","2026-01-01");
  db.close();
}
await compare("list stored account",root,"GET");
await compare("usage from the fixture CLI",root+"/usage","GET",undefined,{
  expectStatus:200,
  normalize(response){
    const usage=response.body.data["fixture-account"];
    if(new Date(usage.lastFetchedAt).toISOString()!==usage.lastFetchedAt || usage.sevenDay!==0.25 || usage.fiveHour!==0.5)
      throw new Error("Unexpected fixture usage or timestamp");
    usage.lastFetchedAt="TIMESTAMP";
    return response;
  }
});
await compare("pick the fixture account",root+"/pick","POST",{});
for(const strategy of ["invalid","fill-first","round-robin","lowest-usage"]){
  await compare("set "+strategy,root+"/strategy","PUT",{strategy});
  await compare("read persisted strategy",root,"GET");
}
for(const status of ["invalid","disabled","active"]){
  await compare("account status "+status,root+"/fixture-account","PATCH",{status});
}
await compare("missing account",root+"/missing","PATCH",{status:"active"});
await compare("remove account",root+"/fixture-account","DELETE");
await compare("list after removal",root,"GET");
for(const side of ["ts","rs"]){
  const start=await call(side,root+"/login","POST",{label:"Login fixture"});
  assert.equal(start.status,200);
  assert.equal(start.body.data.authUrl,"https://accounts.google.com/o/oauth2/auth?state=fixture");
  const path=root+"/login/"+start.body.data.id;
  assert.deepEqual((await call(side,path+"/status")).body.data,{state:"pending"});
  const denied=await call(side,path+"/callback","POST",{code:"fixture-invalid"});
  assert.equal(denied.status,400);
  assert.equal(denied.body.error,"fixture rejected the code");
  const retry=await call(side,root+"/login","POST",{label:"Login fixture"});
  const retryId=retry.body.data.id;
  const done=await call(side,root+"/login/"+retryId+"/callback","POST",{code:"fixture-code"});
  assert.equal(done.status,200,JSON.stringify(done.body));
  assert.equal(done.body.data.state,"done");
  assert.equal(done.body.data.account.id,retryId);
  assert.equal(done.body.data.account.label,"Login fixture");
}
finish("basic-antigravity-accounts");
