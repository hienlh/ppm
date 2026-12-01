// Inventory the actual Hono registrations in the pinned reference loaded by run-p1.sh.
import assert from "node:assert/strict";
import { mkdirSync } from "node:fs";
import { Database } from "bun:sqlite";

const endpoints = new Map();
function mounted(prefix, router) {
  for (const route of router.routes) {
    if (route.method === "ALL" && prefix !== "/s") continue; // middleware
    const path = (prefix + "/" + route.path).replaceAll(/\/{2,}/g, "/").replace(/\/$/, "");
    const method = route.method === "ALL" ? "ALL" : route.method;
    endpoints.set(method + " " + path, { path, method });
  }
}
const routes = async name => import("/oracle/src/server/routes/" + name + ".ts");
mounted("/api/db", (await routes("database")).databaseRoutes);
mounted("/api/project/:name/designs", (await routes("designs")).designRoutes);
mounted("/api/design-shares", (await routes("design-share-address")).designShareAddressRoutes);
mounted("/api/design-shots", (await routes("design-shots")).designShotRoutes);
const preview = (await routes("design-preview")).designPreviewRoutes;
mounted("/api/design-preview", preview.api);
mounted("/api/design-preview/content", preview.content);
mounted("/s", (await routes("design-share-guest")).designShareGuestRoutes);
for (const path of ["/api/db-tools-mcp", "/api/design-mcp"]) endpoints.set("ALL " + path, {path, method:"ALL"});

function client(port, home, file, sql) {
  assert(home.startsWith("/scratch/"));
  const store = new Database(home + "/" + file, {readonly:true});
  const {token} = store.query(sql).get();
  store.close();
  return async (method, path, body) => {
    const r = await fetch("http://127.0.0.1:" + port + path, {method, headers: {"content-type":"application/json", Authorization:"Bearer " + token}, body: JSON.stringify(body), redirect:"manual"});
    await r.arrayBuffer();
    return r.status;
  };
}
const clients = [
  client(process.env.PPM_TS_PORT,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"),
  client(process.env.PPM_RS_PORT,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"),
];
for (const [i, request] of clients.entries()) {
  const path = "/scratch/coverage-project-" + i;
  mkdirSync(path + "/designs/sample", {recursive:true});
  assert.equal(await request("POST","/api/projects",{name:"coverage",path}),201);
}
const differences = [];
for (const {path,method} of [...endpoints.values()].sort((a,b)=>a.path.localeCompare(b.path) || a.method.localeCompare(b.method))) {
  const concrete = path.replace(":name","coverage").replace(":slug","sample").replace(/:\w+/g,"900001").replace("*","asset.txt");
  const verb = method === "ALL" ? (path.startsWith("/s") ? "GET" : "POST") : method;
  const body = ["GET","HEAD","DELETE"].includes(verb) ? undefined : {};
  const [ts,rs] = await Promise.all(clients.map(request=>request(verb,concrete,body)));
  console.log("P9ROUTE",JSON.stringify({path,method,ts,rs}));
  if (rs === 501 || rs !== ts) differences.push({method,path,ts,rs});
}
assert.deepEqual(differences, [], "P9 route probe differences");
