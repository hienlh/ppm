// PPM's old Remote Desktop path when the PC shows a secure screen (ppm/175, reported from a phone
// on 06/12: opening an administrator PowerShell ended the viewer with ffmpeg's raw error).
//
// Against `fixtures/remote-desktop-legacy/server.ts`, which speaks the real wire protocol and plays
// a fixed H.264 file (nothing on this machine is captured or pressed), in real Chromium, at a
// 1440 desktop and a 390 phone:
//   - the picture decodes;
//   - the pinned quality rides inside `auth` and no `quality` message follows it, so connecting
//     no longer restarts ffmpeg a few ms after it started;
//   - when the host reports the secure screen: the panel says what is on the PC, with no ffmpeg
//     words and no Reconnect button;
//   - when the host reports it closed: the panel goes and new frames are decoded on the same
//     socket, with nothing pressed.
//
//   $env:PPM_PLAYWRIGHT_MODULE = "<playwright-core>/index.mjs"; $env:PPM_PLAYWRIGHT_CHANNEL = "chrome"
//   node tests/e2e/remote-desktop-secure-screen-e2e.mjs
// or in the capped image: PPM_PLAYWRIGHT_EXECUTABLE=<chromium> node tests/e2e/remote-desktop-secure-screen-e2e.mjs
import { spawn, execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const REPO = process.cwd();
const SHOTS = resolve(process.env.PPM_E2E_SHOTS || join(REPO, "plans/reports/screenshots-261206-ppm175"));
const PORT = Number(process.env.PORT || 5491);
const ORIGIN = `http://127.0.0.1:${PORT}`;
mkdirSync(SHOTS, { recursive: true });
const { chromium } = await import(pathToFileURL(process.env.PPM_PLAYWRIGHT_MODULE).href);

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(fn, ms = 10_000, step = 100) {
  const end = Date.now() + ms;
  for (;;) {
    try { const v = await fn(); if (v) return v; } catch { /* retry */ }
    if (Date.now() > end) return null;
    await sleep(step);
  }
}
let failures = 0;
function check(name, pass, detail = "") {
  if (!pass) failures++;
  console.log(`  [${pass ? "PASS" : "FAIL"}] ${name}${detail ? ` — ${detail}` : ""}`);
}

const work = mkdtempSync(join(tmpdir(), "ppm-rd-secure-"));
const pageDir = join(work, "page");
console.log("=== building the viewer page");
execFileSync("bun", ["x", "vite", "build", "--config", "tests/e2e/fixtures/remote-desktop-legacy/page/vite.legacy-page.config.ts"],
  { stdio: "inherit", env: { ...process.env, PPM_LEGACY_PAGE_OUT: pageDir } });

// A colourful baseline stream with a keyframe every 10 pictures, as the Console Host viewer e2e uses.
const h264 = join(work, "stream.h264");
execFileSync("ffmpeg", ["-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=30", "-frames:v", "60",
  "-c:v", "libx264", "-profile:v", "baseline", "-pix_fmt", "yuv420p", "-g", "10", "-bf", "0", "-f", "h264", h264]);

const server = spawn("bun", ["tests/e2e/fixtures/remote-desktop-legacy/server.ts"], {
  env: { ...process.env, PORT: String(PORT), PAGE_DIR: pageDir, H264_FILE: h264 }, stdio: ["ignore", "pipe", "inherit"],
});
await new Promise((ok, fail) => {
  server.stdout.on("data", (d) => { process.stdout.write(d); if (String(d).includes("mock on")) ok(); });
  server.on("exit", (c) => fail(new Error(`mock server exited ${c}`)));
});
console.log(`mock server pid ${server.pid}`);

const browser = await chromium.launch({
  ...(process.env.PPM_PLAYWRIGHT_EXECUTABLE ? { executablePath: process.env.PPM_PLAYWRIGHT_EXECUTABLE } : { channel: process.env.PPM_PLAYWRIGHT_CHANNEL || "chrome" }),
  headless: true,
  args: ["--no-sandbox"],
});

const secure = (active) => fetch(`${ORIGIN}/mock/secure?active=${active ? 1 : 0}`, { method: "POST" });
const mockState = async () => (await fetch(`${ORIGIN}/mock/state`)).json();

/** Distinct colours on a canvas sample: a decoded picture has many, a black one few. */
async function colours(page) {
  return page.evaluate(() => {
    const c = document.querySelector("canvas");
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

try {
  for (const { label, width, height, query, mobile } of [
    { label: "desktop 1440", width: 1440, height: 900, query: "", mobile: false },
    { label: "phone 390", width: 390, height: 844, query: "?view=phone", mobile: true },
  ]) {
    console.log(`=== ${label}`);
    await secure(false);
    const context = await browser.newContext({ viewport: { width, height }, isMobile: mobile, hasTouch: mobile, deviceScaleFactor: mobile ? 3 : 1 });
    await context.addInitScript(() => {
      localStorage.setItem("ppm-auth-token", "e2e-token");
      // A pinned rung, as a phone that chose "Optimize reaction time" has.
      localStorage.setItem("ppm-settings", JSON.stringify({ remoteDesktopQuality: "low" }));
    });
    const page = await context.newPage();
    const errors = [];
    page.on("pageerror", (e) => errors.push(String(e)));
    await page.goto(`${ORIGIN}/${query}`);

    const decoded = !!(await until(async () => (await colours(page)) > 8, 15_000));
    check(`${label}: the picture decodes`, decoded, decoded ? "" : JSON.stringify(await page.evaluate(() => {
      const c = document.querySelector("canvas");
      return { canvas: c ? `${c.width}x${c.height}` : null, conn: document.querySelector("[data-conn-state]")?.getAttribute("data-conn-state") };
    })));
    const st = await mockState();
    check(`${label}: the pinned quality rides inside auth`, st.auth?.quality?.preset === "low", JSON.stringify(st.auth?.quality ?? null));
    check(`${label}: no quality message follows auth (no ffmpeg restart on connect)`, !st.messages.includes("quality"), st.messages.join(",") || "none");
    await page.screenshot({ path: join(SHOTS, `legacy-${width}-streaming.png`) });

    await secure(true);
    const panel = page.locator('[data-testid="remote-desktop-secure-screen"]');
    check(`${label}: the secure screen panel shows`, !!(await until(() => panel.count(), 5_000)));
    const text = await panel.innerText().catch(() => "");
    check(`${label}: the panel says what is on the PC`, text.includes("secure screen") && text.includes("comes back by itself"));
    const pageText = await page.locator("body").innerText();
    check(`${label}: no ffmpeg words anywhere`, !/ffmpeg|pipe:1|Output file|error 5|Windows refused/i.test(pageText));
    check(`${label}: no Reconnect button`, (await page.getByRole("button", { name: /reconnect/i }).count()) === 0);
    // The panel must not cover the toolbar: on a phone Close has to stay reachable.
    const toolbarButton = mobile ? page.getByRole("button", { name: "Close" }).first() : page.locator('[data-testid="remote-desktop-settings-trigger"]');
    const reachable = await toolbarButton.evaluate((el) => {
      const r = el.getBoundingClientRect();
      const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
      return !!hit && (hit === el || el.contains(hit));
    }).catch(() => false);
    check(`${label}: the toolbar stays usable under the panel (${mobile ? "Close" : "settings"})`, reachable);
    await page.screenshot({ path: join(SHOTS, `legacy-${width}-secure-screen.png`) });

    const connectionsBefore = (await mockState()).connections;
    // Paint the canvas black, so only a frame decoded after the screen closes can colour it again.
    await page.evaluate(() => { const c = document.querySelector("canvas"); c.getContext("2d")?.fillRect?.(0, 0, c.width, c.height); });
    await secure(false);
    check(`${label}: the panel goes when the screen closes`, !!(await until(async () => (await panel.count()) === 0, 5_000)));
    check(`${label}: the picture comes back by itself`, !!(await until(async () => (await colours(page)) > 8, 10_000)));
    check(`${label}: on the same connection (nothing pressed, no reconnect)`, (await mockState()).connections === connectionsBefore);
    await page.screenshot({ path: join(SHOTS, `legacy-${width}-back.png`) });
    check(`${label}: no page errors`, errors.length === 0, errors.join(" | "));
    await context.close();
  }
} finally {
  await browser.close().catch(() => {});
  server.kill();
  console.log(`stopped mock server pid ${server.pid}`);
}
console.log(failures ? `\n${failures} check(s) FAILED` : "\nall checks passed");
process.exit(failures ? 1 : 0);
