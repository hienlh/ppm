// Paired fixture: MCP sign-in (status, start, the flow, its callback and confirm, the public redirect target) against a fake
// OAuth-protected MCP server that both servers' real Claude CLI talk to. Each side signs in to a server of its own.
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { call, check, finish, turn, tokens } from "/contracts/basic-lib.mjs";

const canon = (v) => (Array.isArray(v) ? v.map(canon) : v && typeof v === "object" ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, canon(v[k])])) : v);
const same = (label, a, b) => check(label, JSON.stringify(canon(a)) === JSON.stringify(canon(b)), { ts: canon(a), rs: canon(b) });
const both = async (path, method = "GET", body, opts) => ({ ts: await call("ts", path, method, body, opts), rs: await call("rs", path, method, body, opts) });

/** A fake MCP server that wants OAuth: 401 until a token from /token arrives. */
function fakeServer() {
  const log = [];
  let origin = "";
  const server = Bun.serve({
    port: 0, hostname: "127.0.0.1",
    async fetch(req) {
      const url = new URL(req.url);
      log.push(req.method + " " + url.pathname);
      const json = (v, status = 200, headers = {}) => new Response(JSON.stringify(v), { status, headers: { "Content-Type": "application/json", ...headers } });
      if (url.pathname === "/.well-known/oauth-protected-resource" || url.pathname.startsWith("/.well-known/oauth-protected-resource/")) return json({ resource: origin + "/mcp", authorization_servers: [origin] });
      if (url.pathname.startsWith("/.well-known/oauth-authorization-server") || url.pathname.startsWith("/.well-known/openid-configuration")) {
        return json({ issuer: origin, authorization_endpoint: origin + "/authorize", token_endpoint: origin + "/token", registration_endpoint: origin + "/register", response_types_supported: ["code"], grant_types_supported: ["authorization_code", "refresh_token"], code_challenge_methods_supported: ["S256"], token_endpoint_auth_methods_supported: ["none"] });
      }
      if (url.pathname === "/register") { const b = await req.json().catch(() => ({})); return json({ client_id: "fake-client", redirect_uris: b.redirect_uris ?? [], token_endpoint_auth_method: "none", grant_types: ["authorization_code", "refresh_token"], response_types: ["code"] }, 201); }
      if (url.pathname === "/token") return json({ access_token: "good-token", token_type: "Bearer", expires_in: 3600, refresh_token: "refresh-token" });
      if (url.pathname === "/mcp") {
        if (url.searchParams.get("s") === "stale" || req.headers.get("authorization") !== "Bearer good-token") return new Response(JSON.stringify({ error: "unauthorized" }), { status: 401, headers: { "Content-Type": "application/json", "WWW-Authenticate": `Bearer resource_metadata="${origin}/.well-known/oauth-protected-resource"` } });
        if (req.method === "GET" || req.method === "DELETE") return new Response(null, { status: 405 });
        const msg = await req.json().catch(() => ({}));
        if (msg.id === undefined) return new Response(null, { status: 202 });
        if (msg.method === "initialize") return json({ jsonrpc: "2.0", id: msg.id, result: { protocolVersion: msg.params?.protocolVersion ?? "2025-06-18", capabilities: { tools: {} }, serverInfo: { name: "fake-oauth", version: "1" } } });
        if (msg.method === "tools/list") return json({ jsonrpc: "2.0", id: msg.id, result: { tools: [] } });
        return json({ jsonrpc: "2.0", id: msg.id, result: {} });
      }
      return new Response("not found", { status: 404 });
    },
  });
  origin = "http://127.0.0.1:" + server.port;
  return { server, origin, log };
}

const fakes = { ts: fakeServer(), rs: fakeServer() };
const home = "/scratch/home";
mkdirSync(home, { recursive: true });
const cfgPath = home + "/.claude.json";
const cfg = existsSync(cfgPath) ? JSON.parse(readFileSync(cfgPath, "utf8") || "{}") : {};
cfg.mcpServers = { ...(cfg.mcpServers ?? {}) };
for (const side of ["ts", "rs"]) for (const n of ["a", "b", "c", "d", "e"]) cfg.mcpServers[`oauthy-${side}-${n}`] = { type: "http", url: fakes[side].origin + "/mcp?s=" + n };
// The server a chat that is already open gets signed in to (the "sign-in reaches open chats" scenario at the end).
for (const side of ["ts", "rs"]) cfg.mcpServers["signsync-" + side] = { type: "http", url: fakes[side].origin + "/mcp?s=sync" };
// One that keeps refusing the token a sign-in gets, so the chat's CLI still calls it needs-auth after the reconnect.
for (const side of ["ts", "rs"]) cfg.mcpServers["signstale-" + side] = { type: "http", url: fakes[side].origin + "/mcp?s=stale" };
// Invalid configs that validateMcpConfig must filter out before handing them to Claude.
cfg.mcpServers["invalid-ftp"] = { type: "http", url: "ftp://bad.example/mcp" };
cfg.mcpServers["invalid-empty-cmd"] = { type: "stdio", command: "" };
cfg.mcpServers["invalid-transport"] = { type: "ws", url: "https://bad.example/ws" };
writeFileSync(cfgPath, JSON.stringify(cfg));
const name = (side, n) => `oauthy-${side}-${n}`;

// what each side's flow looks like, with this run's ports, ids and one-off values taken out
const flowView = (side, r, extra = {}) => {
  const link = r.body?.data?.authUrl;
  const body = JSON.parse(JSON.stringify(r.body));
  if (link) body.data.authUrl = "LINK";
  let text = JSON.stringify({ s: r.status, t: r.type, b: body });
  text = text.split(fakes[side].origin).join("ORIGIN").split("oauthy-" + side).join("oauthy");
  const v = JSON.parse(text);
  const d = v.b?.data;
  if (d) {
    d.id = typeof d.id;
    if (link) {
      const u = new URL(link);
      d.authUrl = { origin: u.origin.replace(fakes[side].origin, "ORIGIN"), path: u.pathname, params: Object.fromEntries([...u.searchParams].map(([k, val]) => [k, ["state", "code_challenge"].includes(k) ? "…" : val.replace(fakes[side].origin.replace("http://", "http%3A%2F%2F"), "ORIGIN").replace(fakes[side].origin, "ORIGIN").replace(/localhost:\d+/, "localhost:PORT")])) };
    }
  }
  return { ...v, ...extra };
};
const authOf = (r) => new URL(r.body.data.authUrl);

// ---- status
{
  const r = await both("/api/mcp-auth/status?fresh=1");
  const view = (side, x) => ({ s: x.status, b: (x.body.data ?? []).filter((e) => e.name.startsWith("oauthy-" + side)).map((e) => ({ ...e, name: e.name.replace(side + "-", "") })).sort((a, b) => a.name.localeCompare(b.name)) });
  same("status lists the fake servers", view("ts", r.ts), view("rs", r.rs));
  check("status shows needs-auth", view("ts", r.ts).b.length === 5 && view("ts", r.ts).b.every((e) => e.status === "needs-auth"), view("ts", r.ts));
  same("status for the other side has the same shape", { n: r.ts.body.data.length }, { n: r.rs.body.data.length });
  await both("/api/mcp-auth/status");
  const cached = await both("/api/mcp-auth/status");
  same("status again (cached)", { s: cached.ts.status, n: cached.ts.body.data.length }, { s: cached.rs.status, n: cached.rs.body.data.length });
  // Invalid ~/.claude.json entries must not be passed via --mcp-config (scope !== "dynamic") on either server.
  for (const side of ["ts", "rs"]) {
    const dynInvalid = (cached[side].body.data ?? []).filter((e) => e.name.startsWith("invalid-") && e.scope === "dynamic");
    check(`status (${side}) excludes invalid ~/.claude.json entries from --mcp-config`, dynInvalid.length === 0, dynInvalid);
  }
  // Concurrent fresh status calls settle cleanly and match on both servers.
  {
    const [tsPair, rsPair] = await Promise.all([
      Promise.all([call("ts", "/api/mcp-auth/status?fresh=1"), call("ts", "/api/mcp-auth/status?fresh=1")]),
      Promise.all([call("rs", "/api/mcp-auth/status?fresh=1"), call("rs", "/api/mcp-auth/status?fresh=1")]),
    ]);
    same("concurrent fresh status pair matches (call 1)", view("ts", tsPair[0]), view("rs", rsPair[0]));
    same("concurrent fresh status pair matches (call 2)", view("ts", tsPair[1]), view("rs", rsPair[1]));
  }
  // ai.providers.claude.inherit_claude_mcp = false stops passing ~/.claude.json via --mcp-config (scope drops from dynamic to user).
  await both("/api/settings/ai", "PUT", { providers: { claude: { inherit_claude_mcp: false } } });
  const noInherit = await both("/api/mcp-auth/status?fresh=1");
  same("status with inherit_claude_mcp=false matches TS", view("ts", noInherit.ts), view("rs", noInherit.rs));
  check("inherit_claude_mcp=false removes dynamic scope from inherited oauthy servers",
    view("ts", noInherit.ts).b.every((e) => e.scope !== "dynamic") && view("rs", noInherit.rs).b.every((e) => e.scope !== "dynamic"),
    { ts: view("ts", noInherit.ts), rs: view("rs", noInherit.rs) });
  await both("/api/settings/ai", "PUT", { providers: { claude: { inherit_claude_mcp: true } } });
  const reInherit = await both("/api/mcp-auth/status?fresh=1");
  same("status after re-enabling inherit_claude_mcp", view("ts", reInherit.ts), view("rs", reInherit.rs));
  check("re-enabling inherit_claude_mcp restores dynamic scope",
    view("ts", reInherit.ts).b.every((e) => e.scope === "dynamic") && view("rs", reInherit.rs).b.every((e) => e.scope === "dynamic"),
    { ts: view("ts", reInherit.ts), rs: view("rs", reInherit.rs) });
}
for (const [label, path] of [["a project nobody knows", "?project=nope"], ["the Assistant's project", "?project=__assistant__"], ["an empty project", "?project="], ["a path outside every project", "?project=/etc"]]) {
  const r = await both("/api/mcp-auth/status" + path);
  same("status with " + label + " -> " + r.ts.status, { s: r.ts.status, b: r.ts.body.ok === false ? r.ts.body : r.ts.body.data.length > 0 }, { s: r.rs.status, b: r.rs.body.ok === false ? r.rs.body : r.rs.body.data.length > 0 });
}
{
  const r = await both("/api/mcp-auth/status", "GET", undefined, { login: false });
  same("status without the login", { s: r.ts.status, b: r.ts.body }, { s: r.rs.status, b: r.rs.body });
}

// ---- start: what the body must be
for (const [label, body] of [["no body", undefined], ["an empty object", {}], ["a list", []], ["a number", 5], ["a blank server", { server: "" }], ["a number as server", { server: 5 }], ["an unknown server", { server: "nothing-here" }]]) {
  const r = await both("/api/mcp-auth/start", "POST", body);
  same("start with " + label + " -> " + r.ts.status, { s: r.ts.status, t: r.ts.type, b: r.ts.body.data ? { ...r.ts.body.data, id: "ID" } : r.ts.body }, { s: r.rs.status, t: r.rs.type, b: r.rs.body.data ? { ...r.rs.body.data, id: "ID" } : r.rs.body });
}
{
  const r = await both("/api/mcp-auth/start", "POST", { raw: "null", type: "application/json" });
  same("start with null -> " + r.ts.status, { s: r.ts.status, b: r.ts.body }, { s: r.rs.status, b: r.rs.body });
  const t = await both("/api/mcp-auth/start", "POST", { raw: "{nope", type: "application/json" });
  same("start with text that is not JSON -> " + t.ts.status, { s: t.ts.status, b: t.ts.body }, { s: t.rs.status, b: t.rs.body });
  for (const project of ["nope", "__assistant__", 123, true, {}, []]) {
    const p = await both("/api/mcp-auth/start", "POST", { server: "x", project });
    same("start in project " + JSON.stringify(project) + " -> " + p.ts.status, { s: p.ts.status, b: p.ts.body }, { s: p.rs.status, b: p.rs.body });
  }
  for (const project of [0, false, null, ""]) {
    const p = await both("/api/mcp-auth/start", "POST", { server: "nothing-here", project });
    same("start with falsy project " + JSON.stringify(project) + " -> " + p.ts.status,
      { s: p.ts.status, b: p.ts.body.data ? { ...p.ts.body.data, id: "ID" } : p.ts.body },
      { s: p.rs.status, b: p.rs.body.data ? { ...p.rs.body.data, id: "ID" } : p.rs.body });
  }
  const n = await both("/api/mcp-auth/start", "POST", { server: "x" }, { login: false });
  same("start without the login", { s: n.ts.status, b: n.ts.body }, { s: n.rs.status, b: n.rs.body });
}

// ---- a sign-in through the pasted address
const started = {};
for (const side of ["ts", "rs"]) started[side] = await call(side, "/api/mcp-auth/start", "POST", { server: name(side, "a") });
same("start a sign-in -> " + started.ts.status, flowView("ts", started.ts), flowView("rs", started.rs));
check("the flow is waiting with a link", started.ts.body.data?.status === "waiting" && Boolean(started.ts.body.data?.authUrl), started.ts.body);
const flowId = (side) => started[side].body.data.id;
{
  const r = {};
  for (const side of ["ts", "rs"]) r[side] = await call(side, "/api/mcp-auth/flows/" + flowId(side));
  same("read the flow", flowView("ts", r.ts), flowView("rs", r.rs));
  for (const side of ["ts", "rs"]) r[side] = await call(side, "/api/mcp-auth/flows/" + flowId(side), "GET", undefined, { login: false });
  same("read the flow without the login", { s: r.ts.status, b: r.ts.body }, { s: r.rs.status, b: r.rs.body });
}
// a second start for the same server cancels the first
const again = {};
for (const side of ["ts", "rs"]) again[side] = await call(side, "/api/mcp-auth/start", "POST", { server: name(side, "a") });
same("start again for the same server", flowView("ts", again.ts), flowView("rs", again.rs));
{
  const r = {};
  for (const side of ["ts", "rs"]) r[side] = await call(side, "/api/mcp-auth/flows/" + flowId(side));
  same("the first flow was cancelled", flowView("ts", r.ts), flowView("rs", r.rs));
  for (const side of ["ts", "rs"]) started[side] = again[side];
}
// pasted addresses that do not work leave the flow waiting
for (const [label, body] of [["no body", undefined], ["a blank url", { url: "  " }], ["a number", { url: 5 }], ["a list", []], ["an address that is too long", { url: "http://x/" + "a".repeat(16_400) }], ["an address of nothing", { url: "nope" }], ["an address with the wrong state", { url: "http://localhost:1/callback?code=c&state=wrong" }]]) {
  const r = {};
  for (const side of ["ts", "rs"]) r[side] = await call(side, "/api/mcp-auth/flows/" + flowId(side) + "/callback", "POST", body);
  same("paste " + label + " -> " + r.ts.status, flowView("ts", r.ts), flowView("rs", r.rs));
}
{
  const r = {};
  for (const side of ["ts", "rs"]) r[side] = await call(side, "/api/mcp-auth/flows/00000000-0000-4000-8000-000000000000/callback", "POST", { url: "http://x/?code=1" });
  same("paste into a flow nobody knows -> " + r.ts.status, { s: r.ts.status, b: r.ts.body }, { s: r.rs.status, b: r.rs.body });
  for (const side of ["ts", "rs"]) r[side] = await call(side, "/api/mcp-auth/flows/00000000-0000-4000-8000-000000000000/confirm", "POST");
  same("confirm a flow nobody knows -> " + r.ts.status, { s: r.ts.status, b: r.ts.body }, { s: r.rs.status, b: r.rs.body });
  for (const side of ["ts", "rs"]) r[side] = await call(side, "/api/mcp-auth/flows/" + flowId(side) + "/confirm", "POST");
  same("confirm before access is granted -> " + r.ts.status, flowView("ts", r.ts), flowView("rs", r.rs));
}
// the right address finishes it
{
  const r = {};
  for (const side of ["ts", "rs"]) {
    const link = authOf(started[side]);
    const target = new URL(link.searchParams.get("redirect_uri"));
    target.searchParams.set("code", "the-code");
    target.searchParams.set("state", link.searchParams.get("state"));
    r[side] = await call(side, "/api/mcp-auth/flows/" + flowId(side) + "/callback", "POST", { url: "  " + target.href + "  " });
  }
  same("paste the right address -> " + r.ts.status, flowView("ts", r.ts), flowView("rs", r.rs));
  for (const side of ["ts", "rs"]) r[side] = await call(side, "/api/mcp-auth/flows/" + flowId(side));
  same("the flow after it finished", flowView("ts", r.ts), flowView("rs", r.rs));
  for (const side of ["ts", "rs"]) r[side] = await call(side, "/api/mcp-auth/flows/" + flowId(side) + "/callback", "POST", { url: "http://localhost:1/callback?code=c&state=s" });
  same("paste into a finished flow", flowView("ts", r.ts), flowView("rs", r.rs));
  for (const side of ["ts", "rs"]) r[side] = await call(side, "/api/mcp-auth/flows/" + flowId(side) + "/confirm", "POST");
  same("confirm a finished flow", flowView("ts", r.ts), flowView("rs", r.rs));
  const s = await both("/api/mcp-auth/status?fresh=1");
  const view = (side, x) => (x.body.data ?? []).filter((e) => e.name.startsWith("oauthy-" + side)).map((e) => [e.name.replace(side + "-", ""), e.status]).sort();
  same("status after a sign-in", view("ts", s.ts), view("rs", s.rs));
  check("the signed-in server is connected", view("ts", s.ts).some(([n, st]) => n === "oauthy-a" && st === "connected"), view("ts", s.ts));
}
// cancel
{
  const second = {};
  for (const side of ["ts", "rs"]) second[side] = await call(side, "/api/mcp-auth/start", "POST", { server: name(side, "b") });
  same("start a sign-in to cancel", flowView("ts", second.ts), flowView("rs", second.rs));
  const r = {};
  for (const side of ["ts", "rs"]) r[side] = await call(side, "/api/mcp-auth/flows/" + second[side].body.data.id, "DELETE");
  same("cancel it", flowView("ts", r.ts), flowView("rs", r.rs));
  for (const side of ["ts", "rs"]) r[side] = await call(side, "/api/mcp-auth/flows/" + second[side].body.data.id, "DELETE");
  same("cancel it again", flowView("ts", r.ts), flowView("rs", r.rs));
  for (const side of ["ts", "rs"]) r[side] = await call(side, "/api/mcp-auth/flows/" + second[side].body.data.id, "DELETE", undefined, { login: false });
  same("cancel without the login", { s: r.ts.status, b: r.ts.body }, { s: r.rs.status, b: r.rs.body });
}
// the address the browser comes back to (custom redirect, through the public page)
{
  const third = {};
  for (const side of ["ts", "rs"]) third[side] = await call(side, "/api/mcp-auth/start", "POST", { server: name(side, "c"), origin: "https://ppm.example" }, { headers: { "X-Forwarded-Host": "ppm.example" } });
  same("start with a custom redirect", flowView("ts", third.ts), flowView("rs", third.rs));
  const plain = {};
  for (const side of ["ts", "rs"]) plain[side] = await call(side, "/api/mcp-auth/start", "POST", { server: name(side, "d"), origin: "https://elsewhere.example" }, { headers: { "X-Forwarded-Host": "ppm.example" } });
  same("start with an origin that is not this host", flowView("ts", plain.ts), flowView("rs", plain.rs));
  for (const side of ["ts", "rs"]) await call(side, "/api/mcp-auth/flows/" + plain[side].body.data.id, "DELETE");
  const html = (x) => ({ s: x.status, t: x.type, b: typeof x.body === "string" ? x.body.replace(/oauthy-(ts|rs)-/g, "oauthy-") : x.body });
  const r = {};
  for (const side of ["ts", "rs"]) r[side] = await call(side, "/api/mcp-auth/callback?code=c", "GET", undefined, { login: false });
  same("the redirect target with no state -> " + r.ts.status, html(r.ts), html(r.rs));
  for (const side of ["ts", "rs"]) r[side] = await call(side, "/api/mcp-auth/callback?code=c&state=wrong", "GET", undefined, { login: false });
  same("the redirect target with the wrong state -> " + r.ts.status, html(r.ts), html(r.rs));
  for (const side of ["ts", "rs"]) {
    const link = authOf(third[side]);
    r[side] = await call(side, "/api/mcp-auth/callback?code=the-code&state=" + encodeURIComponent(link.searchParams.get("state")), "GET", undefined, { login: false });
  }
  same("the redirect target with the right state -> " + r.ts.status, html(r.ts), html(r.rs));
  for (const side of ["ts", "rs"]) {
    const link = authOf(third[side]);
    r[side] = await call(side, "/api/mcp-auth/callback?code=the-code&state=" + encodeURIComponent(link.searchParams.get("state")), "GET", undefined, { login: false });
  }
  same("the redirect target replayed -> " + r.ts.status, html(r.ts), html(r.rs));
  for (const side of ["ts", "rs"]) r[side] = await call(side, "/api/mcp-auth/flows/" + third[side].body.data.id);
  same("the flow the page finished", flowView("ts", r.ts), flowView("rs", r.rs));
}
// the CLI's own listener receives the code; the flow notices by watching the server's status
{
  const e = {};
  for (const side of ["ts", "rs"]) e[side] = await call(side, "/api/mcp-auth/start", "POST", { server: name(side, "e") });
  same("start a sign-in the CLI's own listener will finish", flowView("ts", e.ts), flowView("rs", e.rs));
  for (const side of ["ts", "rs"]) {
    const link = authOf(e[side]);
    const target = new URL(link.searchParams.get("redirect_uri"));
    target.searchParams.set("code", "the-code");
    target.searchParams.set("state", link.searchParams.get("state"));
    await fetch(target.href).catch(() => null);
  }
  const seen = {};
  for (let i = 0; i < 24 && !(seen.ts?.body.data?.status === "done" && seen.rs?.body.data?.status === "done"); i++) {
    await Bun.sleep(500);
    for (const side of ["ts", "rs"]) seen[side] = await call(side, "/api/mcp-auth/flows/" + e[side].body.data.id);
  }
  same("the flow noticed the sign-in", flowView("ts", seen.ts), flowView("rs", seen.rs));
  check("the flow is done", seen.ts.body.data?.status === "done", seen.ts.body);
}

// ---- a sign-in reaches the chats that are open (chat-mcp-sign-in-sync.ts)
// A chat that has run a turn lists the server as needing a sign-in; once the sign-in finishes from any screen, the chat's
// clients get the list without it, the chat's own CLI reconnects the server, and a chat that never listed it hears nothing.
{
  const sync = { ts: {}, rs: {} };
  const server = (side) => "signsync-" + side;
  const lists = (side, from = 0) => sync[side].frames.slice(from).filter((f) => f.type === "mcp_status").map((f) => f.needsAuth.filter((n) => n === server(side)).map(() => "SYNC"));
  for (const side of ["ts", "rs"]) {
    const dir = "/scratch/mcp-sync/" + side;
    mkdirSync(dir, { recursive: true });
    await call(side, "/api/projects", "POST", { path: dir, name: "syncproj" });
    const open = (await call(side, "/api/project/syncproj/chat/sessions", "POST", { providerId: "claude", title: "Open chat" })).body.data.id;
    const quiet = (await call(side, "/api/project/syncproj/chat/sessions", "POST", { providerId: "claude", title: "Quiet chat" })).body.data.id;
    const ran = await turn(side, "syncproj", open, "hello", { closeAfter: false });
    sync[side] = { frames: ran.frames, ws: ran.ws, id: open, quiet: { id: quiet, frames: [] } };
    // a chat with a socket but no turn: it has no list, so the sign-in must not reach it
    const ws = new WebSocket("ws://127.0.0.1:" + (side === "ts" ? process.env.PPM_REF_PORT : process.env.PPM_RS_PORT) + "/ws/project/syncproj/chat/" + quiet + "?providerId=claude&token=" + encodeURIComponent(tokens[side]));
    ws.onmessage = (e) => sync[side].quiet.frames.push(JSON.parse(e.data));
    sync[side].quiet.ws = ws;
  }
  await Bun.sleep(500);
  {
    const first = (side) => { const f = sync[side].quiet.frames.find((x) => x.type === "session_state"); return f ? { has: "mcpNeedsAuth" in f, list: f.mcpNeedsAuth } : null; };
    same("a new chat's first greeting, before any turn", first("ts"), first("rs"));
    // TS creates the entry on that first greeting; every later one says `mcpNeedsAuth ?? []`
    const later = {};
    for (const side of ["ts", "rs"]) later[side] = await new Promise((resolve) => {
      const ws = new WebSocket("ws://127.0.0.1:" + (side === "ts" ? process.env.PPM_REF_PORT : process.env.PPM_RS_PORT) + "/ws/project/syncproj/chat/" + sync[side].quiet.id + "?providerId=claude&token=" + encodeURIComponent(tokens[side]));
      const timer = setTimeout(() => { ws.close(); resolve(null); }, 5000);
      ws.onmessage = (e) => { const f = JSON.parse(e.data); if (f.type === "session_state") { clearTimeout(timer); ws.close(); resolve({ has: "mcpNeedsAuth" in f, list: f.mcpNeedsAuth }); } };
    });
    same("a later greeting before any turn carries an empty list", later.ts, later.rs);
    check("the later greeting has the list", later.ts?.has === true, later);
  }
  same("the open chat lists the server as needing a sign-in", lists("ts"), lists("rs"));
  check("the open chat's list names the server", lists("ts").at(-1)?.length === 1 && lists("rs").at(-1)?.length === 1, { ts: lists("ts"), rs: lists("rs") });
  const greet = (side) => new Promise((resolve) => {
    const ws = new WebSocket("ws://127.0.0.1:" + (side === "ts" ? process.env.PPM_REF_PORT : process.env.PPM_RS_PORT) + "/ws/project/syncproj/chat/" + sync[side].id + "?providerId=claude&token=" + encodeURIComponent(tokens[side]));
    const timer = setTimeout(() => { ws.close(); resolve(null); }, 5000);
    ws.onmessage = (e) => { const f = JSON.parse(e.data); if (f.type === "session_state") { clearTimeout(timer); ws.close(); resolve(f.mcpNeedsAuth ?? null); } };
  });
  const greetedList = (side, g) => (g ?? []).filter((n) => n === server(side)).map(() => "SYNC");
  {
    const before = { ts: await greet("ts"), rs: await greet("rs") };
    same("before the sign-in a new client's greeting carries the chat's list", greetedList("ts", before.ts), greetedList("rs", before.rs));
    check("the greeting names the server", greetedList("ts", before.ts).length === 1, before.ts);
  }
  const mark = { ts: sync.ts.frames.length, rs: sync.rs.frames.length };
  const quietMark = { ts: sync.ts.quiet.frames.length, rs: sync.rs.quiet.frames.length };
  // sign in through the pasted address
  for (const side of ["ts", "rs"]) {
    const seen = await call(side, "/api/mcp-auth/status?fresh=1");
    check("the status lists the server the open chat needs (" + side + ")", (seen.body.data ?? []).some((e) => e.name === server(side)), (seen.body.data ?? []).map((e) => e.name));
    const st = await call(side, "/api/mcp-auth/start", "POST", { server: server(side) });
    check("the sign-in for the open chat started (" + side + ")", Boolean(st.body.data?.authUrl), st.body);
    if (!st.body.data?.authUrl) continue;
    const link = authOf(st);
    const target = new URL(link.searchParams.get("redirect_uri"));
    target.searchParams.set("code", "the-code");
    target.searchParams.set("state", link.searchParams.get("state"));
    const done = await call(side, "/api/mcp-auth/flows/" + st.body.data.id + "/callback", "POST", { url: target.href });
    check("the sign-in for the open chat finished (" + side + ")", done.body.data?.status === "done", done.body);
  }
  // the lists come out in the same order, and the server leaves it
  for (let i = 0; i < 40 && !(lists("ts", mark.ts).length && lists("rs", mark.rs).length); i++) await Bun.sleep(250);
  await Bun.sleep(4000);
  same("the open chat is told, in order, what is still waiting for a sign-in", lists("ts", mark.ts), lists("rs", mark.rs));
  check("the first list after the sign-in is without the server", lists("ts", mark.ts)[0]?.length === 0, lists("ts", mark.ts));
  check("the server stays off the list: the chat's CLI reconnected it", lists("ts", mark.ts).every((l) => l.length === 0), lists("ts", mark.ts));
  check("the chat that listed nothing hears nothing", sync.ts.quiet.frames.slice(quietMark.ts).every((f) => f.type !== "mcp_status") && sync.rs.quiet.frames.slice(quietMark.rs).every((f) => f.type !== "mcp_status"),
    { ts: sync.ts.quiet.frames.slice(quietMark.ts).map((f) => f.type), rs: sync.rs.quiet.frames.slice(quietMark.rs).map((f) => f.type) });
  // a client that connects now is greeted with the list the chat holds
  for (const side of ["ts", "rs"]) sync[side].greeted = await greet(side);
  same("after the sign-in a new client's greeting carries the chat's list", greetedList("ts", sync.ts.greeted), greetedList("rs", sync.rs.greeted));
  check("the greeting no longer names the server", (sync.ts.greeted ?? []).every((n) => n !== server("ts")) && (sync.rs.greeted ?? []).every((n) => n !== server("rs")), { ts: sync.ts.greeted, rs: sync.rs.greeted });
  // the chat's CLI still calls the server needs-auth after the reconnect: it goes back on the list, and the clients are told again
  {
    const stale = (side) => "signstale-" + side;
    const staleLists = (side, from) => sync[side].frames.slice(from).filter((f) => f.type === "mcp_status").map((f) => f.needsAuth.filter((n) => n === stale(side)).map(() => "STALE"));
    check("the open chat lists the server that will stay refused", sync.ts.frames.filter((f) => f.type === "mcp_status").at(-1)?.needsAuth.includes(stale("ts")) && sync.rs.frames.filter((f) => f.type === "mcp_status").at(-1)?.needsAuth.includes(stale("rs")),
      { ts: sync.ts.frames.filter((f) => f.type === "mcp_status").at(-1), rs: sync.rs.frames.filter((f) => f.type === "mcp_status").at(-1) });
    const from = { ts: sync.ts.frames.length, rs: sync.rs.frames.length };
    for (const side of ["ts", "rs"]) {
      const st = await call(side, "/api/mcp-auth/start", "POST", { server: stale(side) });
      check("the sign-in to the refusing server started (" + side + ")", Boolean(st.body.data?.authUrl), st.body);
      if (!st.body.data?.authUrl) continue;
      const link = authOf(st);
      const target = new URL(link.searchParams.get("redirect_uri"));
      target.searchParams.set("code", "the-code");
      target.searchParams.set("state", link.searchParams.get("state"));
      const done = await call(side, "/api/mcp-auth/flows/" + st.body.data.id + "/callback", "POST", { url: target.href });
      check("the sign-in to the refusing server finished (" + side + ")", done.body.data?.status === "done", done.body);
    }
    for (let i = 0; i < 60 && !(staleLists("ts", from.ts).length >= 2 && staleLists("rs", from.rs).length >= 2); i++) await Bun.sleep(250);
    await Bun.sleep(2000);
    same("the refused server leaves the list, then comes back on it", staleLists("ts", from.ts), staleLists("rs", from.rs));
    check("it leaves first and comes back after the reconnect", JSON.stringify(staleLists("ts", from.ts)) === JSON.stringify([[], ["STALE"]]), staleLists("ts", from.ts));
    const again = { ts: await greet("ts"), rs: await greet("rs") };
    const named = (side) => (again[side] ?? []).filter((n) => n === stale(side)).map(() => "STALE");
    same("a new client's greeting names the refused server again", named("ts"), named("rs"));
  }
  for (const side of ["ts", "rs"]) { sync[side].ws.close(); sync[side].quiet.ws.close(); }
}
finish("basic-mcp-auth");
for (const f of Object.values(fakes)) f.server.stop(true);
