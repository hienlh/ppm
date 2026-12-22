// End-to-end check of `find_references` (ppm/245) in a real browser against a scratch ppm-rs server, with the real Claude
// CLI driven by the scripted fake Anthropic API (no account is spent):
//   1. the tool is off until its switch is set: a new install's chat is not offered it;
//   2. switched on, a chat's call answers from the fixture's own TypeScript and its card reads the counts;
//   3. another chat asks about the same checkout: the same process answers, and it sees a file edited in between;
//   4. a folder outside the project is refused, and the card says why;
//   5. the cards on a 390px phone;
//   6. a server told to stop leaves no process behind.
// Screenshots go to the out dir (desktop and phone).
//
//   PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<dist/web> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> \
//   CLAUDE_CLI=<claude> PORT=<free odd port> node tests/e2e/find-references-e2e.mjs <out dir>
//
// Run it under `env -i` (XDG_RUNTIME_DIR kept, so the process gets its systemd scope) and inside a scope of its own; the
// scratch home is the out dir. Linux only: it reads /proc. Needs Node 22.13+.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, readFileSync, readdirSync, realpathSync, symlinkSync, writeFileSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const repo = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const home = join(out, "home"), rsHome = join(out, "rust"), app = join(out, "shop"), bin = join(out, "bin");
for (const d of [home, rsHome, join(app, "src"), join(app, "node_modules"), bin]) mkdirSync(d, { recursive: true });
copyFileSync(need("PPM_RS_BINARY"), join(bin, "ppm-server"));
chmodSync(join(bin, "ppm-server"), 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"));
execFileSync("cp", ["-r", realpathSync(join(repo, "node_modules/typescript")), join(app, "node_modules/typescript")]);
execFileSync("git", ["init", "-q", app]);
writeFileSync(join(app, ".gitignore"), "node_modules\n");
writeFileSync(join(app, "tsconfig.json"), JSON.stringify({ compilerOptions: { strict: true, module: "esnext", moduleResolution: "bundler" }, include: ["src"] }));
writeFileSync(join(app, "src/invoice.ts"), "export class Invoice {\n  pay(amount: number) { return amount; }\n}\nexport class Refund {\n  pay(amount: number) { return -amount; }\n}\n");
writeFileSync(join(app, "src/checkout.ts"), 'import { Invoice, Refund } from "./invoice";\nexport function checkout() { return new Invoice().pay(10); }\nexport const undo = () => new Refund().pay(10);\n');
writeFileSync(join(app, "src/invoice.test.ts"), 'import { Invoice } from "./invoice";\nnew Invoice().pay(1);\n');

const children = [];
const stop = () => { for (const c of children) { try { process.kill(c.pid, "SIGTERM"); } catch { /* gone */ } } };
process.on("exit", stop);

const fake = spawn("bun", ["-e", `
  const {startBashScriptApi}=await import(${JSON.stringify(join(repo, "tests/e2e/fixtures/bash-script-anthropic-api.ts"))});
  const a=startBashScriptApi();
  const side=Bun.serve({hostname:"127.0.0.1",port:0,fetch:()=>Response.json({
    tools:a.requests.map((r)=>r.tools),results:a.requests.flatMap((r)=>r.results.map((x)=>x.text))})});
  console.log(a.url+" "+side.url.href);`], { stdio: ["ignore", "pipe", "inherit"] });
children.push(fake);
const [apiUrl, sideUrl] = await new Promise((ok, no) => {
  let buf = "";
  fake.stdout.on("data", (d) => { buf += d; if (buf.includes("\n")) ok(buf.trim().split("\n")[0].split(" ")); });
  fake.on("exit", () => no(Error("fake API exited")));
});
const side = async () => (await fetch(sideUrl)).json();

const env = {
  HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8",
  PATH: [dirname(process.execPath), "/usr/bin", "/bin"].join(":"),
  PPM_RS_CLAUDE_CLI: need("CLAUDE_CLI"), ...(process.env.XDG_RUNTIME_DIR && { XDG_RUNTIME_DIR: process.env.XDG_RUNTIME_DIR }),
  ANTHROPIC_BASE_URL: apiUrl, ANTHROPIC_API_KEY: "fixture-only-key", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
};
const server = spawn(join(bin, "ppm-server"), [], { cwd: out, env, stdio: ["ignore", "inherit", "inherit"] });
children.push(server);
const base = "http://127.0.0.1:" + port;
for (let i = 0; ; i++) {
  if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
  if (i > 300) assert.fail("server did not start");
  await new Promise((r) => setTimeout(r, 100));
}
const token = new DatabaseSync(join(rsHome, "ppm-rs.db"), { readOnly: true }).prepare("SELECT token FROM auth").get().token;
const call = async (method, path, body) => {
  const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
  return [r.status, await r.json().catch(() => null)];
};
/** The processes that answer for the fixture: node ones naming its folder, by the server that started them. */
const workers = () => readdirSync("/proc").filter((p) => /^\d+$/.test(p)).filter((p) => {
  try {
    const args = readFileSync(`/proc/${p}/cmdline`, "utf8").split("\0");
    return args.includes("--permission") && args.includes(app);
  } catch { return false; }
});

assert.equal((await call("POST", "/api/projects", { path: app, name: "shop" }))[0], 201);
for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) {
  await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
}
const chat = async (title) => {
  const [status, body] = await call("POST", "/api/project/shop/chat/sessions", { providerId: "claude", title });
  assert.equal(status, 201, JSON.stringify(body));
  return `${base}/project/shop/chat/claude/${body.data.id}`;
};

const browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
const open = async (url, viewport, extra = {}) => {
  const ctx = await browser.newContext({ viewport, ...extra });
  await ctx.addInitScript((t) => {
    try {
      localStorage.setItem("ppm-auth-token", t);
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
    } catch { /* opaque origin */ }
  }, token);
  const pg = await ctx.newPage();
  pg.on("pageerror", (e) => console.log("[page error]", e.message));
  await pg.goto(url);
  await composer(pg).waitFor({ timeout: 30000 });
  return pg;
};
const composer = (pg) => pg.locator('textarea[aria-label="Message"]:visible');
const waitFor = async (what, fn, ms = 60000) => {
  for (const until = Date.now() + ms; Date.now() < until;) {
    if (await fn()) return;
    await new Promise((r) => setTimeout(r, 200));
  }
  assert.fail("timed out: " + what);
};
const cards = (pg) => pg.locator("[data-ppm-tool-summary]").allInnerTexts().then((all) => all.map((t) => t.replace(/\s+/g, " ").trim()));
// The scratch home has no extension host, so its "failed to activate" toast would sit over every picture.
const shot = (page, name) => page.screenshot({ path: join(out, name), style: "[data-sonner-toaster]{display:none !important}" });
const ask = async (pg, ...asks) => {
  await composer(pg).click();
  await composer(pg).fill(`TABTOOL: ${JSON.stringify(asks.map((a) => ["find_references", a]))}\nECHO: Looked it up.`);
  await composer(pg).press("Enter");
};
const lastAnswer = async () => (await side()).results.at(-1) ?? "";

// 1. Off until the switch is set.
{
  const pg = await open(await chat("Before the switch"), { width: 1200, height: 800 });
  await composer(pg).fill("ECHO: hello");
  await composer(pg).press("Enter");
  await waitFor("a turn ran", async () => (await side()).tools.some((t) => t.length > 0));
  assert.ok(!(await side()).tools.flat().includes("mcp__ppm-tabs__find_references"), "not offered while its question is unanswered");
  await pg.context().close();
  assert.equal(workers().length, 0);
  console.log("PASS off by default");
}
assert.equal((await call("PUT", "/api/settings/ai", { ppm_tools: { find_references: true } }))[0], 200);

// 2. A chat asks.
const first = await chat("Who pays invoices");
const pg = await open(first, { width: 1440, height: 900 });
await ask(pg, { folder: app, symbol: "Invoice.pay" });
await waitFor("the card reads the counts", async () => (await cards(pg)).includes("Found references Invoice.pay · shop · 2 uses, 1 in tests"));
const said = await lastAnswer();
for (const line of ["src/invoice.ts:2", "src/checkout.ts:2", "src/invoice.test.ts:2", "Search with rg too"]) assert.ok(said.includes(line), said);
assert.ok(!said.includes("src/checkout.ts:3"), "Refund.pay is another method: " + said);
const [pid, ...more] = workers();
assert.ok(pid && more.length === 0, "one process");
console.log("PASS a chat's answer and card");

// 3. Another chat, the same process, a file edited in between.
writeFileSync(join(app, "src/checkout.ts"), 'import { Invoice } from "./invoice";\n\nexport function checkout() { return new Invoice().pay(10); }\nexport const twice = () => new Invoice().pay(20);\n');
const pg2 = await open(await chat("Another chat"), { width: 1200, height: 800 });
await ask(pg2, { folder: join(app, "src"), symbol: "Invoice.pay" });
await waitFor("the second chat's card reads the edited file", async () => (await cards(pg2)).includes("Found references Invoice.pay · src · 3 uses, 1 in tests"));
assert.ok((await lastAnswer()).includes("src/checkout.ts:4"));
assert.deepEqual(workers(), [pid], "both chats use the one process");
console.log("PASS one process for two chats, and the edited file");

// 4. Refused outside the project.
await ask(pg, { folder: repo, symbol: "Invoice.pay" }, { folder: app, symbol: "Invoice.payAll" });
await waitFor("both cards are there", async () => (await cards(pg)).length === 3 && (await lastAnswer()).includes("does not declare that member"));
assert.ok((await side()).results.some((r) => /project/i.test(r) && r.startsWith("Refused")), "the refusal names the reason");
await waitFor("the failed card says why", async () => (await pg.locator("body").innerText()).includes("payAll in " + app + ": found, but it does not declare"));
await waitFor("the turn ended", async () => !(await pg.locator('[aria-label="Stop response"]').isVisible().catch(() => false)));
await shot(pg, "desktop-cards.png");
await pg.locator("[data-ppm-tool-summary]").first().click();
await pg.waitForTimeout(400);
await shot(pg, "desktop-card-open.png");
console.log("PASS refusals");

// 5. The phone.
const phone = await open(first, { width: 390, height: 844 }, { isMobile: true, hasTouch: true, deviceScaleFactor: 3 });
await waitFor("the phone shows the cards", async () => (await cards(phone)).length === 3);
assert.ok(await phone.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), "nothing overflows the phone's width");
await shot(phone, "phone-cards.png");
console.log("PASS phone");

// 6. Stop.
await browser.close();
assert.deepEqual(workers(), [pid]);
const gone = new Promise((ok) => server.on("exit", ok));
server.kill("SIGTERM");
await gone;
await waitFor("the process went with the server", async () => workers().length === 0, 5000);
console.log("PASS stop leaves no process");
stop();
console.log("ALL PASS");
process.exit(0);
