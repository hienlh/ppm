// The relay path end to end through PPM itself, on Windows: the Console Host in developer mode
// (A's binary, input printed instead of injected), a real PPM server (`fixtures/console-host-ppm-server.ts`,
// isolated PPM_HOME and home, authentication on with a throwaway token) whose /ws/console-host-relay
// carries the bytes to the binary's relay pipe, and PPM's own relay viewer (`ConsoleHostRelayView`,
// served alone by `fixtures/console-host-relay-page`) in Chromium with a virtual authenticator.
// At 1440 and at a 390 phone: enrol with a relay code, H.264 decoded and moving, the stats box,
// Control, a desktop click reaching the console, the administrator prompt refused with needs-direct
// and explained in the viewer's panel, whose way out is the service's own page over Tailscale.
// Waiting at "Enrol this device" longer than the service keeps an unanswered challenge (60 s): the
// gate stays, and the code still enrols. With focus in the viewer (controlling on desktop, the
// keyboard field on a phone), Ctrl+N goes to the machine and not to PPM's own shortcuts.
//
//   $env:PPM_PLAYWRIGHT_MODULE = "<playwright-core>/index.mjs"; $env:PPM_PLAYWRIGHT_CHANNEL = "chrome"
//   $env:PPM_CONSOLE_HOST_EXE = "<core worktree>\native\ppm-console-host\target\dist-<commit>\ppm-console-host.exe"
//   node tests/e2e/console-host-relay-through-ppm-e2e.mjs
import { spawn, execFileSync } from "node:child_process";
import { createInterface } from "node:readline";
import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:net";
import { homedir, tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { randomBytes } from "node:crypto";

const REPO = process.cwd();
const EXE = process.env.PPM_CONSOLE_HOST_EXE;
if (process.platform !== "win32" || !EXE) throw new Error("Windows only; set PPM_CONSOLE_HOST_EXE");
const SHOTS = resolve(process.env.PPM_CONSOLE_HOST_SHOTS || join(REPO, "plans/reports/console-host-C-261201/relay"));
const { chromium } = await import(pathToFileURL(process.env.PPM_PLAYWRIGHT_MODULE).href);
mkdirSync(SHOTS, { recursive: true });

const freePort = () => new Promise((done) => { const s = createServer(); s.listen(0, "127.0.0.1", () => { const p = s.address().port; s.close(() => done(p)); }); });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(fn, ms = 10_000, step = 100) {
  const end = Date.now() + ms;
  for (;;) {
    try { const v = await fn(); if (v) return v; } catch { /* retry */ }
    if (Date.now() > end) return null;
    await sleep(step);
  }
}
const results = [];
let failures = 0;
function check(name, pass, detail = "") {
  results.push({ name, pass });
  if (!pass) failures++;
  console.log(`  [${pass ? "PASS" : "FAIL"}] ${name}${detail ? ` — ${detail}` : ""}`);
}

const work = mkdtempSync(join(tmpdir(), "ppm-ch-relay-ppm-"));
const ppmHome = join(work, "ppm"), home = join(work, "home"), state = join(work, "state"), pageDir = join(work, "page");
for (const d of [ppmHome, home, state]) mkdirSync(d);
const pipePrefix = `\\\\.\\pipe\\ppm-e2e-ch-${process.pid}`;
const devPort = await freePort(), apiPort = await freePort();
const token = randomBytes(24).toString("hex");

// ---- the Console Host, developer mode ---------------------------------------------------------
const events = [];
let ready = null;
const exe = spawn(EXE, ["dev", "--state", state, "--port", String(devPort), "--pipe", `${pipePrefix}-relay`], { stdio: ["pipe", "pipe", "pipe"] });
console.log(`console host (dev) pid ${exe.pid}`);
createInterface({ input: exe.stdout }).on("line", (line) => {
  let e; try { e = JSON.parse(line); } catch { return; }
  if (e.event === "ready") ready = e; else events.push(e);
  if (e.event === "error") console.log(`  exe error: ${e.line}`);
});
const surface = (kind) => exe.stdin.write(`surface ${kind}\n`);
const inputs = (s, kind = "button") => events.filter((e) => e.event === "input" && e.kind === kind && (!s || e.surface === s)).length;
const newRelayCode = async () => {
  const before = events.filter((e) => e.event === "code").length;
  exe.stdin.write("code relay\n");
  const e = await until(() => events.filter((x) => x.event === "code")[before], 5_000);
  return e?.code ?? null;
};

// ---- PPM: the relay page, then the server --------------------------------------------------------
execFileSync("bun", ["x", "vite", "build", "--logLevel", "error", "--config", "tests/e2e/fixtures/console-host-relay-page/vite.relay-through-ppm.config.ts"],
  { stdio: "inherit", env: { ...process.env, PPM_RELAY_PAGE_OUT: pageDir }, shell: true });
const relayLog = [];
const ppm = spawn("bun", ["tests/e2e/fixtures/console-host-ppm-server.ts"], {
  env: {
    ...process.env, PPM_HOME: ppmHome, HOME: home, USERPROFILE: home, PPM_HTML_TEST_REAL_HOME: homedir(),
    PPM_HTML_TEST_PORT: String(apiPort), PPM_CH_TEST_TOKEN: token, PPM_CH_EXTERNAL_PIPES: pipePrefix,
    PPM_CH_RELAY_PAGE_DIR: pageDir, PPM_ALLOW_PROD_DB: "",
  },
  stdio: ["ignore", "pipe", "pipe"],
});
console.log(`PPM pid ${ppm.pid}`);
for (const stream of [ppm.stdout, ppm.stderr]) {
  createInterface({ input: stream }).on("line", (line) => { if (line.includes("[console-host-relay]")) relayLog.push(line); });
}

let browser;
try {
  check("the binary starts in developer mode", !!(await until(() => ready?.relayCode, 15_000)), ready ? `rpId ${ready.rpId}, pipe ${ready.pipe}` : "");
  check("PPM is up", !!(await until(async () => (await fetch(`http://127.0.0.1:${apiPort}/api/health`)).ok, 30_000)));
  browser = await chromium.launch({ channel: process.env.PPM_PLAYWRIGHT_CHANNEL || "chrome", headless: true });

  async function run({ width, height, mobile, code, idleAtGateMs = 0 }) {
    const label = `${width}px`;
    const context = await browser.newContext({ viewport: { width, height }, isMobile: mobile, hasTouch: mobile });
    await context.addInitScript(`try { localStorage.setItem("ppm-auth-token", ${JSON.stringify(token)}); } catch {}`);
    const page = await context.newPage();
    const cdp = await context.newCDPSession(page);
    await cdp.send("WebAuthn.enable");
    await cdp.send("WebAuthn.addVirtualAuthenticator", {
      options: { protocol: "ctap2", transport: "internal", hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true },
    });
    const root = (attr) => page.locator('[data-testid="console-host-viewer"]').getAttribute(attr);
    const canvas = () => page.locator('[data-testid="remote-desktop-canvas"]');
    try {
      // localhost, not 127.0.0.1: the developer-mode service enrols relay passkeys on rpId localhost.
      await page.goto(`http://localhost:${apiPort}/relay/`);
      check(`${label} relay through PPM: asked for a relay code`,
        !!(await until(() => page.locator('[data-testid="console-host-gate"][data-gate-state="needs-enroll"]').count(), 15_000)));
      if (idleAtGateMs) {
        // Stand at the enrol screen past the service's 60 s challenge, reading the gate each second.
        const closedBefore = relayLog.filter((l) => l.includes("the service closed the pipe")).length;
        const seen = new Set();
        for (let waited = 0; waited < idleAtGateMs; waited += 1000) {
          seen.add(await page.locator('[data-testid="console-host-gate"]').getAttribute("data-gate-state").catch(() => "gone"));
          await sleep(1000);
        }
        const dropped = relayLog.filter((l) => l.includes("the service closed the pipe")).length - closedBefore;
        check(`${label} the service dropped the idle handshake while the person waited`, dropped >= 1, `${dropped} drop(s) in ${idleAtGateMs / 1000} s`);
        check(`${label} the enrol screen stayed as it was the whole time`, seen.size === 1 && seen.has("needs-enroll"), [...seen].join(", "));
        await page.screenshot({ path: join(SHOTS, `relay-through-ppm-enrol-after-idle-${width}.png`) });
      }
      await page.locator('[data-testid="console-host-enroll-code"]').fill(code);
      await page.locator('[data-testid="console-host-enroll-submit"]').click();
      check(`${label} enrolment with the relay code opens a session through PPM's relay`,
        !!(await until(() => page.locator('[data-testid="console-host-viewer"]').count(), 20_000)));
      check(`${label} the service streams H.264 through PPM`, (await until(async () => (await root("data-video-codec")) === "h264", 15_000)) === true);
      check(`${label} WebCodecs decodes it`, (await until(async () => (await root("data-decoder")) === "ready", 10_000)) === true);
      await sleep(1500);
      await page.screenshot({ path: join(SHOTS, `relay-through-ppm-${width}.png`) });

      if (!mobile) {
        const statsButton = page.getByRole("button", { name: "Toggle stats overlay" });
        if (!(await page.locator('[data-testid="remote-desktop-stats-overlay"]').count())) await statsButton.click();
        const box = page.locator('[data-testid="remote-desktop-stats-overlay"]');
        const fps = await until(async () => { const v = await box.getAttribute("data-service-fps"); return v && Number(v) > 0 ? v : null; }, 8_000);
        const rtt = await until(() => box.getAttribute("data-rtt-ms"), 8_000);
        check(`${label} the stats box shows the machine's fps and the round trip`, !!fps && rtt !== null, `fps ${fps}, rtt ${rtt} ms`);
        await sleep(1200);
        await page.screenshot({ path: join(SHOTS, `relay-through-ppm-stats-${width}.png`) });
        await statsButton.click();

        await page.locator('[data-testid="console-host-control-toggle"]').click();
        check(`${label} Control turns on`, (await until(async () => (await page.locator('[data-testid="console-host-control-toggle"]').getAttribute("aria-pressed")) === "true")) === true);
        const desktopBefore = inputs("desktop");
        await canvas().click();
        check(`${label} a desktop click goes through PPM to the console`, !!(await until(() => inputs("desktop") > desktopBefore)));
        // Ctrl+N while controlling: four key events reach the machine, PPM's "new file" does not run.
        const keysBefore = inputs("desktop", "key");
        await canvas().focus();
        await page.keyboard.press("Control+KeyN");
        check(`${label} Ctrl+N while controlling reaches the machine`, !!(await until(() => inputs("desktop", "key") >= keysBefore + 4)), `${inputs("desktop", "key") - keysBefore} key events`);
        await sleep(300);
        check(`${label} ... and does not run PPM's own shortcut`, (await page.evaluate(() => window.__ppmNewFileCalls)) === 0);
        // Control: the same keys with focus outside the viewer are PPM's.
        await page.evaluate(() => { document.activeElement?.blur?.(); });
        await page.keyboard.press("Control+KeyN");
        check(`${label} control: outside the viewer Ctrl+N is PPM's "new file"`, (await until(() => page.evaluate(() => window.__ppmNewFileCalls === 1), 3_000)) === true);
        surface("uac");
        await until(async () => (await page.locator('[data-testid="console-host-surface"]').getAttribute("data-surface")) === "uac");
        const uacBefore = inputs("uac");
        await canvas().click();
        const refused = await until(() => page.locator('[data-testid="console-host-escape"][data-reason="uac"]').count(), 8_000);
        check(`${label} the administrator prompt is refused with needs-direct, explained in the viewer's panel`, !!refused);
        const wayOut = await page.locator('[data-testid="console-host-escape-open-tailscale"]').getAttribute("href").catch(() => null);
        check(`${label} the panel offers the service's page over Tailscale`, !!wayOut && wayOut.startsWith("https://console-host-e2e.example.ts.net:8444"), String(wayOut));
        await page.screenshot({ path: join(SHOTS, `relay-through-ppm-uac-${width}.png`) });
        await sleep(800);
        check(`${label} no press reached the administrator prompt`, inputs("uac") - uacBefore <= 1, `${inputs("uac") - uacBefore} button events`);
        surface("desktop");
      } else {
        // The phone's keyboard field is where a typed key starts there: inside the viewer, so it is the machine's.
        const field = page.locator('[data-testid="remote-desktop-virtual-keyboard-input"]');
        await field.focus();
        await page.keyboard.press("Control+KeyN");
        await sleep(300);
        check(`${label} Ctrl+N with focus in the phone viewer does not run PPM's own shortcut`, (await page.evaluate(() => window.__ppmNewFileCalls)) === 0);
        await page.evaluate(() => { document.activeElement?.blur?.(); });
        await page.keyboard.press("Control+KeyN");
        check(`${label} control: outside the viewer Ctrl+N is PPM's "new file"`, (await until(() => page.evaluate(() => window.__ppmNewFileCalls === 1), 3_000)) === true);
      }
    } finally {
      await context.close();
    }
  }

  await run({ width: 1440, height: 900, mobile: false, code: ready.relayCode, idleAtGateMs: 75_000 });
  const phoneCode = await newRelayCode();
  check("a second relay code for the phone", !!phoneCode);
  await run({ width: 390, height: 844, mobile: true, code: phoneCode });

  await sleep(500);
  const carried = relayLog.filter((l) => /closed .* after \d+ B to the service, \d+ B to the viewer/.test(l));
  check("PPM's relay carried both sessions and logged only sizes", carried.length >= 2 && carried.every((l) => !/[{"]/.test(l.split("after")[1] ?? "")), carried.slice(-2).join(" | "));
} catch (e) {
  failures++;
  console.log(`\n[FAIL] unexpected: ${e.stack ?? e}`);
} finally {
  await browser?.close().catch(() => {});
  try { exe.stdin.write("quit\n"); } catch { /* gone */ }
  try { await fetch(`http://127.0.0.1:${apiPort}/__html-test/shutdown`, { method: "POST" }); } catch { /* gone */ }
  await sleep(800);
  for (const [name, p] of [["console host", exe], ["PPM", ppm]]) {
    if (p.exitCode === null) { try { process.kill(p.pid); } catch { /* gone */ } console.log(`killed ${name} pid ${p.pid}`); }
    else console.log(`${name} pid ${p.pid} exited ${p.exitCode}`);
  }
  try { rmSync(work, { recursive: true, force: true }); } catch { /* temp */ }
}
console.log(`\n${results.filter((r) => r.pass).length} passed, ${failures} failed; screenshots in ${SHOTS}`);
process.exit(failures ? 1 : 0);
