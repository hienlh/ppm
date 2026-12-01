// Paired fixture: /api/tab-tools-mcp as a caller without a chat's capability token sees it, for every method, and the global
// preflight/CORS answers. A valid token is minted only by a chat turn that is given the ppm-tabs server, which ppm-rs does not do
// (docs/deviations.md), so that half is not paired here.
import { call, check, finish } from "/contracts/basic-lib.mjs";

const canon = (v) => (Array.isArray(v) ? v.map(canon) : v && typeof v === "object" ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, canon(v[k])])) : v);
const same = (label, a, b) => check(label, JSON.stringify(canon(a)) === JSON.stringify(canon(b)), { ts: canon(a), rs: canon(b) });
const view = (r) => ({ s: r.status, t: r.type, b: r.body, acao: r.headers["access-control-allow-origin"], acam: r.headers["access-control-allow-methods"], acah: r.headers["access-control-allow-headers"], vary: r.headers.vary, allow: r.headers.allow });
const ask = async (label, method, path, body, opts = {}) => {
  const [a, b] = [await call("ts", path, method, body, opts), await call("rs", path, method, body, opts)];
  same(`${label} -> ${a.status}`, view(a), view(b));
};

const P = "/api/tab-tools-mcp";
const rpc = { jsonrpc: "2.0", id: 1, method: "tools/list" };
for (const method of ["GET", "HEAD", "OPTIONS", "PATCH", "POST", "PUT", "DELETE"]) {
  const body = ["POST", "PUT", "PATCH"].includes(method) ? rpc : undefined;
  await ask(method + " with no login", method, P, body, { login: false });
  await ask(method + " with PPM's own login", method, P, body, { login: true });
  await ask(method + " with a token nobody holds", method, P, body, { login: false, headers: { Authorization: "Bearer not-a-chat-token" } });
  await ask(method + " from a browser", method, P, body, { login: false, headers: { Origin: "http://localhost:5173" } });
}
for (const authorization of ["bearer lower", "Bearer", "Bearer  two  words", "Basic abc", "Bearer a b"]) await ask("POST with Authorization " + JSON.stringify(authorization), "POST", P, rpc, { login: false, headers: { Authorization: authorization } });
await ask("POST with a body that is not JSON", "POST", P, { raw: "{nope", type: "application/json" }, { login: false });
await ask("POST with an empty Origin", "POST", P, rpc, { login: false, headers: { Origin: "" } });
// the preflight is answered before anything else, so it names what the caller asked for
await ask("a preflight asking for headers", "OPTIONS", P, undefined, { login: false, headers: { Origin: "http://x", "Access-Control-Request-Method": "POST", "Access-Control-Request-Headers": "content-type , Authorization,x-ppm-request" } });
await ask("a preflight on another route", "OPTIONS", "/api/projects", undefined, { login: false, headers: { Origin: "http://x", "Access-Control-Request-Headers": "authorization" } });
await ask("a preflight on a route nobody has", "OPTIONS", "/api/nothing-here", undefined, { login: false });
{
  // the instance id differs between the servers: only the headers are compared
  const [a, b] = [await call("ts", "/api/health", "GET", undefined, { login: false }), await call("rs", "/api/health", "GET", undefined, { login: false })];
  same("a plain request on another route: headers", { ...view(a), b: a.body.ok }, { ...view(b), b: b.body.ok });
}
await ask("a refused request on another route", "GET", "/api/projects", undefined, { login: false });
await ask("a path under the endpoint", "GET", P + "/x", undefined, { login: false });
// (a path nobody mounts answers 404 in the reference and 501 here, for every route: the global deviation)
finish("basic-tab-tools");
