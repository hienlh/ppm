// The waiting send_to_session card in the PPM Assistant's window (project `__assistant__`), drawn by the real transcript
// list on the real stylesheet and measured in a real browser, in a window the size of the Assistant's and on a phone:
//   - the card names the target chat ("QL Nxsys"), its project ("nxsys") and the first line of the question, all
//     read from PPM's chat index by session id (stubbed here) as soon as the wait starts;
//   - Open session and the title block are enabled, and nothing is drawn over them or over Stop waiting once the
//     transcript is scrolled to its foot (the round scroll button used to cover the corner of Stop waiting);
//   - a chat PPM does not list: Open session is disabled and the card says why, in text that is on screen.
//
//   PLAYWRIGHT_MODULE=<playwright-core>/index.mjs [CHROME=<chrome.exe>] node tests/e2e/assistant-waiting-card-e2e.mjs
//
// Starts Vite on a scratch port (`tool-line-harness/`); no PPM server, no database.
import assert from "node:assert/strict";
import { resolve } from "node:path";
import { startHarness } from "./fixtures/tool-line-harness/serve.mjs";

const TARGET = "213a63e0-1111-4222-8333-444455556666";
const listed = { sessions: [{ sessionId: TARGET, providerId: "claude", projectName: "nxsys", title: "QL Nxsys", phase: "idle" }] };
const { url, browser, stop } = await startHarness();
let failed = 0;
const report = [];
const out = process.env.OUT ?? ".";

/** Whether anything but `el` or its own children is on top at any corner or the centre of `el`. */
const coveredBy = (page, selector) => page.locator(selector).first().evaluate((el) => {
  const r = el.getBoundingClientRect();
  const pts = [[r.left + 2, r.top + 2], [r.right - 2, r.top + 2], [r.left + 2, r.bottom - 2], [r.right - 2, r.bottom - 2], [r.left + r.width / 2, r.top + r.height / 2]];
  return pts.map(([x, y]) => document.elementFromPoint(x, y)).filter((top) => top && !el.contains(top) && !top.contains(el))
    .map((top) => (top.getAttribute("aria-label") || top.tagName) + "." + String(top.className).slice(0, 40));
});

for (const [name, width, height] of [["assistant-window", 560, 640], ["phone", 390, 844]]) {
  for (const known of [true, false]) {
    const label = `${name}/${known ? "chat listed" : "chat unknown"}`;
    try {
      const page = await browser.newPage({ viewport: { width, height }, deviceScaleFactor: 2 });
      page.on("pageerror", (e) => { throw e; });
      await page.route("**/api/**", (route) => route.fulfill({
        contentType: "application/json",
        body: JSON.stringify({ ok: true, data: route.request().url().includes("/api/chat/sessions/status") ? (known ? listed : { sessions: [] }) : {} }),
      }));
      await page.goto(`${url}?scene=assistant-list`);
      await page.waitForSelector("[data-collab-waiting]", { timeout: 15000 });
      await page.waitForTimeout(500);
      // The transcript at its foot, where the scroll button sits over whatever comes last.
      await page.evaluate(() => { const s = document.querySelector(".chat-scroll-fade"); if (s) s.scrollTop = s.scrollHeight; });
      await page.waitForTimeout(300);
      const open = page.getByRole("button", { name: "Open session" });
      if (known) {
        await page.waitForSelector("[data-collab-target-title]");
        assert.equal(await page.locator("[data-collab-target-title]").innerText(), "QL Nxsys", `${label}: chat title`);
        assert.match(await page.locator("[data-collab-target-project]").innerText(), /nxsys/, `${label}: project`);
        assert.match(await page.locator("[data-collab-target-excerpt]").innerText(), /^Miu: anh vừa hỏi/, `${label}: question`);
        assert.equal(await open.isEnabled(), true, `${label}: Open session is enabled`);
        assert.deepEqual(await coveredBy(page, "button:has-text('Open session')"), [], `${label}: Open session is not covered`);
        assert.deepEqual(await coveredBy(page, "[data-collab-target]"), [], `${label}: the title block is not covered`);
      } else {
        await page.waitForSelector("[data-collab-open-blocked='unknown']");
        assert.equal(await open.isDisabled(), true, `${label}: Open session is off`);
        const why = await page.locator("[data-collab-open-blocked]").innerText();
        assert.match(why, /cannot be opened/, `${label}: the reason is in the card`);
        assert.equal(await page.locator("[data-collab-open-blocked]").isVisible(), true, `${label}: the reason is on screen`);
      }
      assert.deepEqual(await coveredBy(page, "button:has-text('Stop waiting')"), [], `${label}: Stop waiting is not covered`);
      // The scroll button is on screen and clear of the card's buttons.
      const puck = await page.locator("[data-chat-scroll-nav]").first().boundingBox();
      const stopBox = await page.locator("button:has-text('Stop waiting')").first().boundingBox();
      if (puck && stopBox && await page.locator("[data-chat-scroll-nav]").first().isVisible()) {
        const clear = puck.y >= stopBox.y + stopBox.height || puck.x >= stopBox.x + stopBox.width || puck.x + puck.width <= stopBox.x;
        assert.ok(clear, `${label}: the scroll button (${JSON.stringify(puck)}) overlaps Stop waiting (${JSON.stringify(stopBox)})`);
      }
      // Room under the last row: scrolled to the foot, the scroll button's top edge is at or below the end of the last
      // content (the trailing block's content box, or the spacer when nothing trails), so nothing at the end of the
      // transcript, a card's buttons included, sits under it.
      const room = await page.evaluate(() => {
        const sc = document.querySelector(".chat-scroll-fade");
        const tr = document.querySelector("[data-chat-trailing]");
        const spacer = sc.querySelector(":scope > div > div:last-child[aria-hidden]");
        const end = tr ? tr.getBoundingClientRect().bottom - parseFloat(getComputedStyle(tr).paddingBottom) : spacer?.getBoundingClientRect().top ?? NaN;
        const nav = document.querySelector("[data-chat-scroll-nav]");
        const visible = !!nav && getComputedStyle(nav).display !== "none";
        return { end, puckTop: visible ? nav.getBoundingClientRect().top : null, atFoot: sc.scrollHeight - sc.scrollTop - sc.clientHeight < 2 };
      });
      assert.ok(room.atFoot, `${label}: the transcript is scrolled to its foot`);
      assert.ok(Number.isFinite(room.end), `${label}: the end of the last content was found`);
      if (room.puckTop !== null) assert.ok(room.puckTop >= room.end - 0.5, `${label}: the scroll button (top ${room.puckTop}px) starts above the end of the last content (${room.end}px)`);
      const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
      assert.ok(overflow <= 0, `${label}: no sideways scroll (${overflow}px)`);
      await page.screenshot({ path: resolve(out, `assistant-waiting-${name}-${known ? "listed" : "unknown"}.png`) });
      report.push(label);
      await page.close();
    } catch (e) {
      failed++;
      console.error(`FAIL ${label}:`, e instanceof Error ? e.message : e);
    }
  }
}
await stop();
for (const line of report) console.log("ok", line);
process.exit(failed ? 1 : 0);
