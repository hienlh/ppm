// Console host viewer against the REAL console host in developer mode (Windows host only).
//
// The binary runs as a normal user, prints every input instead of injecting it, and serves the
// built viewer package (`native/ppm-console-host/ui`) on http://localhost:<port> (rpId localhost).
// A small bridge (fixtures/console-host-viewer-mock/relay-pipe-bridge.ts) plays PPM's relay over
// the developer pipe. Short cases: enrol, scan, Control, H.264, quality; the relay refuses the
// administrator prompt with needs-direct.
//
//   $env:PPM_PLAYWRIGHT_MODULE = "<playwright-core>/index.mjs"; $env:PPM_PLAYWRIGHT_CHANNEL = "chrome"
//   $env:PPM_CONSOLE_HOST_EXE = "<core worktree>\native\ppm-console-host\target\release\ppm-console-host.exe"
//   node tests/e2e/console-host-binary-e2e.mjs
// Run with node, not bun (Playwright's launch hangs under Bun). Prints every PID it starts and stops
// them by PID.
import { spawn, execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

const REPO = process.cwd();
const EXE = process.env.PPM_CONSOLE_HOST_EXE;
const SHOTS = resolve(process.env.PPM_CONSOLE_HOST_SHOTS || join(REPO, "plans/reports/console-host-B-261201/binary"));
const PORT = 9444;
const BRIDGE_PORT = 5490;
const ORIGIN = `http://localhost:${PORT}`;
const { chromium } = await import(pathToFileURL(process.env.PPM_PLAYWRIGHT_MODULE).href);

mkdirSync(SHOTS, { recursive: true });
const work = mkdtempSync(join(tmpdir(), "console-host-binary-e2e-"));
const state = join(work, "state");
mkdirSync(state);
const results = [];
let failures = 0;
const log = (...a) => console.log(...a);
function check(name, pass, detail = "") {
  results.push({ name, pass });
  if (!pass) failures++;
  log(`  [${pass ? "PASS" : "FAIL"}] ${name}${detail ? ` — ${detail}` : ""}`);
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(fn, ms = 10_000, step = 100) {
  const end = Date.now() + ms;
  for (;;) {
    try { const v = await fn(); if (v) return v; } catch { /* retry */ }
    if (Date.now() > end) return null;
    await sleep(step);
  }
}

// ---- the binary -------------------------------------------------------------------------------
const events = [];
let ready = null;
const exe = spawn(EXE, ["dev", "--state", state, "--ui", join(REPO, "native/ppm-console-host/ui"), "--port", String(PORT)], { stdio: ["pipe", "pipe", "pipe"] });
log(`console host (dev) pid ${exe.pid}`);
createInterface({ input: exe.stdout }).on("line", (line) => {
  let e;
  try { e = JSON.parse(line); } catch { log(`  exe: ${line}`); return; }
  if (e.event === "ready") ready = e;
  else events.push(e);
  if (e.event === "error" || e.event === "log") log(`  exe ${e.event}: ${e.line}`);
});
createInterface({ input: exe.stderr }).on("line", (line) => log(`  exe stderr: ${line}`));
const surface = (kind) => exe.stdin.write(`surface ${kind}\n`);
const inputs = (surfaceKind, kind = "button") => events.filter((e) => e.event === "input" && e.kind === kind && (!surfaceKind || e.surface === surfaceKind)).length;

// ---- the relay stand-in page and the pipe bridge ----------------------------------------------
const relayDir = join(work, "relay");
execFileSync("bun", ["x", "vite", "build", "--logLevel", "error", "--config", "tests/e2e/fixtures/console-host-viewer-mock/relay-page/vite.relay-page.config.ts"],
  { stdio: "inherit", env: { ...process.env, PPM_RELAY_PAGE_OUT: relayDir }, shell: true });
const bridge = spawn("bun", ["tests/e2e/fixtures/console-host-viewer-mock/relay-pipe-bridge.ts"], {
  env: { ...process.env, PORT: String(BRIDGE_PORT), RELAY_PAGE_DIR: relayDir }, stdio: ["ignore", "pipe", "inherit"], shell: false,
});
log(`relay bridge pid ${bridge.pid}`);
createInterface({ input: bridge.stdout }).on("line", (line) => log(`  bridge: ${line}`));

let browser;
try {
  check("the binary starts and prints both enrolment codes", !!(await until(() => ready?.directCode && ready?.relayCode, 15_000)), ready ? `origin ${ready.origin}, rpId ${ready.rpId}` : "");
  browser = await chromium.launch({ channel: process.env.PPM_PLAYWRIGHT_CHANNEL || "chrome", headless: true });
  log(`browser pid ${browser.process?.()?.pid ?? "(not exposed)"}`);
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  const page = await context.newPage();
  const cdp = await context.newCDPSession(page);
  await cdp.send("WebAuthn.enable");
  await cdp.send("WebAuthn.addVirtualAuthenticator", {
    options: { protocol: "ctap2", transport: "internal", hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true },
  });
  const gate = (s) => until(() => page.locator(`[data-testid="console-host-gate"][data-gate-state="${s}"]`).count(), 15_000);
  const enrol = async (code) => {
    await page.locator('[data-testid="console-host-enroll-code"]').fill(code);
    await page.locator('[data-testid="console-host-enroll-submit"]').click();
    return until(() => page.locator('[data-testid="console-host-viewer"]').count(), 20_000);
  };
  const shot = (n) => page.screenshot({ path: join(SHOTS, `${n}.png`) });
  const canvas = () => page.locator('[data-testid="remote-desktop-canvas"]');
  const control = async () => {
    await page.locator('[data-testid="console-host-control-toggle"]').click();
    return until(async () => (await page.locator('[data-testid="console-host-control-toggle"]').getAttribute("aria-pressed")) === "true");
  };
  const painted = () => until(() => page.evaluate(() => {
    const c = document.querySelector('[data-testid="remote-desktop-canvas"]');
    return !!c && c.width > 0;
  }), 15_000);
  const root = (attr) => page.locator('[data-testid="console-host-viewer"]').getAttribute(attr);
  /** A small digest of the picture: two that differ prove frames keep being decoded. */
  const digest = () => page.evaluate(() => {
    const c = document.querySelector('[data-testid="remote-desktop-canvas"]');
    if (!c || !c.width) return "";
    const p = document.createElement("canvas");
    p.width = 32; p.height = 18;
    const ctx = p.getContext("2d");
    ctx.drawImage(c, 0, 0, 32, 18);
    const d = ctx.getImageData(0, 0, 32, 18).data;
    let h = 0;
    for (let i = 0; i < d.length; i += 4) h = (h * 31 + d[i] + d[i + 1] * 7 + d[i + 2] * 13) >>> 0;
    const colours = new Set();
    for (let i = 0; i < d.length; i += 4) colours.add(`${d[i] >> 4},${d[i + 1] >> 4},${d[i + 2] >> 4}`);
    return `${h}:${colours.size}`;
  });
  /** H.264 from the service, decoded by WebCodecs, still moving; the encoder named; then a quality change mid-stream. */
  async function h264Checks(label) {
    check(`${label}: the service streams H.264`, (await until(async () => (await root("data-video-codec")) === "h264", 15_000)) === true);
    check(`${label}: the first picture is a key frame`, (await root("data-first-key")) === "true");
    check(`${label}: WebCodecs decodes it`, (await until(async () => (await root("data-decoder")) === "ready", 10_000)) === true, `decoder ${await root("data-decoder")}`);
    const a = await until(async () => { const d = await digest(); return d && Number(d.split(":")[1]) > 3 ? d : null; }, 10_000);
    const b = await until(async () => { const d = await digest(); return d && d !== a ? d : null; }, 5_000);
    check(`${label}: decoded pictures keep changing`, !!a && !!b, `${a} -> ${b}`);
    const encoder = await until(() => root("data-encoder"), 8_000);
    check(`${label}: the service's stats name its encoder`, !!encoder, encoder ?? "");
    // The quality monitor: the machine's own fps and send queue, and the measured round trip.
    const statsButton = page.getByRole("button", { name: "Toggle stats overlay" });
    if (!(await page.locator('[data-testid="remote-desktop-stats-overlay"]').count())) await statsButton.click();
    const box = page.locator('[data-testid="remote-desktop-stats-overlay"]');
    const fps = await until(() => box.getAttribute("data-service-fps"), 5_000);
    const queue = await box.getAttribute("data-queue-ms");
    const rtt = await until(() => box.getAttribute("data-rtt-ms"), 8_000);
    const line = await page.locator('[data-testid="remote-desktop-stats-extra"]').innerText().catch(() => "");
    check(`${label}: the stats box shows the machine's fps, send queue and the round trip`,
      fps !== null && queue !== null && rtt !== null && Number(fps) > 0, line);
    // The box's own figures are sampled every 500 ms; let a couple of samples land first.
    await sleep(1200);
    log(`    stats box: ${(await box.innerText()).replace(/\s+/g, " ")}`);
    await page.screenshot({ path: join(SHOTS, `binary-${label}-stats.png`) });
    await statsButton.click();
    await page.locator('[data-testid="remote-desktop-settings-trigger"]').click();
    await page.locator('[data-testid="remote-desktop-quality-submenu"]').hover();
    // A click event on the item itself: where the submenu opens depends on the page around it, and
    // a pointer path through the parent menu can land on the page behind the portal.
    await page.locator('[data-testid="remote-desktop-quality-best"]').dispatchEvent("click");
    check(`${label}: a quality change mid-stream is confirmed by the service`, (await until(async () => (await root("data-quality")) === "best", 8_000)) === true, `quality ${await root("data-quality")}`);
    await page.keyboard.press("Escape").catch(() => {});
    const c = await digest();
    const d2 = await until(async () => { const d = await digest(); return d && d !== c ? d : null; }, 8_000);
    check(`${label}: pictures keep coming after the quality change`, !!d2 && (await root("data-decoder")) === "ready");
  }

  // ---- direct path ----
  log("\n=== direct path (the page the binary serves)");
  await page.goto(`${ORIGIN}/`);
  check("direct: asked for an enrolment code", !!(await gate("needs-enroll")));
  check("direct: enrolment with the printed code opens the session", !!(await enrol(ready.directCode)));
  check("direct: a picture arrives", !!(await painted()));
  await h264Checks("direct");
  await shot("direct-h264");
  const before = inputs();
  await canvas().click();
  await sleep(500);
  check("direct: view only until Control is on (no input printed)", inputs() === before);
  check("direct: Control turns on", !!(await control()));
  await canvas().click();
  check("direct: a click reaches the console (printed)", !!(await until(() => inputs() > before)));
  surface("uac");
  await until(async () => (await page.locator('[data-testid="console-host-surface"]').getAttribute("data-surface")) === "uac");
  await canvas().click();
  check("direct: an administrator prompt is clicked with no confirmation", !!(await until(() => inputs("uac") > 0)));
  surface("desktop");
  await page.reload();
  check("direct: a reload asks for a scan", !!(await gate("ready-to-scan")));
  await page.locator('[data-testid="console-host-scan"]').click();
  check("direct: the scan opens the session", !!(await until(() => page.locator('[data-testid="console-host-viewer"]').count(), 15_000)));

  // ---- relay path ----
  log("\n=== relay path (bridge to the developer pipe)");
  await page.goto(`http://localhost:${BRIDGE_PORT}/relay/`);
  check("relay: asked for a relay code", !!(await gate("needs-enroll")));
  check("relay: enrolment with the printed relay code opens the session", !!(await enrol(ready.relayCode)));
  check("relay: a picture arrives", !!(await painted()));
  await h264Checks("relay");
  await shot("relay-h264");
  check("relay: Control turns on", !!(await control()));
  const relayDesktop = inputs("desktop");
  await canvas().click();
  check("relay: the desktop is clicked without a confirmation", !!(await until(() => inputs("desktop") > relayDesktop)));
  surface("uac");
  await until(async () => (await page.locator('[data-testid="console-host-surface"]').getAttribute("data-surface")) === "uac");
  const uacBefore = inputs("uac");
  await canvas().click();
  // needs-direct now opens the panel with the ways out rather than a short notice.
  const refused = await until(async () => (await page.locator('[data-testid="console-host-escape"]').getAttribute("data-reason").catch(() => null)) === "uac", 8000);
  check("relay: the console host refuses the administrator prompt with needs-direct", !!refused);
  check("relay: the panel says why and offers Get Tailscale",
    refused ? (await page.locator('[data-testid="console-host-escape-title"]').innerText()) === "An administrator prompt (UAC) is waiting"
      && (await page.locator('[data-testid="console-host-escape-get-tailscale"]').count()) === 1 : false);
  check("relay: no fingerprint prompt", (await page.locator('[data-testid="console-host-action-confirm"]').count()) === 0);
  await shot("relay-uac-needs-direct");
  // The binary prints releases too (they always pass) without saying press or release: at most the
  // release of that click may appear, never its press.
  await sleep(800);
  check("relay: no press reached the administrator prompt", inputs("uac") - uacBefore <= 1, `${inputs("uac") - uacBefore} button events`);
} catch (e) {
  failures++;
  log(`\n[FAIL] unexpected: ${e.stack ?? e}`);
} finally {
  const tail = events.filter((e) => e.event === "error").slice(-5);
  if (tail.length) log(`exe errors: ${JSON.stringify(tail)}`);
  await browser?.close().catch(() => {});
  try { exe.stdin.write("quit\n"); } catch { /* gone */ }
  await sleep(500);
  for (const [name, p] of [["console host", exe], ["relay bridge", bridge]]) {
    if (p.exitCode === null) { try { process.kill(p.pid); } catch { /* gone */ } }
    log(`stopped ${name} pid ${p.pid}`);
  }
  try { rmSync(work, { recursive: true, force: true }); } catch { /* temp */ }
}

log(`\n${results.filter((r) => r.pass).length} passed, ${failures} failed`);
process.exit(failures ? 1 : 0);
