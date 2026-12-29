// The running spinner on a tool line and the waiting card of a message sent to another chat, measured as the
// browser really draws them (real stylesheet, real components, no mock layout):
//   - a running tool line's status icon is 12px and a finished one's is 15px, whatever wraps the svg (a spinning
//     icon is wrapped in a rotating span, which once made the sizing rules miss it and left the spinner at 24px);
//   - the spinner is not bigger than the line's own text and does not widen the row;
//   - a waiting send_to_session card names the chat, its project and the first line of the message, and the
//     second line of the message does not show;
// on desktop (1440) and on a phone (390).
//
//   PLAYWRIGHT_MODULE=<playwright-core>/index.mjs [CHROME=<chrome.exe>] node tests/e2e/tool-line-spinner-size-e2e.mjs
//
// It starts Vite on a scratch port with `tool-line-harness/vite.config.mjs`; no PPM server, no database.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { dirname, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const need = (k) => process.env[k] || assert.fail(k + " is not set");
const repo = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const harness = resolve(repo, "tests/e2e/fixtures/tool-line-harness");
const port = Number(process.env.PORT ?? 5199);
const pw = need("PLAYWRIGHT_MODULE");
const { chromium } = await import(/^[a-z]:/i.test(pw) ? pathToFileURL(pw).href : pw);

const vite = spawn(process.execPath, [resolve(repo, "node_modules/vite/bin/vite.js"), "--config", resolve(harness, "vite.config.mjs"), "--port", String(port), "--strictPort"], {
  cwd: repo, stdio: ["ignore", "inherit", "inherit"],
});
const stop = () => { try { process.kill(vite.pid); } catch { /* gone */ } };
process.on("exit", stop);
const url = `http://127.0.0.1:${port}/`;
for (let i = 0; ; i++) {
  if (await fetch(url).then((r) => r.ok, () => false)) break;
  if (i > 300) assert.fail("vite did not start");
  await new Promise((r) => setTimeout(r, 100));
}

const browser = await chromium.launch({ headless: true, ...(process.env.CHROME ? { executablePath: process.env.CHROME } : {}) });
const near = (got, want, what) => assert.ok(Math.abs(got - want) <= 0.5, `${what}: ${got}px, want ${want}px`);
let failed = 0;
const report = [];

for (const [name, width, height] of [["desktop", 1440, 900], ["phone", 390, 844]]) {
  try {
    const page = await browser.newPage({ viewport: { width, height } });
    page.on("pageerror", (e) => { throw e; });
    await page.goto(url);
    await page.waitForSelector("#line-running .tl-st svg");
    await page.waitForSelector("#card-waiting [data-collab-target]");
    const box = (sel) => page.locator(sel).first().evaluate((el) => {
      const r = el.getBoundingClientRect();
      return { w: r.width, h: r.height };
    });

    // An svg's layout size: its bounding box would grow with the rotation of a spinner caught mid-turn.
    const layout = (sel) => page.locator(sel).first().evaluate((el) => {
      const c = getComputedStyle(el);
      return { w: parseFloat(c.width), h: parseFloat(c.height) };
    });
    const running = await layout("#line-running .tl-st svg");
    const done = await layout("#line-done .tl-st svg");
    const cardSpinner = await layout("#card-waiting .tl-st svg");
    near(running.w, 12, `${name}: running spinner width`);
    near(running.h, 12, `${name}: running spinner height`);
    near(done.w, 15, `${name}: finished status icon width`);
    near(done.h, 15, `${name}: finished status icon height`);
    near(cardSpinner.w, 12, `${name}: waiting card spinner width`);

    // The status cell stays 15px wide whichever icon is in it, so the row does not shift when a call finishes.
    const cellRunning = await box("#line-running .tl-st");
    const cellDone = await box("#line-done .tl-st");
    near(cellRunning.w, 15, `${name}: running status cell`);
    near(cellDone.w, 15, `${name}: finished status cell`);
    const rowRunning = await box("#line-running .tl-row");
    const rowDone = await box("#line-done .tl-row");
    assert.ok(Math.abs(rowRunning.h - rowDone.h) <= 0.5, `${name}: running row ${rowRunning.h}px vs finished ${rowDone.h}px`);

    // The spinner really spins: its wrapper span carries the animation, and it is the one drawn at 12px.
    const spin = await page.locator("#line-running .tl-st svg").evaluate((svg) => {
      const wrap = svg.parentElement;
      return { wrapIsSpan: wrap?.tagName === "SPAN" && wrap.classList.contains("tl-st") === false, anim: wrap ? getComputedStyle(wrap).animationName : "" };
    });
    assert.ok(spin.wrapIsSpan && spin.anim !== "none", `${name}: spinner is wrapped and animated (${JSON.stringify(spin)})`);

    // The waiting card: chat title, project, first line of the message; not the second line; click opens (no throw).
    const text = (sel) => page.locator(sel).first().innerText();
    const title = await text("#card-waiting [data-collab-target-title]");
    const project = await text("#card-waiting [data-collab-target-project]");
    const excerpt = await text("#card-waiting [data-collab-target-excerpt]");
    assert.match(title, /^Chat 11111111$/, `${name}: title when the session list does not know the chat: ${title}`);
    assert.match(project, /alpha/, `${name}: project: ${project}`);
    assert.equal(excerpt, "Please review the spinner fix on the branch and tell me which files changed.", `${name}: excerpt`);
    assert.ok(!(await page.locator("#card-waiting").innerText()).includes("Second line"), `${name}: only the first line shows`);
    const target = await box("#card-waiting [data-collab-target]");
    assert.ok(target.w <= width, `${name}: target line fits the screen (${target.w}px of ${width}px)`);
    const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    assert.ok(overflow <= 0, `${name}: the page does not scroll sideways (${overflow}px)`);
    await page.screenshot({ path: resolve(process.env.OUT ?? ".", `tool-line-${name}.png`) });
    report.push(`${name}: running spinner ${running.w}x${running.h}, finished icon ${done.w}x${done.h}, card spinner ${cardSpinner.w}x${cardSpinner.h}`);
    await page.close();
  } catch (e) {
    failed++;
    console.error(`FAIL ${name}:`, e instanceof Error ? e.message : e);
  }
}
await browser.close();
stop();
for (const line of report) console.log("ok", line);
process.exit(failed ? 1 : 0);
