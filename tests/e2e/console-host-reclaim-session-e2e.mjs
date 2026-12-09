// Console host viewer â€” "Bring the session back to this screen", in real Chromium with its virtual
// authenticator, against the TypeScript console host (tests/e2e/fixtures/console-host-viewer-mock/).
//
// The case it covers (ppm/204, 08/12): a Remote Desktop (RDP) connection took the signed-in user's
// Windows session off the machine's screen, so nobody is signed in at the console and the relay
// refuses before any sign-in with `bye{no-console-user}`. The relay now says what the user could
// bring back, and the viewer offers it.
//
// What it proves, on a desktop (1440Ã—900) and a phone (390Ã—844, touch):
//   offer       â€” a disconnected session: the screen says so, and offers one button (28px / 26px);
//   confirm     â€” the button asks first, in words: the real screen is unlocked, anyone at the machine
//                 sees it; Cancel goes back; for a session an RDP connection shows now, the
//                 confirmation also says that connection will be disconnected;
//   bring back  â€” confirming scans the fingerprint and the session opens; the machine brought the
//                 session back exactly once, after a fresh scan (one more `auth`, no resume);
//   no scan     â€” a finger the reader does not know brings nothing back;
//   failure     â€” Windows refusing ends with words for it, and nothing was brought back;
//   signed out  â€” nothing to bring back: two steps instead of the button;
//   older host  â€” a `no-console-user` with no offer keeps the old words and offers no button.
// Screenshots go to $PPM_CONSOLE_HOST_SHOTS (default plans/reports/console-host-reclaim-261208).
//
// Run: PPM_PLAYWRIGHT_MODULE=<playwright-core>/index.mjs node tests/e2e/console-host-reclaim-session-e2e.mjs
// (Docker: the capped image as in console-host-viewer-e2e.mjs, with this script's name.)
import { spawn, execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const REPO = process.cwd();
const SHOTS = resolve(process.env.PPM_CONSOLE_HOST_SHOTS || join(REPO, "plans/reports/console-host-reclaim-261208"));
const PORT = Number(process.env.PPM_RECLAIM_E2E_PORT || 5490);
const ORIGIN = `http://localhost:${PORT}`;
const RELAY_CODE = "4D8R-1ZXW-9HTN";
const { chromium } = await import(pathToFileURL(process.env.PPM_PLAYWRIGHT_MODULE).href);

mkdirSync(SHOTS, { recursive: true });
const work = mkdtempSync(join(tmpdir(), "console-host-reclaim-e2e-"));
let failures = 0;
let passes = 0;
const log = (...a) => console.log(...a);
function check(name, pass, detail = "") {
  if (pass) passes++; else failures++;
  log(`  [${pass ? "PASS" : "FAIL"}] ${name}${detail ? ` â€” ${detail}` : ""}`);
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
const events = async () => (await fetch(`${ORIGIN}/mock/events?path=relay`)).json();
const count = async (kind) => (await events()).filter((e) => e.kind === kind).length;
const setConsole = (state, fail = false) => fetch(`${ORIGIN}/mock/console?state=${state}${fail ? "&fail=1" : ""}`, { method: "POST" });
const byeAll = (reason) => fetch(`${ORIGIN}/mock/bye?path=relay&reason=${reason}`, { method: "POST" });

log("=== preparing pictures and the relay page");
const pics = join(work, "pics");
mkdirSync(pics);
execFileSync("ffmpeg", ["-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=960x540:rate=10", "-frames:v", "6", "-q:v", "5", join(pics, "frame-%02d.jpg")]);
execFileSync("ffmpeg", ["-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=960x540:rate=10", "-frames:v", "40",
  "-c:v", "libx264", "-profile:v", "baseline", "-pix_fmt", "yuv420p", "-g", "10", "-bf", "0", "-x264-params", "aud=1", "-f", "h264", join(pics, "stream.h264")]);
const uiDir = join(work, "ui");
const relayDir = join(work, "relay");
mkdirSync(uiDir);
execFileSync("bun", ["x", "vite", "build", "--config", "tests/e2e/fixtures/console-host-viewer-mock/relay-page/vite.relay-page.config.ts"],
  { stdio: "inherit", env: { ...process.env, PPM_RELAY_PAGE_OUT: relayDir } });

const server = spawn("bun", ["tests/e2e/fixtures/console-host-viewer-mock/mock-server.ts"], {
  env: { ...process.env, PORT: String(PORT), PARENT_PORT: String(PORT + 1), TUNNEL_PORT: String(PORT + 2), CONSOLE_HOST_UI_DIR: uiDir, RELAY_PAGE_DIR: relayDir, PICTURES_DIR: pics },
  stdio: ["ignore", "pipe", "inherit"],
});
await new Promise((ok, fail) => {
  server.stdout.on("data", (d) => { process.stdout.write(d); if (String(d).includes("mock console host on")) ok(); });
  server.on("exit", (c) => fail(new Error(`mock server exited ${c}`)));
});
log(`mock server pid ${server.pid}`);

const browser = await chromium.launch({ executablePath: process.env.PPM_PLAYWRIGHT_EXECUTABLE, headless: true, args: ["--no-sandbox"] });

async function authenticatorFor(context, target) {
  const s = await context.newCDPSession(target);
  await s.send("WebAuthn.enable");
  const { authenticatorId } = await s.send("WebAuthn.addVirtualAuthenticator", {
    options: { protocol: "ctap2", transport: "internal", hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true },
  });
  s.setFingerprint = (ok) => s.send("WebAuthn.setUserVerified", { authenticatorId, isUserVerified: ok });
  return s;
}
const gateState = (page, state, ms = 10_000) => until(() => page.locator(`[data-testid="console-host-gate"][data-gate-state="${state}"]`).count(), ms);
const gateText = (page) => page.locator('[data-testid="console-host-gate"]').innerText();
const visible = async (page, id) => (await page.locator(`[data-testid="${id}"]`).count()) > 0 && page.locator(`[data-testid="${id}"]`).first().isVisible();
const heightOf = (page, id) => page.locator(`[data-testid="${id}"]`).first().evaluate((el) => Math.round(el.getBoundingClientRect().height));
async function shot(page, name) {
  await page.screenshot({ path: join(SHOTS, `${name}.png`) });
  log(`    screenshot ${join(SHOTS, `${name}.png`)}`);
}

/** Reloads the relay page with nobody at the console, as after the RDP connection closed. */
async function arriveAway(page, state) {
  await setConsole(state);
  await page.goto(`${ORIGIN}/relay/`);
  return gateState(page, "closed");
}

async function run(label, viewport, extra, buttonPx) {
  log(`\n=== ${label}`);
  const context = await browser.newContext({ viewport, ...extra });
  const page = await context.newPage();
  const auth = await authenticatorFor(context, page);
  await setConsole("present");
  await page.goto(`${ORIGIN}/relay/`);
  await gateState(page, "needs-enroll");
  await page.locator('[data-testid="console-host-enroll-code"]').fill(RELAY_CODE);
  await page.locator('[data-testid="console-host-enroll-submit"]').click();
  check(`${label}: the relay page enrols and opens a session`, !!(await until(() => page.locator('[data-testid="console-host-viewer"]').count(), 15_000)));

  // ---- an RDP connection took the session and closed ----
  check(`${label}: nobody at the console closes the relay before any sign-in`, !!(await arriveAway(page, "disconnected")));
  const offerText = await gateText(page);
  check(`${label}: the screen says an RDP connection took the session`, offerText.includes("a Remote Desktop (RDP) connection took it"), offerText.replace(/\s+/g, " "));
  check(`${label}: it offers to bring the session back`, await visible(page, "console-host-reclaim"));
  const px = await heightOf(page, "console-host-reclaim");
  check(`${label}: the button is ${buttonPx}px`, px === buttonPx, `${px}px`);
  await shot(page, `${label}-reclaim-offer`);

  // ---- it asks first ----
  const reclaimsAtStart = await count("reclaimed");
  await page.locator('[data-testid="console-host-reclaim"]').click();
  const confirm = await until(() => visible(page, "console-host-reclaim-confirm"), 3000);
  const confirmText = confirm ? await page.locator('[data-testid="console-host-reclaim-confirm"]').innerText() : "";
  check(`${label}: the confirmation says the real screen is unlocked for anyone at the machine`,
    confirmText.includes("unlocks the real screen") && confirmText.includes("anyone in front of it") && confirmText.includes("locks itself again once no Remote Desktop has been connected for 20 seconds"), confirmText.replace(/\s+/g, " "));
  check(`${label}: a disconnected session's confirmation mentions no RDP connection to cut`, !confirmText.includes("will be disconnected"));
  const yesPx = await heightOf(page, "console-host-reclaim-yes");
  check(`${label}: the confirmation's buttons are ${buttonPx}px`, yesPx === buttonPx && (await heightOf(page, "console-host-reclaim-cancel")) === buttonPx, `${yesPx}px`);
  await shot(page, `${label}-reclaim-confirm`);
  await page.locator('[data-testid="console-host-reclaim-cancel"]').click();
  check(`${label}: Cancel goes back, nothing brought back`, !(await visible(page, "console-host-reclaim-confirm")) && (await visible(page, "console-host-reclaim")) && (await count("reclaimed")) === reclaimsAtStart);

  // ---- a finger the reader does not know brings nothing back ----
  const reclaimedBefore = await count("reclaimed");
  await auth.setFingerprint(false);
  await page.locator('[data-testid="console-host-reclaim"]').click();
  await page.locator('[data-testid="console-host-reclaim-yes"]').click();
  await sleep(2500);
  check(`${label}: no scan, nothing brought back`, (await count("reclaimed")) === reclaimedBefore && (await page.locator('[data-testid="console-host-viewer"]').count()) === 0);
  await auth.setFingerprint(true);

  // ---- confirmed: a fresh scan, then the session ----
  await arriveAway(page, "disconnected");
  const authsBefore = await count("auth");
  const resumesBefore = await count("resumed");
  await page.locator('[data-testid="console-host-reclaim"]').click();
  await page.locator('[data-testid="console-host-reclaim-yes"]').click();
  const opened = await until(() => page.locator('[data-testid="console-host-viewer"]').count(), 15_000);
  check(`${label}: confirming scans and opens the session`, !!opened);
  const reclaims = (await events()).filter((e) => e.kind === "reclaimed");
  check(`${label}: the machine brought the session back once, after a fresh scan`,
    reclaims.length === reclaimedBefore + 1 && (await count("auth")) === authsBefore + 1 && (await count("resumed")) === resumesBefore,
    `${reclaims.length} reclaims, auths +${(await count("auth")) - authsBefore}`);
  check(`${label}: it was the disconnected session`, reclaims.at(-1)?.detail?.from === "disconnected");
  await sleep(800);
  await shot(page, `${label}-reclaim-session`);

  // ---- an RDP connection shows it right now ----
  await arriveAway(page, "remote");
  const remoteText = await gateText(page);
  check(`${label}: an RDP connection showing the session is named as such`, remoteText.includes("is showing it right now"), remoteText.replace(/\s+/g, " "));
  await page.locator('[data-testid="console-host-reclaim"]').click();
  const remoteConfirm = await page.locator('[data-testid="console-host-reclaim-confirm"]').innerText();
  check(`${label}: its confirmation says the RDP connection will be disconnected`, remoteConfirm.includes("will be disconnected"), remoteConfirm.replace(/\s+/g, " "));
  await shot(page, `${label}-reclaim-confirm-remote`);
  await page.locator('[data-testid="console-host-reclaim-cancel"]').click();

  // ---- Windows refuses ----
  await arriveAway(page, "disconnected");
  await setConsole("disconnected", true);
  const before = await count("reclaimed");
  await page.locator('[data-testid="console-host-reclaim"]').click();
  await page.locator('[data-testid="console-host-reclaim-yes"]').click();
  await until(async () => (await gateText(page)).includes("could not be brought back"), 10_000);
  const failText = await gateText(page);
  check(`${label}: a refusal is said in words, nothing brought back, no button to hammer`,
    failText.includes("could not be brought back") && (await count("reclaimed")) === before && !(await visible(page, "console-host-reclaim")), failText.replace(/\s+/g, " "));
  await shot(page, `${label}-reclaim-failed`);

  // ---- signed out ----
  await arriveAway(page, "none");
  const noneText = await gateText(page);
  check(`${label}: signed out: two steps, no button`,
    (await visible(page, "console-host-no-session-steps")) && !(await visible(page, "console-host-reclaim")) && noneText.includes("no session to bring back"), noneText.replace(/\s+/g, " "));
  await shot(page, `${label}-signed-out`);

  // ---- an older console host says no-console-user without an offer ----
  await setConsole("present");
  await page.goto(`${ORIGIN}/relay/`);
  await gateState(page, "ready-to-scan");
  await page.locator('[data-testid="console-host-scan"]').click();
  await until(() => page.locator('[data-testid="console-host-viewer"]').count(), 15_000);
  await byeAll("no-console-user");
  await gateState(page, "closed");
  const oldText = await gateText(page);
  check(`${label}: no offer: the old words, no button`, oldText.includes("Nobody is signed in at the machine's screen") && !(await visible(page, "console-host-reclaim")), oldText.replace(/\s+/g, " "));
  await context.close();
}

try {
  await run("desktop-1440", { width: 1440, height: 900 }, {}, 28);
  await run("phone-390", { width: 390, height: 844 }, { isMobile: true, hasTouch: true, deviceScaleFactor: 2 }, 26);
} catch (e) {
  failures++;
  log(`\n[FAIL] unexpected: ${e.stack ?? e}`);
} finally {
  await browser.close().catch(() => {});
  server.kill();
  log(`stopped mock server pid ${server.pid}`);
}
log(`\n${passes} passed, ${failures} failed`);
process.exit(failures ? 1 : 0);
