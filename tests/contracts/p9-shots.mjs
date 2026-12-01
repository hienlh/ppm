import assert from "node:assert/strict";
import { mkdirSync, writeFileSync } from "node:fs";
import { Database } from "bun:sqlite";

const pairs = [
  [process.env.PPM_TS_PORT, process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  [process.env.PPM_RS_PORT, process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
];
const id = "0123456789abcdef".repeat(2);
const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/bCkAAAAASUVORK5CYII=", "base64");
const clients = pairs.map(([port, home, file, sql]) => {
  assert(home.startsWith("/scratch/"));
  const db = new Database(home + "/" + file, {readonly:true});
  const {token} = db.query(sql).get();
  db.close();
  const dir = home + "/design-shots";
  mkdirSync(dir, {recursive:true});
  return {dir, async get(name, auth) {
    const r = await fetch("http://127.0.0.1:" + port + "/api/design-shots/" + name, {headers:auth ? {Authorization:"Bearer "+token} : {}});
    const headers = ["content-type","cache-control","x-content-type-options","referrer-policy","content-security-policy"].map(h=>r.headers.get(h));
    return {status:r.status, headers, bytes:headers[0] === "application/json" ? await r.json() : Buffer.from(await r.arrayBuffer())};
  }};
});
async function check(label, status, name=id+".png", auth=true) {
  const [ts, rs] = await Promise.all(clients.map(c => c.get(name, auth)));
  assert.equal(ts.status, status, label);
  assert.deepEqual(rs, ts, label);
  if (status===200) assert.deepEqual(ts.bytes,png);
  console.log("PASS",label);
}
await check("missing metadata",404);
await check("invalid shot name",404,"invalid.png");
for (const {dir} of clients) writeFileSync(dir+"/"+id+".json",JSON.stringify({id,createdAt:new Date().toISOString()}));
await check("missing image",404);
for (const {dir} of clients) writeFileSync(dir+"/"+id+".png",png);
await check("authenticated PNG bytes and headers",200);
await check("unauthenticated",401,id+".png",false);
for (const {dir} of clients) writeFileSync(dir+"/"+id+".json",JSON.stringify({id,createdAt:"2020-01-01T00:00:00Z"}));
await check("expired shot",404);
