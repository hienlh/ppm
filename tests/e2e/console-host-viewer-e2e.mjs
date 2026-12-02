// Console host viewer — browser end-to-end against the TypeScript console host
// (tests/e2e/fixtures/console-host-viewer-mock/), in real Chromium with its virtual authenticator.
//
// What it proves, on a desktop (1440×900) and a phone (390×844, touch):
//   direct path  — enrol with a one-time code, picture (JPEG), view only until Control, input after
//                  it, Ctrl+Alt+Del, surface badge, reload → fingerprint scan opens the session;
//   embedded     — inside a page of another origin (PPM's role): `ready` to the parent within 3 s,
//                  the embedding origin named beside the scan button, no input while the parent
//                  covers the frame, files handed to the parent;
//   relay path   — the same viewer pointed at the relay door: H.264 decoded by WebCodecs, every
//                  surface visible, but sign-in, lock, UAC and admin surfaces refused with a panel
//                  that says why and links to the machine's own page over Tailscale or to
//                  getting Tailscale (needs-direct);
//   tunnel door  — the page served with the service's ppm-console-door meta tag says hello with
//                  path tunnel, enrols with the tunnel's own code, and with user rights is refused
//                  on an administrator prompt with a notice pointing to Tailscale;
//   stats box    — the toolbar's quality monitor shows the machine's fps, send queue and the
//                  measured round trip, and goes away when switched off;
//   capped       — on a surface a capped session can only watch, Control is dimmed with what
//                  to do instead: the relay (which reports capped:false, as the service does
//                  today) and the tunnel door (which reports capped:true);
//   relay code   — a direct session's menu ("Code for PPM (relay)") asks the machine for a relay
//                  code, shows it with Copy and when it stops working, and that code enrols the
//                  relay page; neither the relay's menu nor its enrolment screen offers what does
//                  not apply there (no relay code, no scan without a relay passkey);
//   button sizes — 28px with text on desktop, 26px on a phone.
// Screenshots go to $PPM_CONSOLE_HOST_SHOTS (default plans/reports/console-host-B-261201).
//
// Docker (the capped image; the checkout is mounted read-only):
//   docker run --rm --name ppm-console-host-viewer-e2e --cpus=4 --memory=6g --ulimit core=0 \
//     -v <repo>:/app:ro -v ppm-e2e-nm:/app/node_modules -v <shots>:/out -w /app \
//     -e PPM_CONSOLE_HOST_SHOTS=/out ppm-e2e-chromium:bun-1.4.4 \
//     sh -c 'bun install --frozen-lockfile && node tests/e2e/console-host-viewer-e2e.mjs'
import { spawn, execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const REPO = process.cwd();
const SHOTS = resolve(process.env.PPM_CONSOLE_HOST_SHOTS || join(REPO, "plans/reports/console-host-B-261201"));
const PORT = 5480;
const PARENT_PORT = 5481;
const TUNNEL_PORT = 5482;
const TUNNEL = `http://localhost:${TUNNEL_PORT}/`;
const ORIGIN = `http://localhost:${PORT}`;
const PARENT = `http://127.0.0.1:${PARENT_PORT}/parent.html`;
const CODES = { direct: "7K3M-9QXR-2ABP", relay: "4D8R-1ZXW-9HTN", tunnel: "6PW2-HV8C-3MKA" };
const { chromium } = await import(pathToFileURL(process.env.PPM_PLAYWRIGHT_MODULE).href);

mkdirSync(SHOTS, { recursive: true });
const work = mkdtempSync(join(tmpdir(), "console-host-e2e-"));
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
const events = async (path) => (await fetch(`${ORIGIN}/mock/events?path=${path}`)).json();
const surface = (path, kind) => fetch(`${ORIGIN}/mock/surface?path=${path}&kind=${kind}`, { method: "POST" });
const count = async (path, kind) => (await events(path)).filter((e) => e.kind === kind).length;
/** Inputs that press something: releases always reach the machine, approved or not. */
const presses = async (path) => (await events(path)).filter((e) => e.kind === "input" && e.detail?.down !== false && e.detail?.k !== "release-all").length;

// ---- fixtures and builds -----------------------------------------------------------------------
log("=== preparing pictures and pages");
const pics = join(work, "pics");
mkdirSync(pics);
execFileSync("ffmpeg", ["-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=960x540:rate=10", "-frames:v", "6", "-q:v", "5", join(pics, "frame-%02d.jpg")]);
execFileSync("ffmpeg", ["-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=960x540:rate=10", "-frames:v", "40",
  "-c:v", "libx264", "-profile:v", "baseline", "-pix_fmt", "yuv420p", "-g", "10", "-bf", "0", "-x264-params", "aud=1", "-f", "h264", join(pics, "stream.h264")]);
const uiDir = join(work, "ui");
const relayDir = join(work, "relay");
execFileSync("bun", ["run", "build:console-host-ui"], { stdio: "inherit", env: { ...process.env, PPM_CONSOLE_HOST_UI_OUT: uiDir } });
execFileSync("bun", ["x", "vite", "build", "--config", "tests/e2e/fixtures/console-host-viewer-mock/relay-page/vite.relay-page.config.ts"],
  { stdio: "inherit", env: { ...process.env, PPM_RELAY_PAGE_OUT: relayDir } });

const server = spawn("bun", ["tests/e2e/fixtures/console-host-viewer-mock/mock-server.ts"], {
  env: { ...process.env, PORT: String(PORT), PARENT_PORT: String(PARENT_PORT), TUNNEL_PORT: String(TUNNEL_PORT), CONSOLE_HOST_UI_DIR: uiDir, RELAY_PAGE_DIR: relayDir, PICTURES_DIR: pics },
  stdio: ["ignore", "pipe", "inherit"],
});
await new Promise((ok, fail) => {
  server.stdout.on("data", (d) => { process.stdout.write(d); if (String(d).includes("mock console host on")) ok(); });
  server.on("exit", (c) => fail(new Error(`mock server exited ${c}`)));
});
log(`mock server pid ${server.pid}`);

const browser = await chromium.launch({
  executablePath: process.env.PPM_PLAYWRIGHT_EXECUTABLE,
  headless: true,
  args: ["--no-sandbox", "--autoplay-policy=no-user-gesture-required"],
});

async function authenticatorFor(context, target) {
  const s = await context.newCDPSession(target);
  await s.send("WebAuthn.enable");
  await s.send("WebAuthn.addVirtualAuthenticator", {
    options: { protocol: "ctap2", transport: "internal", hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true },
  });
  return s;
}

/** Distinct colours on a canvas sample: a real picture has many, a black or flat one few. */
async function canvasColours(frame) {
  return frame.evaluate(() => {
    const c = document.querySelector('[data-testid="remote-desktop-canvas"]');
    if (!c || !c.width) return 0;
    const probe = document.createElement("canvas");
    probe.width = 64; probe.height = 36;
    const ctx = probe.getContext("2d");
    ctx.drawImage(c, 0, 0, 64, 36);
    const d = ctx.getImageData(0, 0, 64, 36).data;
    const seen = new Set();
    for (let i = 0; i < d.length; i += 4) seen.add(`${d[i] >> 4},${d[i + 1] >> 4},${d[i + 2] >> 4}`);
    return seen.size;
  });
}

async function gateState(frame, state, ms = 10_000) {
  return until(() => frame.locator(`[data-testid="console-host-gate"][data-gate-state="${state}"]`).count(), ms);
}

async function enrol(frame, code) {
  await frame.locator('[data-testid="console-host-enroll-code"]').fill(code);
  await frame.locator('[data-testid="console-host-enroll-submit"]').click();
  return until(() => frame.locator('[data-testid="console-host-viewer"]').count(), 15_000);
}

/** The way-out panel: its reason, title and the links it offers. */
async function escapePanel(page) {
  const panel = page.locator('[data-testid="console-host-escape"]');
  if (!(await panel.count())) return null;
  const href = async (id) => page.locator(`[data-testid="console-host-escape-${id}"]`).getAttribute("href").catch(() => null);
  return {
    reason: await panel.getAttribute("data-reason"),
    title: await page.locator('[data-testid="console-host-escape-title"]').innerText(),
    extra: await page.locator('[data-testid="console-host-escape-extra"]').innerText().catch(() => null),
    open: await href("open-tailscale"),
    get: await href("get-tailscale"),
  };
}
const escapeReason = (page, reason, ms = 5000) => until(async () => (await escapePanel(page))?.reason === reason, ms);
const closeEscape = async (page) => {
  await page.locator('[data-testid="console-host-escape-close"]').click();
  return until(async () => (await page.locator('[data-testid="console-host-escape"]').count()) === 0, 3000);
};

async function height(frame, testid) {
  return frame.locator(`[data-testid="${testid}"]`).first().evaluate((el) => Math.round(el.getBoundingClientRect().height));
}

async function shot(page, name) {
  await page.screenshot({ path: join(SHOTS, `${name}.png`) });
  log(`    screenshot ${name}.png`);
}

async function picture(frame, label) {
  const colours = await until(async () => { const n = await canvasColours(frame); return n > 20 ? n : 0; }, 15_000);
  check(`${label}: a real picture is drawn`, !!colours, `${colours ?? 0} colours sampled`);
}

try {
  // ---- desktop ---------------------------------------------------------------------------------
  log("\n=== desktop 1440x900");
  {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await context.newPage();
    await authenticatorFor(context, page);
    await page.goto(`${ORIGIN}/`);
    check("direct: a new device is asked for an enrolment code", !!(await gateState(page, "needs-enroll")));
    await shot(page, "desktop-1440-direct-enroll");
    check("direct: enrolment with the code opens the session", !!(await enrol(page, CODES.direct)));
    await picture(page, "direct JPEG");
    check("direct: the session starts view only", (await page.locator('[data-testid="console-host-control-toggle"]').getAttribute("aria-pressed")) === "false");
    check("buttons with text are 28px on desktop", (await height(page, "console-host-control-toggle")) === 28, `${await height(page, "console-host-control-toggle")}px`);
    await shot(page, "desktop-1440-direct-session-view-only");

    const canvas = page.locator('[data-testid="remote-desktop-canvas"]');
    const inputsBefore = await count("direct", "input");
    await canvas.click();
    check("direct: a click while view only is not sent", !!(await until(() => page.locator('[data-testid="console-host-blocked"][data-reason="view-only"]').count(), 5000)) || (await count("direct", "input")) === inputsBefore);
    check("direct: nothing reached the machine while view only", (await count("direct", "input")) === inputsBefore);

    await page.locator('[data-testid="console-host-control-toggle"]').click();
    check("direct: Control turns on", !!(await until(async () => (await page.locator('[data-testid="console-host-control-toggle"]').getAttribute("aria-pressed")) === "true")));
    await canvas.click();
    await page.keyboard.type("ab");
    check("direct: clicks and keys reach the machine once Control is on", !!(await until(async () => (await count("direct", "input")) >= inputsBefore + 3)));

    await page.locator('[data-testid="console-host-sas"]').click();
    check("direct: Ctrl+Alt+Del is sent as a real one", !!(await until(async () => (await count("direct", "sas")) >= 1)));

    // ---- the relay code item ----
    await page.locator('[data-testid="remote-desktop-settings-trigger"]').click();
    check("direct: the settings menu offers Code for PPM (relay)",
      (await page.locator('[data-testid="remote-desktop-action-relay-code"]').innerText().catch(() => "")).includes("Code for PPM (relay)"));
    await page.locator('[data-testid="remote-desktop-action-relay-code"]').dispatchEvent("click");
    const desktopCode = await until(() => page.locator('[data-testid="console-host-relay-code-value"]').innerText(), 8000);
    check("direct: choosing it shows the relay code", desktopCode === CODES.relay, desktopCode ?? "");
    await shot(page, "desktop-1440-direct-relay-code");
    await page.locator('[data-testid="console-host-relay-code"]').getByRole("button", { name: "Done" }).click();
    await page.keyboard.press("Escape").catch(() => {});

    // ---- the stats box ----
    const statsButton = page.getByRole("button", { name: "Toggle stats overlay" });
    await statsButton.click();
    const extra = page.locator('[data-testid="remote-desktop-stats-extra"]');
    const statsLine = await until(async () => { const t = await extra.innerText(); return t.includes("machine") ? t : null; }, 5000);
    check("stats: the box shows the machine's fps, encoder and send queue", !!statsLine && statsLine.includes("machine 10 fps") && statsLine.includes("queue 3 ms"), statsLine ?? "");
    const rtt = await until(() => page.locator('[data-testid="remote-desktop-stats-overlay"]').getAttribute("data-rtt-ms"), 8000);
    check("stats: the round trip is measured", rtt !== null && Number(rtt) >= 0, `${rtt} ms`);
    // The viewer's own line is sampled every 500 ms and reads 0 until the first sample; once it
    // has one it must count the JPEG pictures the mock sends (10 fps at 960×540).
    const ownLine = await until(async () => {
      const first = (await page.locator('[data-testid="remote-desktop-stats-overlay"]').innerText()).split("\n")[0];
      return /^[1-9]\d* fps · [1-9]\d* KB\/s · 960×540$/.test(first.trim()) ? first.trim() : null;
    }, 4000);
    check("stats: the viewer's own line counts the pictures it draws", !!ownLine, ownLine ?? "");
    await shot(page, "desktop-1440-direct-stats");
    await statsButton.click();
    check("stats: the box goes away when switched off", !!(await until(async () => (await page.locator('[data-testid="remote-desktop-stats-overlay"]').count()) === 0, 3000)));

    await surface("direct", "uac");
    check("direct: the surface badge follows the console", !!(await until(async () => (await page.locator('[data-testid="console-host-surface"]').getAttribute("data-surface")) === "uac")));
    await shot(page, "desktop-1440-direct-uac-control");
    await surface("direct", "desktop");

    const authsBefore = await count("direct", "auth");
    await page.reload();
    check("direct: an enrolled device is asked for a scan", !!(await gateState(page, "ready-to-scan")));
    await shot(page, "desktop-1440-direct-scan");
    await page.locator('[data-testid="console-host-scan"]').click();
    check("direct: the scan opens the session", !!(await until(() => page.locator('[data-testid="console-host-viewer"]').count(), 15_000)));
    check("direct: the service saw a passkey sign-in", (await count("direct", "auth")) === authsBefore + 1);

    // ---- embedded in a page of another origin ----
    const t0 = Date.now();
    // The page's virtual authenticator stays; Chrome allows one internal authenticator per tab.
    await page.goto(PARENT);
    const ready = await until(() => page.evaluate(() => window.__ready > 0), 3000, 50);
    check("embedded: the frame reports ready to its parent within 3 s", !!ready, `${Date.now() - t0} ms`);
    const frame = page.frameLocator("#frame");
    // Storage is partitioned by the embedding site, so the frame has no pin from the tab above —
    // but the passkey is not partitioned, and its user handle vouches for the machine's key.
    check("embedded: the frame has no pin of its own (partitioned storage)", !!(await until(() => frame.locator('[data-testid="console-host-gate"][data-gate-state="needs-enroll"]').count())));
    const offered = await frame.locator('[data-testid="console-host-embedder-enrolled"]').innerText();
    check("embedded: the scan offered beside enrolment names the embedding page", offered.includes(`127.0.0.1:${PARENT_PORT}`), offered.replace(/\s+/g, " "));
    await shot(page, "desktop-1440-embedded-no-pin");
    const authsBeforeEmbed = await count("direct", "auth");
    await frame.locator('[data-testid="console-host-scan-enrolled"]').click();
    check("embedded: the passkey enrolled in the service's own tab opens the frame, no second code",
      !!(await until(() => frame.locator('[data-testid="console-host-viewer"]').count(), 15_000)) && (await count("direct", "auth")) === authsBeforeEmbed + 1);
    await page.reload();
    await until(() => page.evaluate(() => window.__ready > 0), 3000, 50);
    // A browser that blocks third-party storage (this incognito-like context does) keeps no pin in
    // the frame, so a reopened frame offers the scan first; one that allows it asks for the scan.
    const reopened = await until(async () => (await frame.locator('[data-testid="console-host-gate"]').getAttribute("data-gate-state")) ?? null);
    check("embedded: a reopened frame goes straight to the scan", reopened === "ready-to-scan" || reopened === "needs-enroll", `gate ${reopened}`);
    const scanFirst = reopened === "needs-enroll"
      ? await frame.locator('[data-testid="console-host-gate"] button').first().getAttribute("data-testid")
      : "console-host-scan";
    check("embedded: the scan is the first action offered, not the code", scanFirst === "console-host-scan" || scanFirst === "console-host-scan-enrolled", scanFirst ?? "");
    const embedder = await frame.locator(reopened === "needs-enroll" ? '[data-testid="console-host-embedder-enrolled"]' : '[data-testid="console-host-embedder"]').innerText();
    check("embedded: the scan names the embedding page", embedder.includes(`127.0.0.1:${PARENT_PORT}`), embedder.replace(/\s+/g, " "));
    await shot(page, "desktop-1440-embedded-scan");
    await frame.locator(`[data-testid="${scanFirst}"]`).click();
    check("embedded: the scan opens the session", !!(await until(() => frame.locator('[data-testid="console-host-viewer"]').count(), 15_000)));
    await frame.locator('[data-testid="console-host-control-toggle"]').click();

    await page.evaluate(() => window.__cover(true));
    check("embedded: a covered frame says so", !!(await until(() => frame.locator('[data-testid="console-host-obscured"]').count(), 5000)));
    const beforeCover = await count("direct", "input");
    await page.mouse.click(720, 450);
    await sleep(600);
    check("embedded: nothing is sent while the parent covers the frame", (await count("direct", "input")) === beforeCover);
    await shot(page, "desktop-1440-embedded-covered");
    await page.evaluate(() => window.__cover(false));
    await until(async () => (await frame.locator('[data-testid="console-host-obscured"]').count()) === 0, 5000);
    await page.mouse.click(720, 450);
    check("embedded: input flows again once uncovered", !!(await until(async () => (await count("direct", "input")) > beforeCover)));

    await frame.locator('[data-testid="console-host-file-input"]').setInputFiles({ name: "report.txt", mimeType: "text/plain", buffer: Buffer.from("hello") });
    check("embedded: a chosen file is handed to the parent", !!(await until(() => page.evaluate(() => window.__files.includes("report.txt")))));
    await frame.locator('[data-testid="console-host-pull-files"]').click();
    check("embedded: Get copied files asks the parent", !!(await until(() => page.evaluate(() => window.__pulls === 1))));
    await shot(page, "desktop-1440-embedded-session");

    // ---- relay ----
    await page.goto(`${ORIGIN}/relay/`);
    check("relay: a new device is asked for a relay code", !!(await gateState(page, "needs-enroll")));
    check("relay: no scan is offered to a device with no relay passkey",
      (await page.locator('[data-testid="console-host-scan-enrolled"]').count()) === 0 && (await page.locator('[data-testid="console-host-scan"]').count()) === 0);
    check("relay: enrolment with the relay code opens the session", !!(await enrol(page, CODES.relay)));
    await picture(page, "relay H.264 (WebCodecs)");
    await page.locator('[data-testid="console-host-control-toggle"]').click();
    await until(async () => (await page.locator('[data-testid="console-host-control-toggle"]').getAttribute("aria-pressed")) === "true");
    await surface("relay", "uac");
    await until(async () => (await page.locator('[data-testid="console-host-surface"]').getAttribute("data-surface")) === "uac");
    const control = page.locator('[data-testid="console-host-control-toggle"]');
    check("relay (service reports capped:false): Control is dimmed on the administrator prompt",
      !!(await until(async () => (await control.getAttribute("aria-disabled")) === "true", 3000)));
    check("relay: beside it, answer the UAC prompt over Tailscale or at the machine",
      (await page.locator('[data-testid="console-host-control-hint"]').innerText().catch(() => "")) === "Answer it over Tailscale or at the machine");
    // Dimmed by aria-disabled, which Playwright will not click; a person still can.
    await control.click({ force: true });
    check("relay: a click on the dimmed Control says why, with the ways out", !!(await escapeReason(page, "uac")));
    const relayPanel = await escapePanel(page);
    check("relay: the panel names the UAC prompt and that it can only be answered, not closed",
      relayPanel?.title === "An administrator prompt (UAC) is waiting" && relayPanel?.extra === "Answer it over Tailscale or at the machine"
        && !(await page.locator('[data-testid="console-host-escape"]').innerText()).toLowerCase().includes("close the admin window"), JSON.stringify(relayPanel));
    check("relay: Open over Tailscale points at the machine's own page; Get Tailscale at the download page",
      relayPanel?.open === `${ORIGIN}/` && relayPanel?.get === "https://tailscale.com/download");
    check("relay: no button for a way that does not exist yet", (await page.locator('[data-testid="console-host-escape"] a').count()) === 2);
    check("buttons with text in the panel are 28px on desktop", (await height(page, "console-host-escape-open-tailscale")) === 28, `${await height(page, "console-host-escape-open-tailscale")}px`);
    await shot(page, "desktop-1440-relay-uac-escape");
    const [popup] = await Promise.all([
      context.waitForEvent("page", { timeout: 5000 }),
      page.locator('[data-testid="console-host-escape-open-tailscale"]').click(),
    ]);
    // A noopener tab starts at about:blank and navigates after.
    await popup.waitForURL((u) => u.href.startsWith(ORIGIN), { timeout: 8000 }).catch(() => {});
    check("relay: Open over Tailscale opens the machine's own page in a new tab", popup.url() === `${ORIGIN}/`, popup.url());
    await popup.close();
    check("relay: the panel closes with its close button", !!(await closeEscape(page)));
    check("relay: Control was not turned off by the panel", (await control.getAttribute("aria-pressed")) === "true");
    const relayInputs = await presses("relay");
    await page.locator('[data-testid="remote-desktop-canvas"]').click();
    check("relay: a click on the administrator prompt is refused, and the panel says why",
      !!(await escapeReason(page, "uac")) && (await presses("relay")) === relayInputs);
    check("relay: no fingerprint prompt (the service offers no confirmation)", (await page.locator('[data-testid="console-host-action-confirm"]').count()) === 0
      && (await page.locator('[data-testid="console-host-approve-action"]').count()) === 0);
    await page.locator('[data-testid="console-host-sas"]').click();
    check("relay: Ctrl+Alt+Del is refused too, and the panel says it needs full rights",
      !!(await escapeReason(page, "sas")) && (await count("relay", "sas")) === 0);
    await closeEscape(page);
    // An administrator window, unlike UAC, can be closed; the Ctrl+Alt+Del screen only got past.
    await surface("relay", "elevated");
    await until(async () => (await page.locator('[data-testid="console-host-surface"]').getAttribute("data-surface")) === "elevated");
    check("relay: an administrator window: close it, or use Tailscale",
      (await page.locator('[data-testid="console-host-control-hint"]').innerText().catch(() => "")) === "Close the admin window, or use Tailscale");
    await control.click({ force: true });
    check("relay: its panel adds that closing the window also works", !!(await escapeReason(page, "admin"))
      && (await escapePanel(page))?.title === "An administrator window is in front" && (await escapePanel(page))?.extra === "Or close the admin window");
    await shot(page, "desktop-1440-relay-elevated-escape");
    await closeEscape(page);
    await surface("relay", "secure");
    await until(async () => (await page.locator('[data-testid="console-host-surface"]').getAttribute("data-surface")) === "secure");
    check("relay: the Ctrl+Alt+Del screen: unlock or sign in over Tailscale",
      (await page.locator('[data-testid="console-host-control-hint"]').innerText().catch(() => "")) === "Unlock or sign in over Tailscale");
    await control.click({ force: true });
    check("relay: its panel names the Ctrl+Alt+Del screen", !!(await escapeReason(page, "secure"))
      && (await escapePanel(page))?.extra === "Unlock or sign in over Tailscale");
    await closeEscape(page);
    await surface("relay", "desktop");
    check("relay: back on the desktop, Control can be used again",
      !!(await until(async () => (await control.getAttribute("aria-disabled")) === null && (await page.locator('[data-testid="console-host-control-hint"]').count()) === 0, 3000)));
    await page.locator('[data-testid="remote-desktop-settings-trigger"]').click();
    const privacyItem = page.locator('[data-testid="remote-desktop-privacy-toggle"]');
    check("relay: privacy mode is dimmed in the menu", (await privacyItem.getAttribute("aria-disabled")) === "true");
    await privacyItem.dispatchEvent("click");
    check("relay: choosing it anyway says it needs full rights", !!(await escapeReason(page, "privacy")));
    await page.keyboard.press("Escape").catch(() => {});
    await closeEscape(page);

    // ---- tunnel door ----
    await page.goto(TUNNEL);
    check("tunnel: a new device is asked for the tunnel's code", !!(await gateState(page, "needs-enroll")));
    check("tunnel: enrolment with the tunnel code opens the session", !!(await enrol(page, CODES.tunnel)));
    check("tunnel: the service saw the enrolment on its tunnel door (hello path tunnel)", (await count("tunnel", "enrolled")) === 1 && (await count("direct", "enrolled")) === 1);
    await picture(page, "tunnel JPEG");
    const badge = await page.locator('[data-testid="console-host-surface"]').innerText();
    check("tunnel: the badge names the machine's own address", badge.includes("Own address"), badge);
    await page.locator('[data-testid="console-host-control-toggle"]').click();
    await until(async () => (await page.locator('[data-testid="console-host-control-toggle"]').getAttribute("aria-pressed")) === "true");
    await surface("tunnel", "uac");
    await until(async () => (await page.locator('[data-testid="console-host-surface"]').getAttribute("data-surface")) === "uac");
    check("tunnel (service reports capped:true): Control is dimmed with the same note",
      !!(await until(async () => (await page.locator('[data-testid="console-host-control-toggle"]').getAttribute("aria-disabled")) === "true", 3000))
        && (await page.locator('[data-testid="console-host-control-hint"]').innerText().catch(() => "")) === "Answer it over Tailscale or at the machine");
    const tunnelInputs = await presses("tunnel");
    await page.locator('[data-testid="remote-desktop-canvas"]').click();
    check("tunnel: with user rights, an administrator prompt cannot be clicked, and the panel says why",
      !!(await escapeReason(page, "uac")) && (await presses("tunnel")) === tunnelInputs);
    const tunnelPanel = await escapePanel(page);
    check("tunnel: without the machine's Tailscale address, only Get Tailscale is offered",
      tunnelPanel?.open === null && tunnelPanel?.get === "https://tailscale.com/download"
        && (await page.locator('[data-testid="console-host-escape"]').innerText()).includes("Through this address"));
    await shot(page, "desktop-1440-tunnel-uac-escape");
    await surface("tunnel", "desktop");
    await context.close();
  }

  // ---- phone -----------------------------------------------------------------------------------
  log("\n=== phone 390x844 (touch)");
  {
    const context = await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, deviceScaleFactor: 2 });
    await context.grantPermissions(["clipboard-read", "clipboard-write"], { origin: ORIGIN });
    const page = await context.newPage();
    await authenticatorFor(context, page);
    await page.goto(`${ORIGIN}/`);
    check("phone: asked for an enrolment code", !!(await gateState(page, "needs-enroll")));
    await shot(page, "phone-390-direct-enroll");
    check("phone: enrolment opens the session", !!(await enrol(page, CODES.direct)));
    check("phone: the phone viewer is used", !!(await until(() => page.locator('[data-testid="remote-desktop-mobile-view"]').count())));
    await picture(page, "phone direct JPEG");
    check("buttons with text are 26px on a phone", (await height(page, "console-host-control-toggle")) === 26, `${await height(page, "console-host-control-toggle")}px`);
    await page.locator('[data-testid="console-host-control-toggle"]').tap();
    check("phone: tapping Control turns it on", !!(await until(async () => (await page.locator('[data-testid="console-host-control-toggle"]').getAttribute("aria-pressed")) === "true")));
    const before = await presses("direct");
    const box = await page.locator('[data-testid="remote-desktop-mobile-stage-container"]').boundingBox();
    await page.touchscreen.tap(box.x + box.width / 2, box.y + box.height / 2);
    check("phone: a tap reaches the machine", !!(await until(async () => (await presses("direct")) > before)));
    await shot(page, "phone-390-direct-session");
    await page.getByRole("button", { name: "Keyboard" }).tap();
    await until(() => page.locator('[data-testid="remote-desktop-mobile-key-bar"]').count());
    const sasBefore = await count("direct", "sas");
    await page.locator('[data-testid="remote-desktop-mobile-key-bar"] button', { hasText: "Ctrl+Alt+Del" }).click();
    check("phone: the key bar's Ctrl+Alt+Del sends a real one", !!(await until(async () => (await count("direct", "sas")) > sasBefore)));
    await shot(page, "phone-390-direct-key-bar");
    await page.getByRole("button", { name: "Keyboard" }).tap();

    // ---- a relay code from the phone's direct session ----
    await page.getByRole("button", { name: "More" }).tap();
    const item = page.locator('[data-testid="remote-desktop-mobile-action-relay-code"]');
    check("phone: the More panel offers Code for PPM (relay)", !!(await until(() => item.count())) && (await item.innerText()).includes("Code for PPM (relay)"));
    await shot(page, "phone-390-direct-more-relay-code");
    const asked = await count("direct", "relay-code");
    await item.tap();
    const phoneCode = await until(() => page.locator('[data-testid="console-host-relay-code-value"]').innerText(), 8000);
    check("phone: tapping it asks the machine once and shows the relay code", phoneCode === CODES.relay && (await count("direct", "relay-code")) === asked + 1, phoneCode ?? "");
    check("phone: the More panel closes so nothing sits under the code", (await page.locator('[data-testid="remote-desktop-mobile-settings"]').count()) === 0);
    const expiry = await page.locator('[data-testid="console-host-relay-code-expiry"]').innerText();
    check("phone: the code says when it stops working", /^Works until \d{1,2}:\d{2}.* \(about 10 minutes\)$/.test(expiry.trim()), expiry);
    await page.locator('[data-testid="console-host-relay-code-copy"]').tap();
    check("phone: Copy puts the code on the clipboard",
      (await until(async () => (await page.locator('[data-testid="console-host-relay-code-copy"]').getAttribute("data-copied")) === "yes", 3000))
        && (await page.evaluate(() => navigator.clipboard.readText())) === phoneCode);
    check("buttons with text in the relay code panel are 26px on a phone", (await height(page, "console-host-relay-code-copy")) === 26, `${await height(page, "console-host-relay-code-copy")}px`);
    await shot(page, "phone-390-direct-relay-code");

    await page.goto(`${ORIGIN}/relay/`);
    await gateState(page, "needs-enroll");
    check("phone relay: no scan is offered to a device with no relay passkey",
      (await page.locator('[data-testid="console-host-scan-enrolled"]').count()) === 0);
    await shot(page, "phone-390-relay-enroll-no-scan");
    check("phone relay: the copied code enrols the relay page", !!(await enrol(page, phoneCode ?? CODES.relay)));
    await page.getByRole("button", { name: "More" }).tap();
    await until(() => page.locator('[data-testid="remote-desktop-mobile-settings"]').count());
    check("phone relay: the More panel has no relay code item", (await page.locator('[data-testid="remote-desktop-mobile-action-relay-code"]').count()) === 0);
    await page.getByRole("button", { name: "More" }).tap();
    await picture(page, "phone relay H.264");
    await page.locator('[data-testid="console-host-control-toggle"]').tap();
    await surface("relay", "lock");
    await until(async () => (await page.locator('[data-testid="console-host-surface"]').getAttribute("data-surface")) === "lock");
    check("phone relay: on the lock screen Control is dimmed: unlock or sign in over Tailscale",
      !!(await until(async () => (await page.locator('[data-testid="console-host-control-toggle"]').getAttribute("aria-disabled")) === "true", 3000))
        && (await page.locator('[data-testid="console-host-control-hint"]').innerText().catch(() => "")) === "Unlock or sign in over Tailscale");
    await page.getByRole("button", { name: "More" }).tap();
    const phonePrivacy = page.locator('[data-testid="remote-desktop-mobile-privacy-toggle"]');
    check("phone relay: privacy mode is dimmed too",
      !!(await until(async () => (await phonePrivacy.getAttribute("aria-disabled")) === "true", 3000)));
    await shot(page, "phone-390-relay-lock-control-dimmed");
    await phonePrivacy.tap({ force: true });
    check("phone relay: tapping it anyway says it needs full rights, and the More panel closes",
      !!(await escapeReason(page, "privacy")) && (await page.locator('[data-testid="remote-desktop-mobile-settings"]').count()) === 0);
    await closeEscape(page);
    await page.locator('[data-testid="console-host-control-toggle"]').tap({ force: true });
    check("phone relay: tapping the dimmed Control says the machine is locked", !!(await escapeReason(page, "locked")));
    await closeEscape(page);
    const relayBefore = await presses("relay");
    const b2 = await page.locator('[data-testid="remote-desktop-mobile-stage-container"]').boundingBox();
    await page.touchscreen.tap(b2.x + b2.width / 2, b2.y + b2.height / 2);
    check("phone relay: a tap on the lock screen is refused, and the panel says why",
      !!(await escapeReason(page, "locked")) && (await presses("relay")) === relayBefore);
    const phonePanel = await escapePanel(page);
    check("phone relay: Open over Tailscale and Get Tailscale are offered",
      phonePanel?.open === `${ORIGIN}/` && phonePanel?.get === "https://tailscale.com/download" && phonePanel?.extra === "Unlock or sign in over Tailscale", JSON.stringify(phonePanel));
    check("buttons with text in the panel are 26px on a phone",
      (await height(page, "console-host-escape-open-tailscale")) === 26 && (await height(page, "console-host-escape-get-tailscale")) === 26,
      `${await height(page, "console-host-escape-open-tailscale")}px`);
    await shot(page, "phone-390-relay-lock-escape");
    // The panel sits over the middle of the picture; close it so the next tap reaches the machine.
    await closeEscape(page);
    await surface("relay", "uac");
    await until(async () => (await page.locator('[data-testid="console-host-surface"]').getAttribute("data-surface")) === "uac");
    await page.touchscreen.tap(b2.x + b2.width / 2, b2.y + b2.height / 2);
    check("phone relay: on the UAC prompt the panel says to answer it, not close it", !!(await escapeReason(page, "uac"))
      && (await escapePanel(page))?.title === "An administrator prompt (UAC) is waiting" && (await escapePanel(page))?.extra === "Answer it over Tailscale or at the machine"
      && (await page.locator('[data-testid="console-host-control-hint"]').innerText()) === "Answer it over Tailscale or at the machine");
    await shot(page, "phone-390-relay-uac-escape");
    const overlap = await page.evaluate(() => {
      const hint = document.querySelector('[data-testid="console-host-control-hint"]')?.getBoundingClientRect();
      const others = [...document.querySelectorAll("button")].filter((b) => b.closest('[data-testid="console-host-session-bar"]') === null)
        .map((b) => b.getBoundingClientRect()).filter((r) => r.top < 140);
      return !!hint && others.some((r) => r.left < hint.right && r.right > hint.left && r.top < hint.bottom && r.bottom > hint.top);
    });
    check("phone relay: the note beside Control is not covered by the file buttons", !overlap);
    await closeEscape(page);
    await surface("relay", "desktop");
    await context.close();
  }
} catch (e) {
  failures++;
  log(`\n[FAIL] unexpected: ${e.stack ?? e}`);
} finally {
  await browser.close().catch(() => {});
  server.kill();
  log(`stopped mock server pid ${server.pid}`);
}

log(`\n${results.filter((r) => r.pass).length} passed, ${failures} failed`);
process.exit(failures ? 1 : 0);
