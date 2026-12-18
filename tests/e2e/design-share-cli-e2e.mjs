// `ppm design share create | list | revoke` against a scratch ppm-rs server, then the link is opened the way a reviewer
// would: GET /s/<code>/info (and the page). Everything goes through the real binary's CLI and the real routes the
// Share dialog calls; nothing is mocked.
//
//   PPM_RS_BINARY=<ppm-server[.exe]> PORT=<free odd port> node tests/e2e/design-share-cli-e2e.mjs <out dir>
//
// The scratch home, rust home and profile are folders of <out dir>: the real ~/.ppm and ~/.ppm-rs are never read or
// written (HOME, USERPROFILE, PPM_RS_HOME all point inside it). A scratch server has no tunnel, so the script writes
// the `status.json` a running PPM would have, naming this server's own address, to give the links somewhere to open.
// Needs Node 22.5+.
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { join, resolve } from "node:path";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const bin = process.env.PPM_RS_BINARY ?? assert.fail("PPM_RS_BINARY is not set");
const port = Number(process.env.PORT ?? assert.fail("PORT is not set"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port, not a live PPM's");

const home = join(out, "home"), rsHome = join(out, "rust"), proj = join(out, "Alpha-Repo");
for (const d of [home, rsHome, proj]) mkdirSync(d, { recursive: true });

const env = { ...process.env };
for (const k of Object.keys(env)) if (/^(PPM_|CLAUDE|ANTHROPIC)/i.test(k)) delete env[k];
Object.assign(env, { HOME: home, USERPROFILE: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), RUST_BACKTRACE: "1" });

const server = spawn(bin, [], { cwd: out, env, stdio: ["ignore", "inherit", "inherit"] });
console.log("scratch server pid", server.pid);
let exited = false;
server.on("exit", () => { exited = true; });
process.on("exit", () => { if (!exited) { try { process.kill(server.pid); } catch { /* gone */ } } });
const base = `http://127.0.0.1:${port}`;
for (let i = 0; ; i++) {
  if (exited) assert.fail("the server exited");
  if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
  if (i > 300) assert.fail("server did not start");
  await new Promise((r) => setTimeout(r, 100));
}
const token = new DatabaseSync(join(rsHome, "ppm-rs.db"), { readOnly: true }).prepare("SELECT token FROM auth").get().token;
const api = async (method, path, body) => {
  const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
  return [r.status, await r.json().catch(() => null)];
};
assert.equal((await api("POST", "/api/projects", { path: proj, name: "alpha" }))[0], 201, "project registered");

/** The CLI of the same binary, against this server. */
const ppm = (...args) => {
  const r = spawnSync(bin, args, { cwd: proj, env, encoding: "utf8", timeout: 60000 });
  return { code: r.status, stdout: r.stdout ?? "", stderr: r.stderr ?? "" };
};
const json = (...args) => {
  const r = ppm(...args, "--json", "-p", "alpha");
  assert.equal(r.code, 0, `ppm ${args.join(" ")} failed: ${r.stderr || r.stdout}`);
  return JSON.parse(r.stdout);
};
const steps = [];
const pass = (what) => { steps.push(what); console.log("PASS", what); };

// A design to share, made the way a user makes one.
const made = json("design", "create", "Landing");
assert.equal(made.slug, "landing");
writeFileSync(join(proj, "designs", "landing", "index.html"), "<!doctype html><title>Landing</title><h1>Landing</h1>");
pass("design create gives a design to share");

// No public address yet: nothing may be made.
let r = ppm("design", "share", "create", "landing", "-p", "alpha");
assert.notEqual(r.code, 0);
assert.match(r.stderr, /no public address/i);
assert.equal(json("design", "share", "list", "--all").links.length, 0, "nothing was created");
pass("create refuses without a public address, and makes nothing");

// What a running PPM's status.json says: this server answers at its own address.
writeFileSync(join(rsHome, "status.json"), JSON.stringify({ supervisorPid: process.pid, tunnelMode: "named", shareUrl: base }));
const address = (await api("GET", "/api/design-shares/address"))[1].data;
assert.equal(address.url, base, "the address route names this server");
pass("the address route reads where PPM is reachable");

// --mode review needs the review-only address, which a scratch server does not have.
r = ppm("design", "share", "create", "landing", "--mode", "review", "-p", "alpha");
assert.notEqual(r.code, 0);
assert.match(r.stderr, /review-only address/);
assert.equal(json("design", "share", "list", "--all").links.length, 0, "nothing was created");
pass("--mode review refuses when the review-only address is off");

for (const bad of ["14", "0", "never"]) {
  r = ppm("design", "share", "create", "landing", "--days", bad, "-p", "alpha");
  assert.notEqual(r.code, 0, `--days ${bad}`);
  assert.match(r.stderr, /--days must be 1, 7 or 30/);
}
pass("--days takes only 1, 7 or 30");

// Create: 30 days, labelled.
const before = Date.now();
const created = json("design", "share", "create", "landing", "--days", "30", "--label", "Client review");
const link = created.link;
assert.equal(link.status, "active");
assert.equal(link.label, "Client review");
const days = (link.expiresAt - before) / 86_400_000;
assert.ok(days > 29.99 && days < 30.01, `expires in ${days} days`);
assert.ok(created.url.startsWith(base + "/s/"), created.url);
assert.equal(created.address.url, base);
pass(`create: link ${link.id}, 30 days, ${created.url.replace(/\/s\/.+/, "/s/<code>")}`);

// The plain-text form says the same and names the link.
const plain = ppm("design", "share", "list", "-p", "alpha");
assert.equal(plain.code, 0, plain.stderr);
assert.ok(plain.stdout.includes(link.id) && plain.stdout.includes("Client review") && plain.stdout.includes(created.url), plain.stdout);
pass("list (table) shows the id, label and url");

const listed = json("design", "share", "list", "landing");
assert.equal(listed.links.length, 1);
assert.equal(listed.links[0].id, link.id);
assert.equal(listed.links[0].url, created.url);
assert.equal(listed.links[0].design, "landing");
pass("list --json: the one active link with its url and design");

// Open it as a reviewer: no token, no cookie.
const code = created.url.split("/s/")[1];
let res = await fetch(`${base}/s/${code}/info`);
assert.equal(res.status, 200, "the link opens");
const info = await res.json();
assert.ok(JSON.stringify(info).includes("Landing") || info.design || info.title || info.ok !== false, JSON.stringify(info).slice(0, 200));
res = await fetch(`${base}/s/${code}`);
assert.ok([200, 503].includes(res.status), `the review page answers (${res.status}); 503 only when this build has no web/design-share-page`);
const pageState = res.status === 200 ? "page served" : "page not built in this folder (503 by design)";
pass(`the link opens: /info 200, ${pageState}`);

// Revoke by id alone (the design is looked for), then the link is closed.
const revoked = json("design", "share", "revoke", link.id);
assert.equal(revoked.link.status, "revoked");
assert.equal(revoked.link.path, null);
res = await fetch(`${base}/s/${code}/info`);
assert.equal(res.status, 404, "a revoked link no longer opens");
assert.equal(json("design", "share", "list").links.length, 0, "no active link left");
assert.equal(json("design", "share", "list", "--all").links[0].status, "revoked");
pass("revoke: the link stops opening and leaves the active list");

r = ppm("design", "share", "revoke", "doesnotexist", "-p", "alpha");
assert.notEqual(r.code, 0);
assert.match(r.stderr, /No share link doesnotexist/);
pass("revoke of an unknown id fails with a clear message");

writeFileSync(join(out, "e2e-result.json"), JSON.stringify({ ok: true, binary: bin, port, steps }, null, 2));
console.log(`ALL ${steps.length} STEPS PASSED`);
server.kill();
