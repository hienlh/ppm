// p164 rail e2e: the pinned rail, "⋯ More", right-click, Customize rail, the short-window overflow,
// Classic rail (right-click and Settings → Appearance) and BETA/NEW until first opened.
//
// Drives a PPM already running on a fresh home with this branch's web build:
//   PPM_RS_HOME=<scratch> <ppm> init -y --no-auth -p <even port> --scan <a git repo>
//   PPM_RS_HOME=<scratch> <ppm> __serve__ <port> 127.0.0.1      (its dist/web = this build)
//   PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> node tests/e2e/rail-more-e2e.mjs <port> <shots dir>
// A second run needs a fresh home: the seen tags and placements it sets are kept.
import { mkdirSync } from "node:fs";

const need = (k) => process.env[k] || (console.error(`${k} is not set`), process.exit(2));
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));
const [port, shots] = [process.argv[2], process.argv[3]];
mkdirSync(shots, { recursive: true });
const base = `http://127.0.0.1:${port}`;

let passed = 0;
const failures = [];
function check(name, ok, detail = "") {
  if (ok) { passed++; console.log(`PASS ${name}`); }
  else { failures.push(name); console.log(`FAIL ${name} ${detail}`); }
}

const browser = await chromium.launch({ executablePath: need("CHROME") });
const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
const page = await ctx.newPage();
const prefPuts = [];
page.on("request", (r) => {
  if (r.url().endsWith("/api/settings/ui-prefs") && r.method() === "PUT") prefPuts.push(JSON.parse(r.postData() || "{}"));
});
page.on("pageerror", (e) => console.log("pageerror", e.message));

async function dismissPopups() {
  for (const name of ["Maybe later", "Later", "Skip"]) {
    const b = page.getByRole("button", { name, exact: true });
    if (await b.count()) await b.first().click().catch(() => {});
  }
}
const railIds = () => page.$$eval('[data-rail="pinned"] [data-rail-item]', (els) => els.map((e) => e.getAttribute("data-rail-item")));
const footIds = () => page.$$eval('[data-rail="pinned"] [data-rail-util]', (els) => els.map((e) => e.getAttribute("data-rail-util")));
const settle = (ms = 600) => page.waitForTimeout(ms);

await page.goto(base, { waitUntil: "networkidle" });
await settle(1500);
await dismissPopups();
await settle(500);

// 1. Default pinned set.
check("pinned rail is the default", await page.locator('[data-rail="pinned"]').count() === 1);
const panels = await railIds();
check("default panels + More", JSON.stringify(panels) === JSON.stringify(["history", "tasks", "specs", "explorer", "search", "git", "database", "tunnels", "more"]), JSON.stringify(panels));
const foot = await footIds();
check("footer windows include Assistant and Schedules, nothing in More's list", foot.includes("w:assistant") && foot.includes("w:schedules") && !foot.includes("w:logs") && !foot.includes("w:cloud"), JSON.stringify(foot));
check("Schedules shows no count on the rail", await page.locator('[data-rail-util="w:schedules"] [data-rail-count]').count() === 0);
check("the bell's count is not red", await page.locator('[data-rail="pinned"] .bg-error').count() === 0);
await page.screenshot({ path: `${shots}/40-pinned-default-1440x900.png` });

// 2. BETA/NEW until first opened: the Assistant's NEW goes once it is opened.
const assistantNew = page.locator('[data-rail-util="w:assistant"] [aria-label="new"]');
check("Assistant shows NEW before it is opened", await assistantNew.count() === 1);
await page.locator('[data-rail-util="w:assistant"]').click();
await settle(800);
check("Assistant's NEW is gone once opened", await assistantNew.count() === 0);
await page.keyboard.press("Escape");
await page.locator('[data-rail-util="w:assistant"]').click(); // toggle it closed again
await settle(600);

// 3. More: panels/windows groups, pin moves an item onto the rail.
await page.locator('[data-rail-item="more"]').click();
await settle();
const menu = page.locator("[data-rail-more-menu]");
check("More opens", await menu.count() === 1);
const moreItems = await menu.locator("[data-more-item]").evaluateAll((els) => els.map((e) => e.getAttribute("data-more-item")));
check("More lists the unpinned items", ["journal", "designs", "teams", "ai-resources", "w:cloud", "w:files", "w:learning", "w:logs"].every((id) => moreItems.includes(id)), JSON.stringify(moreItems));
check("More has Panels and Windows headings", (await menu.textContent()).includes("Panels") && (await menu.textContent()).includes("Windows"));
await page.screenshot({ path: `${shots}/41-more-open-1440x900.png` });
await menu.locator('[data-more-pin="journal"]').click();
await settle();
await page.keyboard.press("Escape");
await settle(300);
check("pin puts Journal on the rail", (await railIds()).includes("journal"));
await settle(500);
check("placement synced as a ui pref", prefPuts.some((p) => p.railPlacements && p.railPlacements.journal === "rail"), JSON.stringify(prefPuts.slice(-3)));

// 4. Right-click: Hide from rail, then Customize puts it back.
await page.locator('[data-rail-item="journal"]').click({ button: "right" });
await settle(400);
check("right-click menu opens", await page.locator("[data-rail-item-menu]").count() === 1);
const menuText = await page.locator("[data-rail-item-menu]").textContent();
check("right-click menu has the four actions", ["Hide from rail", "Move to More", "Customize rail…", "Show all (classic rail)"].every((t) => menuText.includes(t)), menuText);
await page.screenshot({ path: `${shots}/42-rightclick-1440x900.png` });
await page.locator('[data-rail-menu="hide"]').click();
await settle();
check("Hide removes Journal from the rail", !(await railIds()).includes("journal"));
await page.locator('[data-rail-item="more"]').click();
await settle(400);
check("a hidden item is not in More", await page.locator('[data-more-item="journal"]').count() === 0);
await page.getByText("Customize rail…", { exact: true }).click();
await settle();
const journalRow = page.locator('[data-customize-item="journal"]');
check("Customize lists the hidden item as Hidden", (await journalRow.locator('[aria-checked="true"]').textContent()) === "Hidden");
check("Customize says hidden items' alerts are not shown", await page.locator("[data-customize-hidden-note]").count() === 1);
await page.screenshot({ path: `${shots}/43-customize-1440x900.png` });
await page.getByRole("button", { name: "Reset to default" }).click();
await settle(400);
check("Reset puts Journal back in More", (await journalRow.locator('[aria-checked="true"]').textContent()) === "More");
await page.getByRole("button", { name: "Done" }).click();
await settle();

// 4b. Hiding the open section keeps its button until it is closed (review n2).
await page.locator('[data-rail-item="history"]').click({ button: "right" });
await settle(300);
await page.locator('[data-rail-menu="hide"]').click();
await settle();
check("the open section stays on the rail after Hide", (await railIds()).includes("history"));
await page.locator('[data-rail-item="history"]').click(); // closes the sidebar
await settle();
check("closed, the hidden section leaves the rail", !(await railIds()).includes("history"));
await page.locator('[data-rail-item="more"]').click({ button: "right" }); // More's right-click opens Customize
await settle();
await page.getByRole("button", { name: "Reset to default" }).click();
await settle(300);
await page.getByRole("button", { name: "Done" }).click();
await settle();
check("Reset brings the section back", (await railIds()).includes("history"));
await page.locator('[data-rail-item="history"]').click(); // open the sidebar again
await settle();

// 5. A short window: the bottom panels go into More; Git and Ports stay.
await page.setViewportSize({ width: 1440, height: 560 });
await settle(800);
const shortPanels = await railIds();
check("short window keeps Git and Ports", shortPanels.includes("git") && shortPanels.includes("tunnels"), JSON.stringify(shortPanels));
check("short window overflows something", shortPanels.length < 9, JSON.stringify(shortPanels));
const overflowed = ["database", "search", "explorer", "specs", "tasks"].filter((id) => !shortPanels.includes(id));
await page.locator('[data-rail-item="more"]').click();
await settle();
check("an overflowed item is listed in More, without a pin",
  overflowed.length > 0
  && await page.locator(`[data-more-item="${overflowed[0]}"]`).count() === 1
  && await page.locator(`[data-more-pin="${overflowed[0]}"]`).count() === 0, JSON.stringify(overflowed));
await page.screenshot({ path: `${shots}/44-short-1440x560-more-open.png` });
await page.keyboard.press("Escape");
await settle(300);
await page.screenshot({ path: `${shots}/45-short-1440x560.png` });
// Like anh's screenshot: a narrow, tall window.
await page.setViewportSize({ width: 420, height: 1100 });
await settle(800);
await page.screenshot({ path: `${shots}/46-narrow-420x1100.png` });
await page.setViewportSize({ width: 1440, height: 900 });
await settle(800);

// 6. Show all (classic rail), then the Settings switch brings the pinned rail back.
await page.locator('[data-rail-item="git"]').click({ button: "right" });
await settle(300);
await page.locator('[data-rail-menu="classic"]').click();
await settle();
check("Show all switches to the classic rail", await page.locator('[data-rail="pinned"]').count() === 0);
const classicCount = await page.locator("[data-rail-item]").count();
check("classic rail shows every panel", classicCount >= 12, String(classicCount));
await page.screenshot({ path: `${shots}/47-classic-1440x900.png` });
await page.getByRole("button", { name: "Settings", exact: true }).last().click();
await settle(1200);
await page.getByText("Appearance", { exact: true }).first().click();
await settle(800);
const sw = page.getByRole("switch", { name: "Classic rail" });
check("Appearance has the Classic rail switch, on", await sw.count() >= 1 && (await sw.first().getAttribute("aria-checked")) === "true");
await sw.first().scrollIntoViewIfNeeded();
await page.screenshot({ path: `${shots}/48-settings-classic-switch.png` });
await sw.first().click();
await settle(600);
check("switching it off brings the pinned rail back", await page.locator('[data-rail="pinned"]').count() === 1);
await settle(500);
check("classic synced as a ui pref", prefPuts.some((p) => p.railClassic === false) && prefPuts.some((p) => p.railClassic === true));
check("seen tag synced as a ui pref", prefPuts.some((p) => Array.isArray(p.seenFeatureBadges) && p.seenFeatureBadges.includes("assistant")));

console.log(`\n${passed} passed, ${failures.length} failed${failures.length ? ": " + failures.join("; ") : ""}`);
await browser.close();
process.exit(failures.length ? 1 : 0);
