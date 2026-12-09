// Runs inside npm-install-runtime.sh's sandbox, against the installed `ppm` started from /scratch/elsewhere.
import { Database } from "bun:sqlite";
import { existsSync, mkdirSync, readdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";

const fail = (msg, extra) => {
  console.error(`FAIL: ${msg}`, extra ?? "");
  process.exit(1);
};
const base = `http://127.0.0.1:${process.env.PPM_PORT}`;
const pkg = realpathSync("/scratch/prefix/lib/node_modules");
const mainDir = `${pkg}/${process.env.PPM_NPM_NAME}`;
// `npm install -g <name>` nests the platform package and the SDK under the main package.
// A scoped name (`@hienlh/ppm-linux-x64`) sits one folder deeper, under its scope.
const nested = (existsSync(`${mainDir}/node_modules`) ? readdirSync(`${mainDir}/node_modules`) : []).flatMap((n) =>
  n.startsWith("@") ? readdirSync(`${mainDir}/node_modules/${n}`).map((m) => `${n}/${m}`) : [n],
);
const platformDir = nested.map((n) => `${mainDir}/node_modules/${n}`).find((d) => /-(linux|darwin|win32)-(x64|arm64)$/.test(d));
if (!platformDir) fail("no platform package installed under the main package", nested);
const sdkPackage = JSON.parse(readFileSync(`${mainDir}/node_modules/@anthropic-ai/claude-agent-sdk/package.json`, "utf8"));
console.log(`installed ${platformDir} and ${sdkPackage.name}@${sdkPackage.version} under ${mainDir}`);

// 1. The web UI is the one the package shipped, served though the working directory has no dist/web.
const shell = await fetch(`${base}/`);
const shipped = readFileSync(`${platformDir}/web/index.html`, "utf8");
const served = await shell.text();
if (shell.status !== 200 || served !== shipped) fail(`GET / did not serve the shipped web/index.html (HTTP ${shell.status})`);
const asset = served.match(/\/assets\/[^"']+\.js/)?.[0];
if (asset) {
  const r = await fetch(`${base}${asset}`);
  if (r.status !== 200 || !(r.headers.get("content-type") ?? "").includes("javascript")) fail(`asset ${asset}: HTTP ${r.status}`);
}
console.log("PASS the installed ppm serves its own web UI from outside the package");

// 2. The extension host and Git Graph run from the package's app/.
const db = new Database("/scratch/home/ppm-rs/ppm-rs.db", { readonly: true });
const token = db.query("SELECT token FROM auth").get()?.token;
db.close();
if (!token) fail("no token in the scratch database");
const auth = { Authorization: `Bearer ${token}`, "Content-Type": "application/json" };
const created = await fetch(`${base}/api/projects`, { method: "POST", headers: auth, body: JSON.stringify({ name: "graph", path: "/scratch/graph" }) });
if (created.status !== 201) fail(`POST /api/projects: HTTP ${created.status}`, await created.text());

const socket = new WebSocket(`${base.replace("http:", "ws:")}/ws/extensions?token=${encodeURIComponent(token)}`);
const frames = [];
socket.onmessage = (e) => frames.push(JSON.parse(e.data));
await new Promise((resolve, reject) => { socket.onopen = resolve; socket.onerror = reject; });
const send = (msg) => socket.send(JSON.stringify(msg));
async function take(type) {
  for (let i = 0; i < 300; i++) {
    const at = frames.findIndex((f) => f.type === type);
    if (at >= 0) return frames.splice(at, 1)[0];
    await Bun.sleep(50);
  }
  fail(`no ${type}; frames: ${frames.map((f) => `${f.type} ${f.message ?? ""}`).join(", ")}`);
}
send({ type: "ready" });
await take("client:hello");
const { contributions, activationErrors } = await take("contributions:update");
if (activationErrors !== undefined) fail("activation errors", activationErrors);
if (!contributions.commands.some((c) => c.command === "git-graph.view")) fail("git-graph.view not contributed", contributions.commands);
send({ type: "command:execute", command: "git-graph.view", args: ["/scratch/graph"] });
const panel = await take("webview:create");
if (panel.viewType !== "git-graph.view") fail("wrong panel", panel);
const html = await take("webview:html");
if (html.panelId !== panel.panelId || html.html.length < 1000) fail("Git Graph rendered no webview");
socket.close();

const hosts = readdirSync("/proc").filter((p) => /^\d+$/.test(p)).map((p) => {
  try { return readFileSync(`/proc/${p}/cmdline`, "utf8").split("\0"); } catch { return []; }
}).filter((argv) => argv.some((a) => a.endsWith("/scripts/extension-host/main.js")));
if (hosts.length !== 1 || !hosts[0].some((a) => a === `${platformDir}/app/scripts/extension-host/main.js`)) {
  fail("the extension host did not run from the installed app/", hosts);
}
console.log("PASS Git Graph activates from the installed app/ and opens its view");

// 2b. Claude's SDK host (sdk-host.md, step 8): the server (started with the switch on) runs it from the installed
// app/, it loads the SDK npm put under the main package, and `ppm chat list` from an unrelated folder lists through it.
const sdkHosts = () => readdirSync("/proc").filter((p) => /^\d+$/.test(p)).map((p) => {
  try { return readFileSync(`/proc/${p}/cmdline`, "utf8").split("\0"); } catch { return []; }
}).filter((argv) => argv.some((a) => a.endsWith("/scripts/sdk-host/main.js")));
// A host whose `hello` failed (no SDK, an old Bun) is killed at once; one still running after this has passed it.
await Bun.sleep(3000);
const serverHosts = sdkHosts();
if (serverHosts.length !== 1 || !serverHosts[0].includes(`${platformDir}/app/scripts/sdk-host/main.js`)) {
  fail("the server's SDK host is not running from the installed app/", serverHosts);
}
const session = "00000000-0000-4000-8000-00000000c1a0";
mkdirSync("/scratch/home/.claude/projects/-scratch-proj", { recursive: true });
writeFileSync(
  `/scratch/home/.claude/projects/-scratch-proj/${session}.jsonl`,
  `${JSON.stringify({ type: "user", uuid: crypto.randomUUID(), timestamp: "2026-12-01T10:00:00.000Z", sessionId: session, cwd: "/scratch/proj", message: { role: "user", content: "Hello from the install test" } })}\n`,
);
const listed = Bun.spawnSync(["ppm", "chat", "list"], { cwd: "/scratch/elsewhere", env: { ...process.env, PPM_RS_CLAUDE_SDK_HOST: "1" } });
const out = listed.stdout.toString();
const err = listed.stderr.toString();
if (listed.exitCode !== 0 || !out.includes("Hello from the install test") || /WARN|unavailable/i.test(err)) {
  fail("ppm chat list did not list through the installed SDK host", { exitCode: listed.exitCode, out, err });
}
if (!existsSync("/scratch/home/ppm-rs/sdk-host-cli/sdk-host/bunfig.toml")) fail("the CLI started no SDK host of its own");
console.log("PASS the SDK host runs from the installed app/ with the npm-installed SDK; ppm chat list goes through it");

// 3. A released build reads its own package and nothing else, however it is started: PPM_RS_TEST_NPM_PACKAGE is set
// and every HTTPS request goes through this recorder, which answers none of them. The check asks registry.npmjs.org
// only, finds nothing, and the upgrade stops there, before any download or install.
const asked = [];
const recorder = Bun.listen({
  hostname: "127.0.0.1",
  port: Number(process.env.PROXY_PORT),
  socket: {
    data(s, chunk) {
      asked.push(chunk.toString().split("\r\n")[0]);
      s.end();
    },
  },
});
const check = await fetch(`${base}/api/upgrade?refresh=1`, { headers: auth });
const status = await check.json();
const answer = status.data ?? status;
if (check.status !== 200 || answer.availableVersion !== null) fail("the update check found something", status);
if (answer.installMethod !== "npm") fail("an npm install does not say so", answer);
const applied = await fetch(`${base}/api/upgrade/apply`, { method: "POST", headers: auth });
const refusal = await applied.json();
if (applied.status === 200 || refusal.error !== "Already on latest version") fail("the upgrade went past the check", refusal);
await Bun.sleep(200);
recorder.stop(true);
if (asked.length === 0) fail("the update check asked nothing");
const elsewhere = asked.filter((line) => !line.startsWith("CONNECT registry.npmjs.org:443 "));
if (elsewhere.length) fail("the server reached past registry.npmjs.org", elsewhere);
console.log(`PASS a released build asks only registry.npmjs.org (${asked.length} connection(s)), even with PPM_RS_TEST_NPM_PACKAGE set`);
