// Layout check of the approval cards (ppm/378): the label/value rows follow the CARD's own width, not the window's. Real components are
// rendered to static HTML (fixtures/render-approval-cards.tsx) and laid out in Chrome with the app's own stylesheet at slot widths 360,
// 480, 720 and 960 (a ~1000px floating Assistant panel), in a 1400px viewport so only the card's width changes. The `legacy` case is the old
// markup and must reproduce the report (a value column squeezed to a character), which proves the check can see it.
// Asserts: no horizontal overflow, no value cell narrower than ~4 characters (a real 2-column value is at least 10rem), a label column of at
// most 11rem, every button inside its card. Screenshots go to <shots dir>.
// Usage: PLAYWRIGHT_MODULE=<index.mjs> CHROME=<chrome.exe> node approval-card-layout-e2e.mjs <web dist dir> <shots dir>
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdirSync, readFileSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const need = (k) => process.env[k] || assert.fail(k + " is not set");
const dist = resolve(process.argv[2] ?? assert.fail("web dist dir"));
const shots = resolve(process.argv[3] ?? assert.fail("shots dir"));
mkdirSync(shots, { recursive: true });
const html = mkdtempSync(join(tmpdir(), "ppm378-"));
const fixture = join(dirname(fileURLToPath(import.meta.url)), "fixtures", "render-approval-cards.tsx");
const made = spawnSync(process.env.BUN ?? "bun", [fixture, html, dist], { encoding: "utf8" });
assert.equal(made.status, 0, "render failed: " + made.stdout + made.stderr);
const cases = JSON.parse(readFileSync(join(html, "index.json"), "utf8"));
assert.ok(["settings", "short", "shell", "legacy"].every((c) => cases.includes(c)), "cases rendered: " + cases);
console.log("cases: " + cases.join(", "));

const { chromium } = await import(need("PLAYWRIGHT_MODULE"));
const browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
const page = await browser.newPage({ viewport: { width: 1400, height: 1100 } });
const errors = [];
page.on("pageerror", (e) => errors.push(String(e)));
const WIDTHS = [360, 480, 720, 960];
const measure = () => page.evaluate(() => {
  const slot = document.querySelector("#slot");
  const card = slot.firstElementChild;
  const cardRect = card.getBoundingClientRect();
  const rem = parseFloat(getComputedStyle(document.documentElement).fontSize);
  const rows = [...slot.querySelectorAll("[data-fact-value], dd")].map((dd) => {
    const dt = dd.previousElementSibling;
    const r = dd.getBoundingClientRect();
    const l = dt ? dt.getBoundingClientRect() : null;
    const px = parseFloat(getComputedStyle(dd).fontSize);
    return { w: r.width, h: r.height, labelW: l ? l.width : 0, twoColumns: !!l && r.left > l.left + 20, charPx: px * 0.6, text: dd.textContent.slice(0, 24) };
  });
  const buttons = [...slot.querySelectorAll("button")].map((b) => { const r = b.getBoundingClientRect(); return { left: r.left - cardRect.left, right: cardRect.right - r.right, w: r.width, text: b.textContent.trim().slice(0, 24) }; });
  return { slotScroll: slot.scrollWidth - slot.clientWidth, pageScroll: document.documentElement.scrollWidth - innerWidth, rem, cardW: cardRect.width, rows, buttons };
});

const legacy = {};
for (const name of cases) {
  for (const width of WIDTHS) {
    await page.goto(pathToFileURL(join(html, name + ".html")).href);
    await page.waitForLoadState("load");
    await page.evaluate((w) => { document.querySelector("#slot").style.width = w + "px"; }, width);
    await page.waitForTimeout(120);
    const m = await measure();
    const at = `${name} @${width}`;
    await page.screenshot({ path: join(shots, `${name}-${width}.png`), clip: { x: 0, y: 0, width: Math.max(width + 24, 400), height: Math.min(1100, 900) } });
    if (name === "legacy") { legacy[width] = Math.min(...m.rows.map((r) => r.w)); continue; }
    assert.ok(m.slotScroll <= 1 && m.pageScroll <= 1, `${at}: horizontal overflow (slot ${m.slotScroll}, page ${m.pageScroll})`);
    for (const r of m.rows) {
      assert.ok(r.w >= 4 * r.charPx, `${at}: a value cell is ${Math.round(r.w)}px wide (under 4 characters): "${r.text}"`);
      if (r.twoColumns) {
        assert.ok(r.w >= 10 * m.rem - 1, `${at}: a two-column value is ${Math.round(r.w)}px, under 10rem`);
        assert.ok(r.labelW <= 11 * m.rem + 1, `${at}: a label column is ${Math.round(r.labelW)}px, over 11rem`);
      } else {
        assert.ok(r.w >= m.cardW * 0.6, `${at}: a stacked value is only ${Math.round(r.w)}px of a ${Math.round(m.cardW)}px card`);
      }
    }
    for (const b of m.buttons) assert.ok(b.left >= -1 && b.right >= -1, `${at}: button "${b.text}" sticks out of the card (left ${Math.round(b.left)}, right ${Math.round(b.right)})`);
    // the layout is by the card: 360 stacks, 720 and 960 are two columns, wherever the viewport is
    if (name === "settings" && m.rows.length) {
      assert.equal(m.rows[0].twoColumns, width >= 480, `${at}: two columns exactly when the card is wide enough`);
    }
  }
}
console.log("legacy minimum value-cell width by slot width: " + JSON.stringify(legacy));
assert.ok(legacy[360] < 40, "the control reproduces the report: the old markup squeezes a value cell to " + legacy[360] + "px at 360");
assert.deepEqual(errors, [], "page errors");
await browser.close();
console.log("PASS approval-card-layout: " + cases.filter((c) => c !== "legacy").join(", ") + " at " + WIDTHS.join("/") + "px, no overflow, values never under 4 characters, buttons inside");
process.exit(0);
