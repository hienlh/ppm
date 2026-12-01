import assert from "node:assert/strict";
import { Database } from "bun:sqlite";

const clients = [
  [process.env.PPM_TS_PORT, process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  [process.env.PPM_RS_PORT, process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
].map(([port,home,file,query])=>{
  assert(home.startsWith("/scratch/"));
  const db = new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(query).get();
  db.close();
  return async (route, bytes=false) => {
    const result=await fetch("http://127.0.0.1:"+port+"/api/db/connections/file/"+route,{headers:{Authorization:"Bearer "+token}});
    return [result.status,bytes ? [result.headers.get("content-type"),result.headers.get("content-disposition"),Buffer.from(await result.arrayBuffer()).toString("hex")] : await result.json()];
  };
});
const file="/tmp/library.sqlite";
const db=new Database(file,{create:true});
db.exec("CREATE TABLE items(code TEXT, copies INTEGER, price REAL, tag BLOB); INSERT INTO items VALUES ('A',3,1.5,x'003f02030405060708090a0b'),('B',2,1.25,NULL); CREATE TABLE empty(label TEXT)");
db.exec("CREATE TABLE loans(id INTEGER PRIMARY KEY, item TEXT NOT NULL REFERENCES items(code), label TEXT DEFAULT 'open')");
db.close();
for (const [route,status] of [
  ["tables?path="+file,200],
  ["schema?path="+file+"&table=items",200],
  ["schema?path="+file+"&table=loans",200],
  ["data?path="+file+"&table=items",200],
  ["data?path="+file+"&table=items&orderBy=copies&orderDir=DESC&page=2&limit=1",200],
  ["data?path="+file+"&table=empty",200],
  ["tables?path="+file+"&database=other",400],
]) {
  const reference=await clients[0](route);
  const rust=await clients[1](route);
  assert.equal(reference[0],status,route+" "+JSON.stringify(reference[1]));
  assert.deepEqual(rust,reference,route);
  console.log("PASS",route);
}
for(const table of ["items","empty"]) {
  for(const format of ["csv","json"]) {
    const route="export?path="+file+"&table="+table+"&format="+format;
    const [reference,rust]=await Promise.all(clients.map(read=>read(route,true)));
    assert.equal(reference[0],200);
    assert.deepEqual(rust,reference,route);
    console.log("PASS",route);
  }
}
const unusual=new Database(file);
unusual.exec('CREATE TABLE "book""marks" (page INTEGER)');
unusual.close();
const [reference,rust]=await Promise.all(clients.map(read=>read("tables?path="+file)));
assert.equal(reference[0],500);
assert.equal(rust[0],200);
assert.deepEqual(rust[1].data.find(t=>t.name==='book"marks'),{name:'book"marks',schema:"main",rowCount:0});
console.log("PASS quoted table name deviation");

const large=new Database(file);
large.exec("CREATE TABLE numbers(n INTEGER); WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<10001) INSERT INTO numbers SELECT n FROM seq");
large.close();
const [uncapped,capped]=await Promise.all(clients.map(read=>read("export?path="+file+"&table=numbers&limit=-1",true)));
assert.equal(uncapped[0],200);
assert.equal(capped[0],200);
const lines = result => Buffer.from(result[1][2],"hex").toString().split("\n");
assert.equal(lines(uncapped).length,10002);
assert.deepEqual(lines(capped),lines(uncapped).slice(0,10001));
console.log("PASS negative export limit capped at 10000 rows");
