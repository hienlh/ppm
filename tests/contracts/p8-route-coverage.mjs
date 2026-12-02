// Paired P8 route sweep: enumerates every P8 HTTP method/route pair from the pinned TS Hono router
// (expanding the three MCP ALL mounts across all seven HTTP methods) plus the group WebSocket, and
// probes both the Rust listener and the pinned TypeScript listener.
// Rejections such as 400, 401 and 404 verify routing parity only; valid requests and state changes
// are paired by each family's dedicated contract suite (documented in docs/p8-route-coverage.md).
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";

const RS_PORT = Number(process.env.PPM_RS_PORT || 8303);
const TS_PORT = Number(process.env.PPM_TS_PORT || process.env.PPM_REF_PORT || 8305);

assert.equal(process.env.PPM_RS_HOME, "/scratch/rust");
assert.equal(process.env.PPM_HOME, "/scratch/reference");

function readToken(path, sql) {
  const db = new Database(path, { readonly: true });
  try {
    return db.query(sql).get().token;
  } finally {
    db.close();
  }
}

const tokens = {
  rs: readToken("/scratch/rust/ppm-rs.db", "SELECT token FROM auth"),
  ts: readToken("/scratch/reference/ppm.db", "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"),
};

const routes = await Bun.file("/scratch/route-inventory.json").json();
const family = /^\/api\/(?:tasks|org|journal|memory|schedules|teams|group-chat|sessions-collab|sessions-mcp|specs-mcp|assistant|assistant-mcp|card-files|ai-resources|notifications|settings\/(?:telegram|clawbot)|project\/:[^/]+\/specs)(?:\/|$)/;
const probes = new Set();
for (const { method, path } of routes) {
  if (!family.test(path)) continue;
  // Hono ALL on a wildcard is middleware. The three MCP endpoints mount ALL on exact paths.
  if (method === "ALL" && !path.endsWith("-mcp")) continue;
  for (const verb of method === "ALL" ? ["GET", "POST", "DELETE", "PUT", "PATCH", "OPTIONS", "HEAD"] : [method]) {
    probes.add(path + " " + verb);
  }
}
assert.equal(probes.size, 193, "expected 193 P8 HTTP method/route pairs, got " + probes.size);

async function probe(port, token, method, path, url) {
  const sendJsonBody = ["POST", "PUT", "PATCH"].includes(method) || (method === "DELETE" && path === "/api/ai-resources");
  const response = await fetch("http://127.0.0.1:" + port + url, {
    method,
    headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
    body: sendJsonBody ? "{}" : undefined,
    redirect: "manual",
    signal: AbortSignal.timeout(10000),
  });
  const ct = response.headers.get("content-type") ?? "";
  await response.body?.cancel();
  return { status: response.status, ct };
}

let gaps = 0;
let mismatches = 0;
let statusDiffs = 0;
for (const key of [...probes].sort()) {
  const [path, method] = key.split(" ");
  const url = path.replace(/:([\w]+)(?:\{[^}]+\})?/g, (_, name) => (/project/i.test(name) ? "coverage-project" : "9371"));
  const [rs, ts] = await Promise.all([
    probe(RS_PORT, tokens.rs, method, path, url),
    probe(TS_PORT, tokens.ts, method, path, url),
  ]);
  console.log("| `" + path + "` | " + method + " | " + rs.status + " | " + ts.status + " | p8-route-coverage |");
  if (rs.status === 501) gaps++;
  if (!path.endsWith("-mcp") && (rs.status === 405 || rs.ct.includes("text/html"))) {
    mismatches++;
    console.log("Review " + key + " (rs=" + rs.status + " " + rs.ct + ", ts=" + ts.status + " " + ts.ct + ")");
  }
  if (rs.status !== ts.status) {
    statusDiffs++;
    console.log("StatusDiff " + key + " (rs=" + rs.status + ", ts=" + ts.status + ")");
  }
}
console.log("Probed " + probes.size + " HTTP method/route pairs. " + gaps + " returned 501. Status diffs: " + statusDiffs + ".");

for (const [label, port, token] of [["ts", TS_PORT, tokens.ts], ["rs", RS_PORT, tokens.rs]]) {
  await new Promise((resolve, reject) => {
    const socket = new WebSocket("ws://127.0.0.1:" + port + "/ws/project/coverage-project/group/9371?token=" + encodeURIComponent(token));
    const timeout = setTimeout(() => { socket.terminate(); reject(new Error("Group WebSocket upgrade timed out on " + label)); }, 5000);
    socket.onopen = () => { clearTimeout(timeout); socket.close(); resolve(); };
    socket.onerror = () => { clearTimeout(timeout); reject(new Error("Group WebSocket upgrade failed on " + label)); };
  });
}
console.log("| `/ws/project/:projectName/group/:groupId` | GET (WebSocket) | 101 | 101 | p8-route-coverage |");
console.log("Unexpected method or HTML responses: " + mismatches);
if (gaps || mismatches || statusDiffs) process.exitCode = 1;
