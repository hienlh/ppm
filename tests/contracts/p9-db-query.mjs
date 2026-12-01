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
    if(body.ok && endpoint!=="changeset/preview"){assert(Number.isFinite(body.data.executionTimeMs));delete body.data.executionTimeMs;}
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

for(const sql of [
  "CREATE TABLE notes (id INTEGER PRIMARY KEY, item INTEGER REFERENCES items)",
  "CREATE TABLE details (id INTEGER PRIMARY KEY, note INTEGER REFERENCES notes)",
  "INSERT INTO notes VALUES(20,1)",
  "INSERT INTO details VALUES(30,20)",
]){
  for(const run of clients) assert.equal((await run(sql))[0],200);
}
const deletion={table:"items",deletes:[{key:{id:1}}],cascade:[{table:"notes"},{table:"details"}]};
for(const endpoint of ["changeset/preview","changeset/apply"]){
  const [ts,rs]=await Promise.all(clients.map(run=>run(deletion,endpoint)));
  assert.equal(ts[0],200);
  assert.deepEqual(rs,ts);
  if(endpoint==="changeset/preview"){
    assert.deepEqual(rs[1].data.references.map(r=>r.table),["details","notes"]);
    for(const run of clients)assert.deepEqual((await run("SELECT count(*) AS n FROM details"))[1].data.rows,[[1]]);
  } else assert.equal(rs[1].data.cascaded,2);
  console.log("PASS multi-level cascade",endpoint);
}
const logs=listeners.map(([port,home])=>{
  const db=new Database(home+"/query-audit.db",{readonly:true});
  const entries=db.query("SELECT source,actor,operation,status,error,row_count,sql,connection_name FROM query_log ORDER BY id").all();
  db.close();
  for(const row of entries) assert.equal(row.connection_name,"/tmp/query-"+port+".db");
  return entries.map(({connection_name,...entry})=>entry);
});
assert.deepEqual(logs[1],logs[0]);
assert(logs[1].some(r=>r.source==="grid"&&r.status==="error"));
console.log("PASS query and edit audit trail");
for(const [port,home,file,lookup] of listeners){
  const db=new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(lookup).get();
  db.close();
  const url=new URL("http://127.0.0.1:"+port+"/api/db/connections/file/history");
  url.search=new URLSearchParams({path:"/tmp/query-"+port+".db",search:"SELECT label",offset:"0"});
  const response=await fetch(url,{headers:{Authorization:"Bearer "+token}});
  assert.equal(response.status,200);
  const {data}=await response.json();
  assert.deepEqual([data.retentionDays,data.maxSizeMb],[30,500]);
  assert.deepEqual(data.items.map(item=>[item.sql,item.status,item.rowCount,item.byAgent]),[["SELECT label FROM items WHERE id=1","ok",1,true]]);
}
console.log("PASS file-scoped query history");

const savedResults=await Promise.all(listeners.map(async ([port,home,file,lookup])=>{
  const db=new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(lookup).get();db.close();
  const headers={Authorization:"Bearer "+token,"content-type":"application/json"};
  const base="http://127.0.0.1:"+port+"/api/db/connections";
  const path="/tmp/query-"+port+".db";
  const config={type:"sqlite",name:"scratch",connectionConfig:{path},readonly:false,aiAccess:true};
  const create=()=>fetch(base,{method:"POST",headers,body:JSON.stringify(config)});
  const first=await create();
  const added=await first.json();
  assert.equal(first.status,201,JSON.stringify(added));
  const saved=added.data;
  const fetched=await fetch(base+"/"+saved.id,{headers}).then(r=>r.json());
  assert.deepEqual(fetched.data,saved);
  const rows=await fetch(base,{headers}).then(r=>r.json());
  assert.deepEqual(rows.data,[saved]);
  const duplicate=await create();
  assert.equal(duplicate.status,409);
  const toggled=await fetch(base+"/"+saved.id,{headers,method:"PUT",body:JSON.stringify({aiAccess:false,groupName:"reports",name:"renamed"})});
  const edited=await toggled.json();
  assert.equal(toggled.status,200,JSON.stringify(edited));
  assert.equal(edited.data.ai_access,0);
  assert.equal(edited.data.group_name,"reports");
  const editable=await fetch(base+"/"+saved.id+"/config",{headers}).then(r=>r.json());
  assert.deepEqual(editable.data,{type:"sqlite",path});
  const audit = new Database(home+"/query-audit.db");
  audit.query("INSERT INTO query_log(connection_id,connection_name,db_type,source,actor,operation,sql,status,row_count,duration_ms) VALUES(?,?,?,?,?,?,?,?,?,?)").run(saved.id,"scratch","sqlite","ai","agent","select","SELECT 42","ok",1,2);
  audit.close();
  const history = await fetch(base+"/"+saved.id+"/history?search=42",{headers}).then(r=>r.json());
  assert.deepEqual(history.data.items.map(r=>[r.sql,r.byAgent,r.durationMs]),[["SELECT 42",true,2]]);
  const settingsUrl = new URL("/api/settings/query-audit", base);
  const settings = async (method, body) => {
    const response = await fetch(settingsUrl, {method,headers,body:JSON.stringify(body)});
    return [response.status,await response.json()];
  };
  const [initialStatus,initial] = await settings("GET");
  assert.equal(initialStatus,200);
  assert.equal(initial.data.retention_days,30);
  assert.equal(initial.data.max_size_mb,500);
  assert(initial.data.entry_count > 0 && initial.data.size_bytes > 0);
  for(const [key,value,min] of [["retention_days",0,1],["max_size_mb",9,10]]) {
    assert.deepEqual(await settings("PUT",{[key]:value}),[400,{ok:false,error:key+" must be a whole number of at least "+min}]);
  }
  const [,updated] = await settings("PUT",{retention_days:7,max_size_mb:20});
  assert.equal(updated.data.entry_count,initial.data.entry_count);
  const configured = await fetch(base+"/"+saved.id+"/history",{headers}).then(r=>r.json());
  assert.equal(configured.data.retentionDays,7);
  assert.equal(configured.data.maxSizeMb,20);
  const cleared = await fetch(settingsUrl+"/logs",{method:"DELETE",headers}).then(r=>r.json());
  assert.equal(cleared.data.deleted,initial.data.entry_count);
  assert.equal((await settings("GET"))[1].data.entry_count,0);
  const transfer = async (route,body) =>
    (await fetch(base+route,{method:"POST",headers,body:JSON.stringify(body)})).json();
  const original = JSON.stringify({path,extra:{format:"fixture",nested:[null,3]},type:"sqlite"});
  const imported = await transfer("/import",{connections:[{type:"sqlite",name:"Round trip",connection_config:original}]});
  assert.equal(imported.data.imported,1);
  const importedId = imported.data.connections[0].id;
  const copy = await transfer("/"+importedId+"/duplicate",{});
  const getConfigs = async () => (await transfer("/export",{ppmPassword:token})).data.connections
    .filter(c=>c.name.startsWith("Round trip")).map(c=>c.connection_config);
  assert.deepEqual(await getConfigs(),[original,original]);
  await fetch(base+"/"+copy.data.id,{method:"PUT",headers,body:JSON.stringify({connectionConfig:{type:"sqlite",path}})});
  assert.deepEqual(await getConfigs(),[original,JSON.stringify({type:"sqlite",path})]);
  const removed=await fetch(base+"/"+saved.id,{headers,method:"DELETE"}).then(r=>r.json());
  assert.deepEqual(removed,{ok:true,data:{deleted:true}});
  assert.equal((await fetch(base+"/"+saved.id,{headers})).status,404);
  assert.equal(saved.server,path);
  assert.equal(saved.ai_access,1);
  assert.equal(saved.readonly,0);
  for(const key of ["created_at","updated_at"]){assert.equal(typeof saved[key],"string");delete saved[key];}
  delete saved.server;
  return [saved,await duplicate.json()];
}));
assert.deepEqual(...savedResults);
console.log("PASS saved SQLite create, AI access, listing, lookup and removal");
