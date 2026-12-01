import assert from "node:assert/strict";
import {Database} from "bun:sqlite";

const transcripts=[];
for (const [port,home,file,lookup] of [
  [process.env.PPM_TS_PORT,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  [process.env.PPM_RS_PORT,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
]) {
  assert(home.startsWith("/scratch/"));
  const db=new Database(home+"/"+file,{readonly:true});
  const headers={Authorization:"Bearer "+db.query(lookup).get().token};
  db.close();
  const url="http://127.0.0.1:"+port+"/api/db/impexp/uploads";
  const steps=[];
  const bytes=Buffer.from("id,name\n1,雪\n");
  for(const name of ["", "a".repeat(256), "a\tb", "empty.csv", "../input.csv"]) {
    const response=await fetch(url+"?"+new URLSearchParams({name}),{method:"PUT",headers,body:name==="empty.csv" ? "" : bytes});
    const payload=await response.json();
    if(name!=="../input.csv") {assert.equal(response.status,400);steps.push(payload);continue;}
    assert.equal(response.status,200);
    const {id,...rest}=payload.data;
    assert.match(id,/^[A-Za-z0-9_-]{22}$/);
    assert.deepEqual(rest,{name,size:bytes.length});
    steps.push(rest);
    for(let i=0;i<2;i++){
      const removed=await fetch(url+"/"+id,{method:"DELETE",headers});
      assert.equal(removed.status,200);
      steps.push(await removed.json());
    }
  }
  transcripts.push(steps);
}
assert.deepEqual(...transcripts);
console.log("PASS upload metadata, invalid names, empty upload and repeated removal");
