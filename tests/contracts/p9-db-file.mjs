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
  return async (route) => {
    const result=await fetch("http://127.0.0.1:"+port+"/api/db/connections/file/"+route,{headers:{Authorization:"Bearer "+token}});
    return [result.status,await result.json()];
  };
});
const file="/tmp/library.sqlite";
const db=new Database(file,{create:true});
db.exec("CREATE TABLE items(code TEXT, copies INTEGER, price REAL, tag BLOB); INSERT INTO items VALUES ('A',3,1.5,x'003f'),('B',2,1.25,NULL); CREATE TABLE empty(label TEXT)");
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
  const [reference,rust]=await Promise.all(clients.map(read=>read(route)));
  assert.equal(reference[0],status,route);
  assert.deepEqual(rust,reference,route);
  console.log("PASS",route);
}
const unusual=new Database(file);
unusual.exec('CREATE TABLE "book""marks" (page INTEGER)');
unusual.close();
const [reference,rust]=await Promise.all(clients.map(read=>read("tables?path="+file)));
assert.equal(reference[0],500);
assert.equal(rust[0],200);
assert.deepEqual(rust[1].data.find(t=>t.name==='book"marks'),{name:'book"marks',schema:"main",rowCount:0});
console.log("PASS quoted table name deviation");
