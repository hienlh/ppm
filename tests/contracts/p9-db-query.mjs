import assert from "node:assert/strict";
import {Database} from "bun:sqlite";

const listeners=[
  [process.env.PPM_TS_PORT,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  [process.env.PPM_RS_PORT,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
];
const clients=listeners.map(([port,home,file,lookup])=>{
  assert(home.startsWith("/scratch/"));
  const store=new Database(home+"/"+file,{readonly:true});
  const {token}=store.query(lookup).get();
  store.close();
  const path="/tmp/query-"+port+".db";
  const data=new Database(path,{create:true});
  data.exec("CREATE TABLE items(id INTEGER PRIMARY KEY, label TEXT NOT NULL UNIQUE, b BLOB)");
  data.close();
  return async(payload,endpoint="query")=>{
    const r=await fetch("http://127.0.0.1:"+port+"/api/db/connections/file/"+endpoint+"?path="+path,{method:"POST",headers:{Authorization:"Bearer "+token,"content-type":"application/json"},body:JSON.stringify(endpoint==="query"?{sql:payload}:payload)});
    const body=await r.json();
    if(body.ok){assert(Number.isFinite(body.data.executionTimeMs));delete body.data.executionTimeMs;}
    return [r.status,body];
  };
});
for (const [sql,status] of [
  ["INSERT INTO items VALUES(1,'One',x'ff00')",200],
  ["SELECT id,label,b FROM items",200],
  ["SELECT 9223372036854775807 AS big, NULL AS missing, 2.25 AS price",200],
  ["UPDATE items SET label='Two' WHERE id=1",200],
  ["SELECT label FROM items WHERE id=1",200],
  ["SELECT id FROM items WHERE id=20",200],
  ["WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<1001) SELECT n FROM seq",200],
  ["",400],
]) {
  const [ts,rs]=await Promise.all(clients.map(run=>run(sql)));
  assert.equal(ts[0],status);
  assert.deepEqual(rs,ts,sql);
  console.log("PASS",sql);
}

for (const [change,status] of [
  [{inserts:[{id:2,label:"Second"}],updates:[{key:{id:1},set:{label:"First"}}]},200],
  [{inserts:[{id:3,label:"Third"},{id:4,label:"Second"}]},400],
  [{inserts:[{id:5,label:"Fifth"}],updates:[{key:{id:1},original:{label:"stale"},set:{label:"replacement"}}]},409],
  [{deletes:[{key:{id:2}},{key:{id:2}}]},200],
]) {
  const [ts,rs]=await Promise.all(clients.map(run=>run({table:"items",...change},"changeset/apply")));
  assert.equal(ts[0],status);
  assert.deepEqual(rs,ts);
  console.log("PASS changeset",status);
}
const [ts,rs]=await Promise.all(clients.map(run=>run("SELECT id,label FROM items ORDER BY id")));
assert.deepEqual(rs,ts);
assert.deepEqual(rs[1].data.rows,[[1,"First"]]);
console.log("PASS verified rows after two rolled-back changesets");
