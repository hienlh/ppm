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
  return async(sql)=>{
    const r=await fetch("http://127.0.0.1:"+port+"/api/db/connections/file/query?path="+path,{method:"POST",headers:{Authorization:"Bearer "+token,"content-type":"application/json"},body:JSON.stringify({sql})});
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
