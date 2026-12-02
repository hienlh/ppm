// Route parity fixes (ppm/12): every case runs against the Rust listener and the pinned TypeScript
// reference and the two answers must be identical (status, content type, body; close code and reason
// for sockets). Run inside the namespace of run-p1.sh: `tests/contracts/run-p1.sh p8-route-parity`.
import { Database } from "bun:sqlite";
import { mkdirSync } from "node:fs";
import { join } from "node:path";

const RUST = Number(process.env.PPM_RS_PORT), TS = Number(process.env.PPM_REF_PORT);
const rustHome = process.env.PPM_RS_HOME, tsHome = process.env.PPM_HOME;
for (const h of [rustHome, tsHome]) if (!h?.startsWith("/scratch/")) throw new Error("run in the scratch namespace");
const PROJECT = "parity-project";

const tokenOf = {
  rust: () => { const db = new Database(join(rustHome, "ppm-rs.db"), { readonly: true }); const r = db.query("SELECT token FROM auth").get(); db.close(); return r.token; },
  ts: () => { const db = new Database(join(tsHome, "ppm.db"), { readonly: true }); const r = db.query("SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'").get(); db.close(); return r.token; },
};
const tokens = { rust: tokenOf.rust(), ts: tokenOf.ts() };
const port = { rust: RUST, ts: TS };
const base = (who) => "http://127.0.0.1:" + port[who];

async function http(who, method, path, { body, json, auth = true } = {}) {
  const headers = {};
  if (auth) headers.Authorization = "Bearer " + tokens[who];
  let payload = body;
  if (json !== undefined) { headers["Content-Type"] = "application/json"; payload = JSON.stringify(json); }
  else if (body !== undefined && body.type) { headers["Content-Type"] = body.type; payload = body.text; }
  // A server that answers without reading a big body leaves its bytes on the connection: never reuse it.
  const huge = typeof payload === "string" && payload.length > 1024 * 1024;
  if (huge) headers.Connection = "close";
  const r = await fetch(base(who) + path, { method, headers, body: payload, keepalive: !huge, redirect: "manual", signal: AbortSignal.timeout(10000) });
  const ct = (r.headers.get("content-type") ?? "").split(";")[0];
  return { status: r.status, ct, text: await r.text() };
}

function sock(who, path, { token = true, afterOpen } = {}) {
  return new Promise((resolve) => {
    const url = "ws://127.0.0.1:" + port[who] + path + (token ? (path.includes("?") ? "&" : "?") + "token=" + encodeURIComponent(tokens[who]) : "");
    const out = { opened: false, frames: [], closed: null, reason: null, clientClosed: false };
    let ws;
    try { ws = new WebSocket(url); } catch (e) { return resolve({ ...out, err: String(e) }); }
    const guard = setTimeout(() => { try { ws.close(); } catch {} resolve({ ...out, err: "timeout" }); }, 6000);
    ws.onopen = () => {
      out.opened = true;
      // A server that keeps the socket open waits for the client to end it: 1000 is the client's.
      setTimeout(() => { if (out.closed === null) { out.clientClosed = true; try { ws.close(1000); } catch {} } }, 1200);
      afterOpen?.(ws);
    };
    ws.onmessage = (e) => out.frames.push(typeof e.data === "string" ? e.data : "binary");
    ws.onerror = () => { out.err = "error"; };
    ws.onclose = (e) => { clearTimeout(guard); out.closed = e.code; out.reason = e.reason; resolve(out); };
  });
}

let failed = 0;
const show = (r) => JSON.stringify(r);
async function same(name, run, normalize = (x) => x) {
  // A request that does not answer is a failed case, not a crashed suite.
  const attempt = async (who) => { try { return normalize(await run(who)); } catch (e) { return { threw: String(e.name ?? e) }; } };
  const [rust, ts] = [await attempt("rust"), await attempt("ts")];
  const ok = show(rust) === show(ts);
  if (!ok) failed++;
  console.log((ok ? "PASS " : "FAIL ") + name + (ok ? "  " + show(ts).slice(0, 140) : "\n   rust " + show(rust).slice(0, 300) + "\n   ts   " + show(ts).slice(0, 300)));
}
const httpCase = (name, method, path, opts, normalize) => same(name, (who) => http(who, method, path, opts), normalize);

mkdirSync("/tmp/" + PROJECT, { recursive: true });
await Bun.write("/tmp/" + PROJECT + "/a.txt", "hello\n");
for (const who of ["rust", "ts"]) {
  const r = await http(who, "POST", "/api/projects", { json: { path: "/tmp/" + PROJECT, name: PROJECT } });
  if (r.status !== 201 && r.status !== 200) throw new Error(who + " could not register the probe project: " + r.status + " " + r.text);
}

// ---- 1. DELETEs with no usable body ----------------------------------------------------------
const emptyBodies = [
  ["no body", {}],
  ["empty json body", { body: { type: "application/json", text: "" } }],
  ["malformed json", { body: { type: "application/json", text: "{nope" } }],
  ["text body", { body: { type: "text/plain", text: "path=/x" } }],
  ["empty object", { json: {} }],
  ["empty path", { json: { path: "" } }],
  ["array body", { json: [1] }],
];
for (const route of ["/api/fs/delete", "/api/fs/rmdir", "/api/project/" + PROJECT + "/files/delete"])
  for (const [label, opts] of emptyBodies) await httpCase("DELETE " + route + " " + label, "DELETE", route, opts);

// ---- 2. extensions: list and remove never start the host --------------------------------------
// The extensions that are installed are the same on both sides; only the host's state is not compared.
const idsOf = (r) => { try { return { status: r.status, ct: r.ct, ids: JSON.parse(r.text).data.map((e) => [e.id, e.enabled, e.bundled]).sort() }; } catch { return r; } };
await same("GET /api/extensions answers from the catalog", (who) => http(who, "GET", "/api/extensions"), idsOf);
await httpCase("DELETE /api/extensions/ext-that-is-not-installed", "DELETE", "/api/extensions/ext-that-is-not-installed", {});
await httpCase("DELETE /api/extensions/@ppm/ext-git-graph (bundled)", "DELETE", "/api/extensions/@ppm/ext-git-graph", {});

// ---- 3. WebSocket close frames -----------------------------------------------------------------
const closeOf = (r) => ({ opened: r.opened, frames: r.frames, closed: r.closed, reason: r.reason, clientClosed: r.clientClosed });
await same("/ws/health closes 1008 with the reason", (who) => sock(who, "/ws/health", { token: false }), closeOf);
await same("/ws/health with a token closes the same", (who) => sock(who, "/ws/health"), closeOf);
await same("terminal: unknown project keeps the socket open after its error frame", (who) => sock(who, "/ws/project/no-such-project/terminal/9371"), closeOf);
await same("terminal: stale id with no context keeps it open too", (who) => sock(who, "/ws/project/" + PROJECT + "/terminal/9371"), (r) => ({ ...closeOf(r), frames: r.frames.map((f) => f.slice(0, 60)).filter((f) => f.includes("error")) }));
await same("lsp: unknown project closes 1008", (who) => sock(who, "/ws/project/no-such-project/lsp"), closeOf);
await same("lsp: the reserved assistant project closes 1008", (who) => sock(who, "/ws/project/__assistant__/lsp"), closeOf);

// ---- 4. PATCH on the static siblings of PATCH /:id ----------------------------------------------
const siblings = {
  "/api/accounts/": ["active", "settings", "pick", "test-raw-token", "export", "import", "test-export", "usage"],
  "/api/codex-accounts/": ["export", "import", "strategy", "usage", "pick", "api-key", "browser-login", "device-login"],
  "/api/extensions/": ["install", "dev-link", "contributions", "commands/execute"],
  "/api/projects/": ["suggest-dirs", "last-clone-dir"],
};
for (const [prefix, names] of Object.entries(siblings))
  for (const name of names) {
    await httpCase("PATCH " + prefix + name + " {}", "PATCH", prefix + name, { json: {} });
  }
await httpCase("PATCH /api/projects/reorder keeps its own route", "PATCH", "/api/projects/reorder", { json: {} });

// ---- 5. any /ws/* path is guarded before routing -------------------------------------------------
for (const [label, path, auth] of [["unknown, no token", "/ws/nope", false], ["unknown, token", "/ws/nope?token=%TOKEN%", false], ["known, no token, no upgrade", "/ws/global", false], ["terminal, no token, no upgrade", "/ws/project/x/terminal/1", false], ["wrong token", "/ws/nope?token=wrong", false]])
  await same("GET " + path + " (" + label + ")", async (who) => {
    const r = await http(who, "GET", path.replace("%TOKEN%", encodeURIComponent(tokens[who])), { auth });
    return { status: r.status, ct: r.ct, text: r.status === 401 ? r.text : r.text.slice(0, 15) };
  });
// URLSearchParams.get takes the first token; a map that keeps the last would answer these the other way round.
for (const [label, build] of [["good then wrong", (tk) => "/ws/nope?token=" + tk + "&token=wrong"], ["wrong then good", (tk) => "/ws/nope?token=wrong&token=" + tk], ["encoded good", (tk) => "/ws/nope?token=" + encodeURIComponent(tk)]])
  await same("GET /ws/nope duplicate token: " + label, async (who) => {
    const r = await http(who, "GET", build(encodeURIComponent(tokens[who])), { auth: false });
    return { status: r.status, ct: r.ct, text: r.status === 401 ? r.text : r.text.slice(0, 15) };
  });
// The project is resolved before a body is read: an unknown project is a 404 even past the body limit.
await same("GET /ws/health without upgrade is not refused as unauthorized", async (who) => { const r = await http(who, "GET", "/ws/health", { auth: false }); return { status: r.status, text: r.text.slice(0, 40) }; });

// ---- 6. a body that does not parse, on every route that reads one ---------------------------------
// Generated from the sweep of the 208 mutating routes against the reference (see docs/deviations.md for
// the JavaScriptCore wording of the unusual inputs): what the route answers for no body, an empty JSON
// body, a truncated object, a bare word and an array, and for an unknown project before any of them.
const P = "/api/project/" + PROJECT;
const bodyRoutes = [
  ["POST", "/api/accounts"], ["PATCH", "/api/accounts/9371"], ["POST", "/api/accounts/export"], ["POST", "/api/accounts/import"],
  ["POST", "/api/accounts/oauth/exchange"], ["POST", "/api/accounts/test-export"], ["POST", "/api/accounts/test-raw-token"],
  ["POST", "/api/codex-accounts/export"], ["POST", "/api/codex-accounts/import"],
  ["PATCH", "/api/extensions/ext-that-is-not-installed"], ["POST", "/api/extensions/commands/execute"], ["POST", "/api/extensions/dev-link"], ["POST", "/api/extensions/install"],
  ["POST", "/api/fs/copy"], ["POST", "/api/fs/download/token"], ["POST", "/api/fs/mkdir"], ["POST", "/api/fs/move"], ["POST", "/api/fs/rename"], ["POST", "/api/fs/touch"], ["PUT", "/api/fs/write"],
  ["PUT", P + "/chat/drafts/9371"], ["POST", P + "/chat/sessions"], ["POST", P + "/chat/slash-recents"],
  ["POST", P + "/files/copy"], ["POST", P + "/files/create"], ["POST", P + "/files/list-batch"], ["POST", P + "/files/move"], ["POST", P + "/files/rename"], ["POST", P + "/files/replace"], ["PUT", P + "/files/write"],
  ["POST", P + "/git/branch/create"], ["POST", P + "/git/branch/delete"], ["POST", P + "/git/checkout"], ["POST", P + "/git/cherry-pick"], ["POST", P + "/git/commit"],
  ["POST", P + "/git/discard"], ["POST", P + "/git/discard-hunks"], ["POST", P + "/git/discard/undo"], ["POST", P + "/git/merge"], ["POST", P + "/git/pull"], ["POST", P + "/git/push"],
  ["POST", P + "/git/revert"], ["POST", P + "/git/stage"], ["POST", P + "/git/stage-hunks"], ["POST", P + "/git/tag"], ["POST", P + "/git/unstage"], ["POST", P + "/git/unstage-hunks"],
  ["POST", P + "/git/worktree/add"], ["POST", P + "/git/worktree/remove"], ["PUT", P + "/workspace"],
  ["POST", "/api/projects"], ["PATCH", "/api/projects/" + PROJECT + "/settings"], ["POST", "/api/projects/git/clone"],
  ["PUT", "/api/settings/ai"], ["PUT", "/api/settings/clawbot/telegram"], ["PATCH", "/api/settings/files"], ["PUT", "/api/settings/query-audit"], ["PUT", "/api/settings/telegram"], ["PUT", "/api/settings/ui-prefs"],
];
const badBodies = [
  ["no body", {}],
  ["empty json body", { body: { type: "application/json", text: "" } }],
  ["truncated object", { body: { type: "application/json", text: "{nope" } }],
  ["bare word", { body: { type: "text/plain", text: "path=/x" } }],
  ["array", { json: [1] }],
];
for (const [method, path] of bodyRoutes)
  for (const [label, opts] of badBodies) {
    if (label === "array" && /\/git\/(pull|push)$/.test(path)) continue; // runs git on both sides, answers with the machine's own words
    await httpCase(method + " " + path + " " + label, method, path, opts, (r) => ({ ...r, text: r.text.replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, "<id>").replace(/\d{4}-\d\d-\d\dT[\d:.]+Z/g, "<time>") }));
  }
// The reference resolves the project in a middleware, before any handler reads its body.
for (const [method, path] of bodyRoutes.filter(([, p]) => p.startsWith(P)))
  await httpCase(method + " " + path.replace(PROJECT, "no-such-project") + " (unknown project, truncated object)", method, path.replace(PROJECT, "no-such-project"), badBodies[2][1]);

// A socket path asked with a valid token and no upgrade: the handler's own refusals first, then the reference's "WebSocket upgrade failed".
for (const path of ["/ws/global", "/ws/extensions", "/ws/project/" + PROJECT + "/terminal/1", "/ws/project/" + PROJECT + "/lsp", "/ws/project/" + PROJECT + "/group/1", "/ws/remote-desktop", "/ws/web-browser", "/ws/android"])
  await same("GET " + path + " with a token and no upgrade", async (who) => { const r = await http(who, "GET", path + "?token=" + encodeURIComponent(tokens[who]), { auth: false }); return { status: r.status, ct: r.ct, text: r.text }; });

// The same rule at the real upgrade, not only at the guard: the handler must read the first token too.
for (const [label, base] of [["terminal", "/ws/project/no-such-project/terminal/9371"], ["lsp", "/ws/project/no-such-project/lsp"], ["group", "/ws/project/no-such-project/group/9371"], ["extensions", "/ws/extensions"]])
  for (const [order, build] of [["good then wrong", (tk) => base + "?token=" + tk + "&token=wrong"], ["wrong then good", (tk) => base + "?token=wrong&token=" + tk], ["no token", () => base], ["good only", (tk) => base + "?token=" + tk]])
    await same("socket " + label + " duplicate token: " + order, (who) => sock(who, build(encodeURIComponent(tokens[who])), { token: false }), (r) => ({ ...closeOf(r), frames: r.frames.map((f) => f.slice(0, 40)).filter((f) => f.includes("error")) }));


// An oversized body: the project is resolved first (404, never a 413), a known project reads the whole
// body and answers for it as it would for any other that does not parse, and prune never reads one.
const big = { body: { type: "application/json", text: "x".repeat(3 * 1024 * 1024) } };
for (const [method, path] of bodyRoutes.filter(([, p]) => p.startsWith(P)).concat([["PATCH", "/api/projects/" + PROJECT + "/settings"]])) {
  const unknown = path.replace(PROJECT, "no-such-project");
  await httpCase(method + " " + unknown + " (unknown project, 3 MiB body)", method, unknown, big);
}
for (const [method, path] of bodyRoutes.filter(([, p]) => p.startsWith(P)).concat([["PATCH", "/api/projects/" + PROJECT + "/settings"]]))
  if (!/\/git\/(pull|push)$/.test(path)) await httpCase(method + " " + path + " (known project, 3 MiB body)", method, path, big, (r) => ({ ...r, text: r.text.replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, "<id>").replace(/\d{4}-\d\d-\d\dT[\d:.]+Z/g, "<time>")}));
// A route that names a limit of its own keeps it: files/replace refuses past 32 MiB (and still says 404 first).
const over = { body: { type: "application/json", text: "x".repeat(33 * 1024 * 1024) } };
await httpCase("POST /files/replace known project, 33 MiB body", "POST", P + "/files/replace", over);
await httpCase("POST /files/replace unknown project, 33 MiB body", "POST", "/api/project/no-such-project/files/replace", over);
await httpCase("POST /files/replace known project, 31 MiB body", "POST", P + "/files/replace", { body: { type: "application/json", text: "x".repeat(31 * 1024 * 1024) } });
await httpCase("POST /git/worktree/prune ignores a 3 MiB body", "POST", P + "/git/worktree/prune", big);
await httpCase("POST /git/worktree/prune ignores a malformed body", "POST", P + "/git/worktree/prune", badBodies[2][1]);

// Last: the reference answers without reading this body, and the connection it leaves behind can stall the next request.
await httpCase("DELETE /files/delete unknown project, 3 MiB body", "DELETE", "/api/project/no-such-project/files/delete", { body: { type: "application/json", text: "x".repeat(3 * 1024 * 1024) } });

console.log(failed ? "FAILED " + failed : "PASS all route parity cases");
process.exitCode = failed ? 1 : 0;
