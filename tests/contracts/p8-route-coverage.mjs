import assert from "node:assert/strict";
import { Database } from "bun:sqlite";

assert.equal(process.env.PPM_RS_HOME, "/scratch/rust");
const db = new Database("/scratch/rust/ppm-rs.db", { readonly: true });
const { token } = db.query("SELECT token FROM auth").get();
db.close();
const routes = await Bun.file("/scratch/route-inventory.json").json();
const family = /^\/api\/(?:tasks|org|journal|memory|schedules|teams|group-chat|sessions-collab|sessions-mcp|specs-mcp|assistant|assistant-mcp|card-files|ai-resources|notifications|settings\/(?:telegram|clawbot)|project\/:[^/]+\/specs)(?:\/|$)/;
const probes = new Set();
for (const {method, path} of routes) {
  if (!family.test(path)) continue;
  // Hono ALL on a wildcard is middleware. The three MCP endpoints mount ALL on exact paths.
  if (method === "ALL" && !path.endsWith("-mcp")) continue;
  for (const verb of method === "ALL" ? ["GET","POST","DELETE","PUT","PATCH","OPTIONS","HEAD"] : [method]) {
    probes.add(path + " " + verb);
  }
}
assert.ok(probes.size > 100);
let gaps = 0;
let mismatches = 0;
for (const key of [...probes].sort()) {
  const [path, method] = key.split(" ");
  const url = path.replace(/:([\w]+)(?:\{[^}]+\})?/g, (_, name) => /project/i.test(name) ? "coverage-project" : "9371");
  const response = await fetch("http://127.0.0.1:8303" + url, {
    method, headers: {Authorization:"Bearer " + token, "Content-Type":"application/json"},
    body: ["POST","PUT","PATCH"].includes(method) ? "{}" : undefined,
    redirect:"manual", signal:AbortSignal.timeout(10000)
  });
  await response.body?.cancel();
  console.log("| `" + path + "` | " + method + " | " + response.status + " | p8-route-coverage |");
  if (response.status === 501) gaps++;
  if (!path.endsWith("-mcp") && (response.status === 405 || response.headers.get("content-type")?.includes("text/html"))) { mismatches++; console.log("Review " + key + " (" + response.status + " " + response.headers.get("content-type") + ")"); }
}
console.log("Probed " + probes.size + " HTTP method/route pairs. " + gaps + " returned 501.");
await new Promise((resolve, reject) => {
  const socket = new WebSocket("ws://127.0.0.1:8303/ws/project/coverage-project/group/9371?token="+encodeURIComponent(token));
  const timeout = setTimeout(() => { socket.terminate(); reject(new Error("Group WebSocket upgrade timed out")); }, 5000);
  socket.onopen = () => { clearTimeout(timeout); socket.close(); resolve(); };
  socket.onerror = () => { clearTimeout(timeout); reject(new Error("Group WebSocket upgrade failed")); };
});
console.log("| `/ws/project/:projectName/group/:groupId` | GET (WebSocket) | 101 | p8-route-coverage |");
console.log("Unexpected method or HTML responses: " + mismatches);
if (gaps || mismatches) process.exitCode = 1;
