// Console host viewer — browser end-to-end against the TypeScript console host
// (tests/e2e/fixtures/console-host-viewer-mock/), in real Chromium with its virtual authenticator.
//
// What it proves, on a desktop (1440×900) and a phone (390×844, touch):
//   direct path  — enrol with a one-time code, picture (JPEG), view only until Control, input after
//                  it, Ctrl+Alt+Del, surface badge, reload → fingerprint scan opens the session;
//   embedded     — inside a page of another origin (PPM's role): `ready` to the parent within 3 s,
//                  the embedding origin named beside the scan button, no input while the parent
//                  covers the frame, files handed to the parent;
//   relay path   — the same viewer pointed at the relay door: H.264 decoded by WebCodecs, with the
//                  machine's full rights (UAC, the lock screen and Ctrl+Alt+Del can be used);
//   tunnel door  — the page served with the service's ppm-console-door meta tag says hello with
//                  path tunnel, enrols with the tunnel's own code, and with user rights is refused
//                  on UAC, admin windows, the lock and Ctrl+Alt+Del screens with a panel that says
//                  why (worded per surface) and links to getting Tailscale;
//   stats box    — the toolbar's quality monitor shows the machine's fps, send queue and the
//                  measured round trip, and goes away when switched off;
//   capped       — on a surface a capped session (capped:true, the tunnel door) can only watch,
//                  Control and privacy mode are dimmed with what to do instead;
//   relay code   — "Add a device" (in the strip and the settings menu) asks the machine for a relay
//                  code, shows it with Copy and when it stops working, and that code enrols the
//                  relay page; the relay's enrolment screen offers no scan without a relay passkey;
//   Tailscale link — the relay's enrol and error screens show the machine's Tailscale address with
//                  a QR code, Copy and Open, and say the device needs the Tailscale app;
//   QR link      — on the relay (PPM standing in at an HTTPS name), the code comes with a QR code
//                  of PPM's enrolment link; Copy link copies it, and that link enrols device B;
//   second device — a relay session asks for codes too, each after a fresh fingerprint scan: the
//                  request alone brings only the prompt, and a failed scan gives no code (three a
//                  session, the fourth refused);
//                  another browser profile opens the QR code's link, finds the code filled in and
//                  gone from the address, enrols, and the machine records which passkey let it in;
//                  the same link then fails for a third device;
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
const bye = (path, reason) => fetch(`${ORIGIN}/mock/bye?path=${path}&reason=${reason}`, { method: "POST" });
/** The first 8 characters of the passkey the machine last enrolled on `path`, as its passkey list shows it. */
const enrolledShortId = async (path) => ((await events(path)).filter((e) => e.kind === "enrolled").at(-1)?.detail?.id ?? "").slice(0, 8);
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
  const { authenticatorId } = await s.send("WebAuthn.addVirtualAuthenticator", {
    options: { protocol: "ctap2", transport: "internal", hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true },
  });
  // A finger the sensor does not recognise: `setFingerprint(false)`, until set back.
  s.setFingerprint = (ok) => s.send("WebAuthn.setUserVerified", { authenticatorId, isUserVerified: ok });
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
  const href = async (id) => {
    const l = page.locator(`[data-testid="console-host-escape-${id}"]`);
    return (await l.count()) ? l.getAttribute("href") : null;
  };
  return {
    reason: await panel.getAttribute("data-reason"),
    title: await page.locator('[data-testid="console-host-escape-title"]').innerText(),
    // count() first: innerText() on a missing element waits for it for 30 s.
    extra: (await page.locator('[data-testid="console-host-escape-extra"]').count())
      ? await page.locator('[data-testid="console-host-escape-extra"]').innerText() : null,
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

    // ---- Lock, and which passkey this device used ----
    const locksBefore = await count("direct", "lock");
    await page.locator('[data-testid="console-host-lock"]').click();
    check("direct: Lock locks the machine (its own command, not Win+L)", !!(await until(async () => (await count("direct", "lock")) > locksBefore)));
    check("buttons with text are 28px on desktop (Lock)", (await height(page, "console-host-lock")) === 28);
    await page.locator('[data-testid="remote-desktop-settings-trigger"]').click();
    const note = await until(() => page.locator('[data-testid="remote-desktop-menu-note"]').innerText(), 3000);
    const shortId = await enrolledShortId("direct");
    check("direct: the settings menu names this device's passkey as the machine lists it",
      shortId.length === 8 && note === `This device's passkey: ${shortId}`, `${note} / machine ${shortId}`);
    await shot(page, "desktop-1440-direct-lock-and-passkey");
    await page.keyboard.press("Escape").catch(() => {});

    // ---- Add a device: in the strip, and in the settings menu under the same name ----
    await page.locator('[data-testid="remote-desktop-settings-trigger"]').click();
    check("direct: the settings menu offers Add a device",
      (await page.locator('[data-testid="remote-desktop-action-relay-code"]').innerText().catch(() => "")).includes("Add a device"));
    await page.keyboard.press("Escape").catch(() => {});
    const addButton = page.locator('[data-testid="console-host-add-device"]');
    check("direct: Add a device sits in the strip above the picture", (await addButton.count()) === 1 && (await addButton.innerText()).includes("Add a device"));
    check("buttons with text are 28px on desktop (Add a device)", (await height(page, "console-host-add-device")) === 28, `${await height(page, "console-host-add-device")}px`);
    await addButton.click();
    const desktopCode = await until(() => page.locator('[data-testid="console-host-relay-code-value"]').innerText(), 8000);
    check("direct: pressing it shows the relay code", desktopCode === CODES.relay, desktopCode ?? "");
    // The service's own page opened by itself knows no PPM address: the code, with what to do, no QR.
    check("direct (standalone page): no PPM address, so the code comes with steps and no QR code",
      (await page.locator('[data-testid="console-host-add-device-steps"]').count()) === 1 && (await page.locator('[data-testid="console-host-add-device-qr"]').count()) === 0);
    await shot(page, "desktop-1440-direct-add-device-code");
    await page.locator('[data-testid="console-host-relay-code"]').getByRole("button", { name: "Done" }).click();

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

    // Chromium judges a cross-origin frame as a whole: a badge over its corner, far from the
    // picture, still counts as covering. Beside the frame it does not.
    await page.evaluate(() => window.__badge("over"));
    check("embedded: a badge over the frame's corner counts as covering (the whole frame is judged)",
      !!(await until(() => frame.locator('[data-testid="console-host-obscured"]').count(), 5000)));
    await shot(page, "desktop-1440-embedded-badge-over-frame");
    await page.evaluate(() => window.__badge("beside"));
    await until(async () => (await frame.locator('[data-testid="console-host-obscured"]').count()) === 0, 5000);
    const beforeBadge = await count("direct", "input");
    await page.mouse.click(720, 450);
    check("embedded: a badge beside the frame, not over it, does not stop input",
      !!(await until(async () => (await count("direct", "input")) > beforeBadge, 3000))
        && (await frame.locator('[data-testid="console-host-obscured"]').count()) === 0);
    await page.evaluate(() => window.__badge(null));

    await page.evaluate(() => window.__shift(-300));
    await sleep(400);
    const beforeShift = await count("direct", "input");
    await page.mouse.click(400, 450);
    check("embedded: a frame partly off screen still takes clicks on the part that shows",
      !!(await until(async () => (await count("direct", "input")) > beforeShift, 3000))
        && (await frame.locator('[data-testid="console-host-obscured"]').count()) === 0);
    await page.evaluate(() => window.__shift(0));
    await sleep(300);

    await page.evaluate(() => window.__chip(true));
    check("embedded: a small thing over the picture still stops input", !!(await until(() => frame.locator('[data-testid="console-host-obscured"]').count(), 5000)));
    const beforeChip = await count("direct", "input");
    await page.mouse.click(500, 300);
    await sleep(600);
    check("embedded: nothing is sent while the picture is covered", (await count("direct", "input")) === beforeChip);
    const notice = await frame.locator('[data-testid="console-host-obscured"]').innerText().catch(() => "");
    check("embedded: the notice says to close or move what is over it",
      notice.includes("Close or move the window, menu or badge that is over it") && notice.includes("drag Remote Desktop clear of it"), notice);
    await shot(page, "desktop-1440-embedded-chip-covering");
    await page.evaluate(() => window.__chip(false));
    await until(async () => (await frame.locator('[data-testid="console-host-obscured"]').count()) === 0, 5000);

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
    // Nobody has to remember the Tailscale address: the enrol screen shows it, with a QR code.
    const tsCard = page.locator('[data-testid="console-host-tailscale-link"]');
    check("relay: the enrol screen shows the Tailscale address with a QR code, Copy and Open",
      (await tsCard.count()) === 1
        && (await page.locator('[data-testid="console-host-tailscale-url"]').innerText()) === `${ORIGIN}/`
        && (await page.locator('[data-testid="console-host-tailscale-qr"] svg').count()) === 1
        && (await page.locator('[data-testid="console-host-tailscale-open"]').getAttribute("href")) === `${ORIGIN}/`
        && (await page.locator('[data-testid="console-host-tailscale-copy"]').count()) === 1);
    check("relay: it says the device needs Tailscale, and where to get it",
      (await tsCard.innerText()).includes("Tailscale app") && (await page.locator('[data-testid="console-host-tailscale-get"]').getAttribute("href")) === "https://tailscale.com/download");
    check("relay: the enrol screen says where a code comes from (Add a device)",
      (await page.locator('[data-testid="console-host-gate"]').innerText()).includes("Add a device"));
    check("buttons with text are 28px on desktop (Copy link)", (await height(page, "console-host-tailscale-copy")) === 28, `${await height(page, "console-host-tailscale-copy")}px`);
    await shot(page, "desktop-1440-relay-enroll-tailscale-link");
    check("relay: enrolment with the relay code opens the session", !!(await enrol(page, CODES.relay)));
    await picture(page, "relay H.264 (WebCodecs)");

    // The relay has the machine's full rights: nothing is dimmed and every surface can be used.
    const control = page.locator('[data-testid="console-host-control-toggle"]');
    await control.click();
    await until(async () => (await control.getAttribute("aria-pressed")) === "true");
    for (const kind of ["uac", "lock"]) {
      await surface("relay", kind);
      await until(async () => (await page.locator('[data-testid="console-host-surface"]').getAttribute("data-surface")) === kind);
      check(`relay: Control is not dimmed on the ${kind} surface`,
        (await control.getAttribute("aria-disabled")) === null && (await page.locator('[data-testid="console-host-control-hint"]').count()) === 0);
      const before = await presses("relay");
      await page.locator('[data-testid="remote-desktop-canvas"]').click();
      check(`relay: a click on the ${kind} surface reaches the machine`, !!(await until(async () => (await presses("relay")) > before)));
      check(`relay: no refusal panel on the ${kind} surface`, (await page.locator('[data-testid="console-host-escape"]').count()) === 0);
    }
    await shot(page, "desktop-1440-relay-lock-full-rights");
    // ppm/175: an administrator PowerShell opened over the relay raises UAC, and both of its
    // buttons can be pressed from here: Yes (left of the prompt), then No (right of it).
    await surface("relay", "uac");
    await until(async () => (await page.locator('[data-testid="console-host-surface"]').getAttribute("data-surface")) === "uac");
    const uacCanvas = page.locator('[data-testid="remote-desktop-canvas"]');
    const box = await uacCanvas.boundingBox();
    const pressesAt = async () => (await events("relay"))
      .filter((e) => e.kind === "input" && e.detail?.down === true && typeof e.detail?.x === "number");
    const uacBefore = (await pressesAt()).length;
    await uacCanvas.click({ position: { x: box.width * 0.4, y: box.height * 0.62 } });
    await uacCanvas.click({ position: { x: box.width * 0.6, y: box.height * 0.62 } });
    const uacPresses = await until(async () => { const p = await pressesAt(); return p.length >= uacBefore + 2 ? p.slice(uacBefore) : null; });
    check("relay: UAC Yes then No both reach the machine",
      !!uacPresses && uacPresses[0].detail.x < uacPresses[1].detail.x,
      uacPresses ? uacPresses.map((e) => e.detail.x.toFixed(2)).join(" < ") : "no presses");
    check("relay: no refusal panel on the administrator prompt", (await page.locator('[data-testid="console-host-escape"]').count()) === 0);
    await shot(page, "desktop-1440-relay-uac-yes-no");
    // Back to the lock screen, where the original next step (Ctrl+Alt+Del) was taken.
    await surface("relay", "lock");
    await until(async () => (await page.locator('[data-testid="console-host-surface"]').getAttribute("data-surface")) === "lock");
    const sasBefore = await count("relay", "sas");
    await page.locator('[data-testid="console-host-sas"]').click();
    check("relay: Ctrl+Alt+Del reaches the machine", !!(await until(async () => (await count("relay", "sas")) > sasBefore)));
    check("relay: no fingerprint prompt (the service offers no confirmation)", (await page.locator('[data-testid="console-host-action-confirm"]').count()) === 0
      && (await page.locator('[data-testid="console-host-approve-action"]').count()) === 0);
    await surface("relay", "desktop");
    await page.locator('[data-testid="remote-desktop-settings-trigger"]').click();
    check("relay: privacy mode is offered, not dimmed",
      (await page.locator('[data-testid="remote-desktop-privacy-toggle"]').getAttribute("aria-disabled")) === null);
    await page.keyboard.press("Escape").catch(() => {});
    // Nobody at the machine's screen (an RDP connection took the session): not "a different user".
    await bye("relay", "no-console-user");
    const byeText = await until(async () => (await gateState(page, "closed", 5000)) && page.locator('[data-testid="console-host-gate"]').innerText(), 6000);
    check("relay: nobody at the machine's screen is said as such, not as a different user",
      !!byeText && byeText.includes("Nobody is signed in at the machine's screen") && byeText.includes("Sign in at the machine or over Tailscale")
        && !byeText.includes("different user"), (byeText || "").replace(/\s+/g, " "));
    const iconSize = await page.locator('[data-testid="console-host-gate-status"] svg').first()
      .evaluate((el) => { const r = el.getBoundingClientRect(); return `${Math.round(r.width)}x${Math.round(r.height)}`; }).catch(() => "none");
    check("relay: the notice's icon keeps its size beside a long, wrapped message", iconSize === "20x20", iconSize);
    check("relay: an error screen shows the Tailscale address too",
      (await page.locator('[data-testid="console-host-tailscale-link"]').count()) === 1
        && (await page.locator('[data-testid="console-host-tailscale-url"]').innerText()) === `${ORIGIN}/`);
    await shot(page, "desktop-1440-relay-no-console-user");

    // ---- a relay session lets a second device in ----
    // Device A is a browser profile of its own that enrols on the relay only (the mock names both
    // doors "localhost", so a profile holding a direct passkey too would scan with either one), and
    // asks for codes; device B, another profile, opens the link an enrolment QR code carries.
    // PPM's public address stands in as `https://pc.ppm-e2e.test` (the mock serves no HTTPS name).
    const PPM_PUBLIC = "https://pc.ppm-e2e.test";
    const first = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    await first.grantPermissions(["clipboard-read", "clipboard-write"], { origin: ORIGIN });
    const firstPage = await first.newPage();
    const firstAuth = await authenticatorFor(first, firstPage);
    await firstPage.goto(`${ORIGIN}/relay/?ppmOrigin=${encodeURIComponent(PPM_PUBLIC)}`);
    await gateState(firstPage, "needs-enroll");
    check("relay: device A enrols on the relay", !!(await enrol(firstPage, CODES.relay)));
    const firstPasskey = await enrolledShortId("relay");
    const relayPanel = firstPage.locator('[data-testid="console-host-relay-code"]');
    await firstPage.locator('[data-testid="remote-desktop-settings-trigger"]').click();
    const relayMenuOffers = (await firstPage.locator('[data-testid="remote-desktop-action-relay-code"]').innerText().catch(() => "")).includes("Add a device");
    await firstPage.keyboard.press("Escape").catch(() => {});
    const openRelayCode = async () => {
      // The strip's button, the way a person finds it.
      const button = firstPage.locator('[data-testid="console-host-add-device"]');
      const offered = (await button.count()) === 1;
      await button.click();
      await until(async () => ["scan", "ready", "error"].includes(await relayPanel.getAttribute("data-status")), 8000);
      return { offered, status: await relayPanel.getAttribute("data-status") };
    };
    // On the relay a code needs a fresh scan: the request brings a prompt, the scan brings the code.
    const askRelayCode = async (shotName) => {
      const { offered, status: first } = await openRelayCode();
      const panel = relayPanel;
      if (first === "scan") {
        await firstPage.locator('[data-testid="console-host-relay-code-scan"]').click();
        await until(async () => ["ready", "error"].includes(await panel.getAttribute("data-status")), 15_000);
      }
      const status = await panel.getAttribute("data-status");
      const text = await panel.innerText();
      const code = status === "ready" ? await firstPage.locator('[data-testid="console-host-relay-code-value"]').innerText() : null;
      let link = null;
      if (status === "ready" && (await firstPage.locator('[data-testid="console-host-add-device-copy-link"]').count())) {
        await firstPage.locator('[data-testid="console-host-add-device-copy-link"]').click();
        await until(async () => (await firstPage.locator('[data-testid="console-host-add-device-copy-link"]').getAttribute("data-copied")) === "yes", 3000);
        link = await firstPage.evaluate(() => navigator.clipboard.readText());
      }
      const qr = (await firstPage.locator('[data-testid="console-host-add-device-qr"] svg').count()) === 1;
      const linkHost = await firstPage.locator('[data-testid="console-host-add-device-link"]').getAttribute("data-link-host").catch(() => null);
      if (shotName) await shot(firstPage, shotName);
      await panel.getByRole("button", { name: "Close", exact: true }).click();
      await firstPage.keyboard.press("Escape").catch(() => {});
      return { offered, status, code, text, link, qr, linkHost };
    };
    // The request alone gives nothing: a scan prompt, and the machine issues no code.
    const issuedBefore = await count("relay", "relay-code");
    const prompt = await openRelayCode();
    check("relay: asking for a code brings a fingerprint prompt, not a code",
      prompt.status === "scan" && (await firstPage.locator('[data-testid="console-host-relay-code-value"]').count()) === 0
        && (await firstPage.locator('[data-testid="console-host-relay-code-scan-note"]').innerText()).includes("fresh scan"), prompt.status ?? "");
    await shot(firstPage, "desktop-1440-relay-code-scan-prompt");
    await sleep(800);
    check("relay: without the scan the machine issues no code",
      (await count("relay", "relay-code")) === issuedBefore && (await count("relay", "relay-code-challenge")) >= 1);
    // A finger the sensor rejects (or a cancelled prompt): still no code, and the panel says so.
    await firstAuth.setFingerprint(false);
    await firstPage.locator('[data-testid="console-host-relay-code-scan"]').click();
    await until(async () => (await relayPanel.getAttribute("data-status")) === "error", 15_000);
    const failedText = await relayPanel.innerText();
    check("relay: a failed or cancelled scan gives no code",
      failedText.includes("cancelled or did not work") && (await count("relay", "relay-code")) === issuedBefore,
      failedText.replace(/\s+/g, " "));
    await shot(firstPage, "desktop-1440-relay-code-scan-failed");
    await firstAuth.setFingerprint(true);
    await relayPanel.getByRole("button", { name: "Close", exact: true }).click();
    const issued = await askRelayCode("desktop-1440-relay-add-device-qr");
    check("relay: after the scan the machine issues exactly one code", (await count("relay", "relay-code")) === issuedBefore + 1);
    check("relay: Add a device is in the strip and in the settings menu on a relay session", issued.offered && relayMenuOffers);
    check("relay: a relay session is given a relay code", issued.status === "ready" && /^[0-9A-Z]{4}-[0-9A-Z]{4}-[0-9A-Z]{4}$/.test(issued.code ?? ""), issued.code ?? issued.text);
    const issuedPlain = (issued.code ?? "").replace(/-/g, "");
    check("relay: the code comes with a QR code of PPM's enrolment link",
      issued.qr && issued.linkHost === "pc.ppm-e2e.test", JSON.stringify({ qr: issued.qr, host: issued.linkHost }));
    check("relay: Copy link copies that link, the code in its fragment",
      issued.link === `${PPM_PUBLIC}/?consoleHostEnrol=relay#code=${issuedPlain}`, issued.link ?? "nothing copied");
    const more = [await askRelayCode(), await askRelayCode(), await askRelayCode("desktop-1440-relay-fourth-code-refused")];
    check("relay: one session gets three codes; the fourth is refused, saying why",
      more[0].status === "ready" && more[1].status === "ready" && more[2].status === "error" && more[2].text.includes("three codes"), more[2].text.replace(/\s+/g, " "));
    check("relay: the refused code is not reported as dropped input", (await firstPage.locator('[data-testid="remote-desktop-input-blocked"]').count()) === 0);

    // The copied link, pointed at the mock's relay page in place of the stand-in HTTPS name: what a
    // second device's camera opens.
    // No fallback: without a copied link the steps below must fail, not test a hand-built one.
    const relayLink = (issued.link ?? "about:blank").replace(`${PPM_PUBLIC}/`, `${ORIGIN}/relay/`);
    const second = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const secondPage = await second.newPage();
    await authenticatorFor(second, secondPage);
    await secondPage.goto(relayLink);
    await gateState(secondPage, "needs-enroll");
    const filled = await secondPage.locator('[data-testid="console-host-enroll-code"]').inputValue();
    check("second device: the QR link fills in the code", filled.replace(/-/g, "") === (issued.code ?? "").replace(/-/g, ""), filled);
    check("second device: the firstPage says where the code came from", (await secondPage.locator('[data-testid="console-host-enroll-from-link"]').count()) === 1);
    check("second device: the address no longer carries the code", !secondPage.url().includes("code=") && !secondPage.url().includes("consoleHostEnrol"), secondPage.url());
    await secondPage.locator('[data-testid="console-host-enroll-name"]').fill("Second laptop");
    await shot(secondPage, "desktop-1440-second-device-link-filled");
    await secondPage.locator('[data-testid="console-host-enroll-submit"]').click();
    check("second device: the first device's code enrols it and opens a relay session",
      !!(await until(() => secondPage.locator('[data-testid="console-host-viewer"]').count(), 15_000)));
    const enrolledByCode = (await events("relay")).filter((e) => e.kind === "enrolled").at(-1)?.detail;
    check("the machine records which device let which device in",
      enrolledByCode?.name === "Second laptop" && typeof enrolledByCode?.issuedBy === "string" && enrolledByCode.issuedBy.startsWith(firstPasskey) && firstPasskey.length === 8,
      JSON.stringify({ name: enrolledByCode?.name, issuedBy: String(enrolledByCode?.issuedBy ?? "").slice(0, 8), first: firstPasskey }));
    await picture(secondPage, "second device relay H.264");
    await second.close();

    // The code is spent: a third device opening the same link is turned away.
    const third = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const thirdPage = await third.newPage();
    await authenticatorFor(third, thirdPage);
    await thirdPage.goto(relayLink);
    await gateState(thirdPage, "needs-enroll");
    await thirdPage.locator('[data-testid="console-host-enroll-submit"]').click();
    check("a code works once: the same link does not enrol a third device", !!(await gateState(thirdPage, "closed", 10_000))
      && (await thirdPage.locator('[data-testid="console-host-viewer"]').count()) === 0);
    await third.close();
    await first.close();

    // ---- tunnel door ----
    await page.goto(TUNNEL);
    check("tunnel: a new device is asked for the tunnel's code", !!(await gateState(page, "needs-enroll")));
    check("tunnel: enrolment with the tunnel code opens the session", !!(await enrol(page, CODES.tunnel)));
    check("tunnel: the service saw the enrolment on its tunnel door (hello path tunnel)", (await count("tunnel", "enrolled")) === 1 && (await count("direct", "enrolled")) === 1);
    await picture(page, "tunnel JPEG");
    const badge = await page.locator('[data-testid="console-host-surface"]').innerText();
    check("tunnel: the badge names the machine's own address", badge.includes("Own address"), badge);
    const tControl = page.locator('[data-testid="console-host-control-toggle"]');
    await tControl.click();
    await until(async () => (await tControl.getAttribute("aria-pressed")) === "true");
    const hint = () => page.locator('[data-testid="console-host-control-hint"]').innerText().catch(() => "");
    const onSurface = async (kind) => {
      await surface("tunnel", kind);
      await until(async () => (await page.locator('[data-testid="console-host-surface"]').getAttribute("data-surface")) === kind);
    };

    // UAC: dimmed, answered not closed.
    await onSurface("uac");
    check("tunnel (capped:true): Control is dimmed on the UAC prompt, answer it over Tailscale or at the machine",
      !!(await until(async () => (await tControl.getAttribute("aria-disabled")) === "true", 3000)) && (await hint()) === "Answer it over Tailscale or at the machine");
    // Dimmed by aria-disabled, which Playwright will not click; a person still can.
    await tControl.click({ force: true });
    check("tunnel: a click on the dimmed Control says why", !!(await escapeReason(page, "uac")));
    const uacPanel = await escapePanel(page);
    check("tunnel: the panel names the UAC prompt and that it can only be answered, not closed",
      uacPanel?.title === "An administrator prompt (UAC) is waiting" && uacPanel?.extra === "Answer it over Tailscale or at the machine"
        && !(await page.locator('[data-testid="console-host-escape"]').innerText()).toLowerCase().includes("close the admin window"), JSON.stringify(uacPanel));
    check("tunnel: without the machine's Tailscale address, only Get Tailscale is offered",
      uacPanel?.open === null && uacPanel?.get === "https://tailscale.com/download"
        && (await page.locator('[data-testid="console-host-escape"] a').count()) === 1
        && (await page.locator('[data-testid="console-host-escape"]').innerText()).includes("Through this address"));
    check("buttons with text in the panel are 28px on desktop", (await height(page, "console-host-escape-get-tailscale")) === 28, `${await height(page, "console-host-escape-get-tailscale")}px`);
    await shot(page, "desktop-1440-tunnel-uac-escape");
    check("tunnel: the panel closes with its close button", !!(await closeEscape(page)));
    check("tunnel: Control was not turned off by the panel", (await tControl.getAttribute("aria-pressed")) === "true");
    const tunnelInputs = await presses("tunnel");
    await page.locator('[data-testid="remote-desktop-canvas"]').click();
    check("tunnel: a click on the UAC prompt is refused, and the panel says why",
      !!(await escapeReason(page, "uac")) && (await presses("tunnel")) === tunnelInputs);
    const sasAt = Date.now();
    await page.locator('[data-testid="console-host-sas"]').click();
    check("tunnel: Ctrl+Alt+Del is refused too, and the panel says it needs full rights",
      !!(await escapeReason(page, "sas")) && (await count("tunnel", "sas")) === 0, `${Date.now() - sasAt} ms`);
    await closeEscape(page);

    // An administrator window can be closed; the Ctrl+Alt+Del screen only got past.
    await onSurface("elevated");
    check("tunnel: an administrator window: close it, or use Tailscale", (await hint()) === "Close the admin window, or use Tailscale");
    await tControl.click({ force: true });
    check("tunnel: its panel adds that closing the window also works", !!(await escapeReason(page, "admin"))
      && (await escapePanel(page))?.title === "An administrator window is in front" && (await escapePanel(page))?.extra === "Or close the admin window");
    await shot(page, "desktop-1440-tunnel-elevated-escape");
    await closeEscape(page);
    await onSurface("secure");
    check("tunnel: the Ctrl+Alt+Del screen: unlock or sign in over Tailscale", (await hint()) === "Unlock or sign in over Tailscale");
    await tControl.click({ force: true });
    check("tunnel: its panel names the Ctrl+Alt+Del screen", !!(await escapeReason(page, "secure"))
      && (await escapePanel(page))?.extra === "Unlock or sign in over Tailscale");
    await closeEscape(page);

    await onSurface("desktop");
    check("tunnel: back on the desktop, Control can be used again",
      !!(await until(async () => (await tControl.getAttribute("aria-disabled")) === null && (await page.locator('[data-testid="console-host-control-hint"]').count()) === 0, 3000)));
    await page.locator('[data-testid="remote-desktop-settings-trigger"]').click();
    const privacyItem = page.locator('[data-testid="remote-desktop-privacy-toggle"]');
    check("tunnel: privacy mode is dimmed in the menu", (await privacyItem.getAttribute("aria-disabled")) === "true");
    await privacyItem.dispatchEvent("click");
    check("tunnel: choosing it anyway says it needs full rights", !!(await escapeReason(page, "privacy")));
    await page.keyboard.press("Escape").catch(() => {});
    await closeEscape(page);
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
    check("phone: the More panel offers Add a device", !!(await until(() => item.count())) && (await item.innerText()).includes("Add a device"));
    check("phone: Add device is in the strip too, 26px", (await page.locator('[data-testid="console-host-add-device"]').count()) === 1
      && (await height(page, "console-host-add-device")) === 26, `${await height(page, "console-host-add-device").catch(() => 0)}px`);
    const phoneNote = await page.locator('[data-testid="remote-desktop-mobile-menu-note"]').innerText().catch(() => "");
    check("phone: the More panel names this device's passkey", phoneNote === `This device's passkey: ${await enrolledShortId("direct")}`, phoneNote);
    check("buttons with text are 26px on a phone (Lock)", (await height(page, "console-host-lock")) === 26);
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

    await page.goto(`${ORIGIN}/relay/?ppmOrigin=${encodeURIComponent("https://pc.ppm-e2e.test")}`);
    await gateState(page, "needs-enroll");
    check("phone relay: no scan is offered to a device with no relay passkey",
      (await page.locator('[data-testid="console-host-scan-enrolled"]').count()) === 0);
    check("phone relay: the enrol screen shows the Tailscale address with a QR code",
      (await page.locator('[data-testid="console-host-tailscale-url"]').innerText().catch(() => "")) === `${ORIGIN}/`
        && (await page.locator('[data-testid="console-host-tailscale-qr"] svg').count()) === 1);
    await page.locator('[data-testid="console-host-tailscale-copy"]').tap();
    check("phone relay: Copy link puts the Tailscale address on the clipboard",
      !!(await until(async () => (await page.locator('[data-testid="console-host-tailscale-copy"]').getAttribute("data-copied")) === "yes", 3000))
        && (await page.evaluate(() => navigator.clipboard.readText())) === `${ORIGIN}/`);
    check("buttons with text are 26px on a phone (Copy link)", (await height(page, "console-host-tailscale-copy")) === 26, `${await height(page, "console-host-tailscale-copy")}px`);
    await shot(page, "phone-390-relay-enroll-tailscale-link");
    await page.locator('[data-testid="console-host-tailscale-link"]').scrollIntoViewIfNeeded();
    await shot(page, "phone-390-relay-enroll-tailscale-link-scrolled");
    check("phone relay: the copied code enrols the relay page", !!(await enrol(page, phoneCode ?? CODES.relay)));
    await page.getByRole("button", { name: "More" }).tap();
    await until(() => page.locator('[data-testid="remote-desktop-mobile-settings"]').count());
    check("phone relay: the More panel offers Add a device too (the relay has full rights)", (await page.locator('[data-testid="remote-desktop-mobile-action-relay-code"]').count()) === 1);
    await page.getByRole("button", { name: "More" }).tap();
    // Add a device from the phone: the scan first, then the QR code and the code for the new device.
    await page.locator('[data-testid="console-host-add-device"]').tap();
    const phonePanelState = page.locator('[data-testid="console-host-relay-code"]');
    await until(async () => (await phonePanelState.getAttribute("data-status")) === "scan", 8000);
    await shot(page, "phone-390-relay-add-device-scan");
    await page.locator('[data-testid="console-host-relay-code-scan"]').tap();
    await until(async () => ["ready", "error"].includes(await phonePanelState.getAttribute("data-status")), 15_000);
    check("phone relay: Add device, after the scan, shows a QR code and the code",
      (await phonePanelState.getAttribute("data-status")) === "ready"
        && (await page.locator('[data-testid="console-host-add-device-qr"] svg').count()) === 1
        && /^[0-9A-Z]{4}-[0-9A-Z]{4}-[0-9A-Z]{4}$/.test(await page.locator('[data-testid="console-host-relay-code-value"]').innerText()));
    const panelBox = await phonePanelState.boundingBox();
    check("phone relay: the Add a device panel fits the screen", !!panelBox && panelBox.y >= 0 && panelBox.y + panelBox.height <= 844 && panelBox.width <= 390,
      panelBox ? `${Math.round(panelBox.y)}..${Math.round(panelBox.y + panelBox.height)} x ${Math.round(panelBox.width)}` : "");
    await shot(page, "phone-390-relay-add-device-qr");
    await phonePanelState.getByRole("button", { name: "Done" }).tap();
    await picture(page, "phone relay H.264");
    await page.locator('[data-testid="console-host-control-toggle"]').tap();
    await surface("relay", "lock");
    await until(async () => (await page.locator('[data-testid="console-host-surface"]').getAttribute("data-surface")) === "lock");
    check("phone relay: on the lock screen Control is not dimmed (the relay has full rights)",
      (await page.locator('[data-testid="console-host-control-toggle"]').getAttribute("aria-disabled")) === null
        && (await page.locator('[data-testid="console-host-control-hint"]').count()) === 0);
    const relayBefore = await presses("relay");
    const b2 = await page.locator('[data-testid="remote-desktop-mobile-stage-container"]').boundingBox();
    await page.touchscreen.tap(b2.x + b2.width / 2, b2.y + b2.height / 2);
    check("phone relay: a tap on the lock screen reaches the machine", !!(await until(async () => (await presses("relay")) > relayBefore))
      && (await page.locator('[data-testid="console-host-escape"]').count()) === 0);
    await page.getByRole("button", { name: "More" }).tap();
    check("phone relay: privacy mode is offered, not dimmed",
      (await page.locator('[data-testid="remote-desktop-mobile-privacy-toggle"]').getAttribute("aria-disabled")) === null);
    await page.getByRole("button", { name: "More" }).tap();
    await shot(page, "phone-390-relay-lock-full-rights");
    await surface("relay", "desktop");

    // ---- the tunnel door with user rights, on the phone ----
    await page.goto(TUNNEL);
    await gateState(page, "needs-enroll");
    check("phone tunnel: enrolment opens the session", !!(await enrol(page, CODES.tunnel)));
    const pControl = page.locator('[data-testid="console-host-control-toggle"]');
    await pControl.tap();
    await until(async () => (await pControl.getAttribute("aria-pressed")) === "true");
    await surface("tunnel", "lock");
    await until(async () => (await page.locator('[data-testid="console-host-surface"]').getAttribute("data-surface")) === "lock");
    check("phone tunnel: on the lock screen Control is dimmed: unlock or sign in over Tailscale",
      !!(await until(async () => (await pControl.getAttribute("aria-disabled")) === "true", 3000))
        && (await page.locator('[data-testid="console-host-control-hint"]').innerText().catch(() => "")) === "Unlock or sign in over Tailscale");
    await page.getByRole("button", { name: "More" }).tap();
    const phonePrivacy = page.locator('[data-testid="remote-desktop-mobile-privacy-toggle"]');
    check("phone tunnel: privacy mode is dimmed too",
      !!(await until(async () => (await phonePrivacy.getAttribute("aria-disabled")) === "true", 3000)));
    await shot(page, "phone-390-tunnel-lock-control-dimmed");
    await phonePrivacy.tap({ force: true });
    check("phone tunnel: tapping it anyway says it needs full rights, and the More panel closes",
      !!(await escapeReason(page, "privacy")) && (await page.locator('[data-testid="remote-desktop-mobile-settings"]').count()) === 0);
    await closeEscape(page);
    await pControl.tap({ force: true });
    check("phone tunnel: tapping the dimmed Control says the machine is locked", !!(await escapeReason(page, "locked")));
    await closeEscape(page);
    const tunnelBefore = await presses("tunnel");
    const b3 = await page.locator('[data-testid="remote-desktop-mobile-stage-container"]').boundingBox();
    await page.touchscreen.tap(b3.x + b3.width / 2, b3.y + b3.height / 2);
    check("phone tunnel: a tap on the lock screen is refused, and the panel says why",
      !!(await escapeReason(page, "locked")) && (await presses("tunnel")) === tunnelBefore);
    const phonePanel = await escapePanel(page);
    check("phone tunnel: Get Tailscale is offered, with how to get past the lock screen",
      phonePanel?.open === null && phonePanel?.get === "https://tailscale.com/download" && phonePanel?.extra === "Unlock or sign in over Tailscale", JSON.stringify(phonePanel));
    check("buttons with text in the panel are 26px on a phone", (await height(page, "console-host-escape-get-tailscale")) === 26,
      `${await height(page, "console-host-escape-get-tailscale")}px`);
    await shot(page, "phone-390-tunnel-lock-escape");
    // The panel sits over the middle of the picture; close it so the next tap reaches the machine.
    await closeEscape(page);
    await surface("tunnel", "uac");
    await until(async () => (await page.locator('[data-testid="console-host-surface"]').getAttribute("data-surface")) === "uac");
    await page.touchscreen.tap(b3.x + b3.width / 2, b3.y + b3.height / 2);
    check("phone tunnel: on the UAC prompt the panel says to answer it, not close it", !!(await escapeReason(page, "uac"))
      && (await escapePanel(page))?.title === "An administrator prompt (UAC) is waiting" && (await escapePanel(page))?.extra === "Answer it over Tailscale or at the machine"
      && (await page.locator('[data-testid="console-host-control-hint"]').innerText()) === "Answer it over Tailscale or at the machine");
    await shot(page, "phone-390-tunnel-uac-escape");
    const overlap = await page.evaluate(() => {
      const hint = document.querySelector('[data-testid="console-host-control-hint"]')?.getBoundingClientRect();
      const others = [...document.querySelectorAll("button")].filter((b) => b.closest('[data-testid="console-host-session-bar"]') === null)
        .map((b) => b.getBoundingClientRect()).filter((r) => r.top < 140);
      return !!hint && others.some((r) => r.left < hint.right && r.right > hint.left && r.top < hint.bottom && r.bottom > hint.top);
    });
    check("phone tunnel: the note beside Control is not covered by the file buttons", !overlap);
    await closeEscape(page);
    await surface("tunnel", "desktop");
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
