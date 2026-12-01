/**
 * Update channel — real browser end to end, against an isolated server whose only fake is the npm
 * registry's dist-tags answer (`latest` = the running version, `next` = the next minor's beta.1).
 *
 * Checks, at 1440x900, in a 660px split Settings window, and at 390x844:
 *   - the Stable/Beta toggle keeps its place (and its 28px / 26px height) when the channel, and
 *     with it the note beside the toggle, changes;
 *   - Settings → General shows the channel as Stable on a fresh install, and the status-bar chip
 *     offers nothing (a stable machine is never offered the beta on `next`);
 *   - switching to Beta stores `update_channel` = "beta" in the database the supervisor and the
 *     CLI read, and offers the beta at once, in the pane and on the chip;
 *   - the chip's popover names it a beta and shows the beta's one line from the changelog, while
 *     the stable sections stay; a stable machine's popover never shows the beta's line;
 *   - switching back to Stable withdraws the offer.
 *
 * Run in the capped image (see tests/e2e/docker/Dockerfile):
 *   docker run --rm --cpus=4 --memory=6g --ulimit core=0 -v <repo>:/app:ro -v ppm-e2e-nm:/app/node_modules \
 *     -v <out>:/out -w /app -e IS_SANDBOX=1 -e PPM_UPDATE_CHANNEL_SHOTS=/out ppm-e2e-chromium:bun-1.4.4 \
 *     sh -c 'bun install --frozen-lockfile && node tests/e2e/update-channel-e2e.mjs'
 */
import { mkdir } from "node:fs/promises";
import { join, resolve } from "node:path";
import { createHtmlPreviewHarness } from "./fixtures/html-preview-harness.mjs";
import { instantInstrumentation, until } from "./fixtures/new-chat-instant-helpers.mjs";

const PROJECT = "ppm-channel";
const harness = await createHtmlPreviewHarness({ serverScript: "tests/e2e/fixtures/update-channel-server.ts" });
const SHOTS = resolve(process.env.PPM_UPDATE_CHANNEL_SHOTS ?? join(harness.artifacts, "update-channel"));
await mkdir(SHOTS, { recursive: true });

const failures = [];
const check = (name, ok, detail = "") => {
  console.log(`${ok ? "PASS" : "FAIL"} ${name}${detail ? ` — ${detail}` : ""}`);
  if (!ok) failures.push(name);
};

const state = () => fetch(`${harness.api}/__update-test/state`).then((r) => r.json());
const upgradeStatus = () => fetch(`${harness.api}/api/upgrade`).then((r) => r.json()).then((b) => b.data);

try {
  const created = await fetch(`${harness.api}/api/projects`, {
    method: "POST", headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ path: harness.project, name: PROJECT }),
  });
  if (!created.ok) throw new Error(`project add failed: ${created.status}`);
  const { version, beta } = await state();
  console.log(`running v${version}; fake registry: latest=${version} next=${beta}`);

  // The published changelog, as raw.githubusercontent.com would serve it: the beta's one-line
  // section above the running version's full one.
  const changelog = [
    "# Changelog", "",
    `## [${beta}] - 2026-12-02`, "", "- **Release channels**: betas reach machines on the beta channel first.", "",
    `## [${version}] - 2026-11-30`, "", "### Fixed", "", "- **No approval card for a chat replying to the session that asked it.**", "",
  ].join("\n");

  const api0 = await upgradeStatus();
  check("API: a fresh install is on stable", api0.channel === "stable", JSON.stringify(api0));
  check("API: stable is not offered the beta on next", api0.availableVersion === null, String(api0.availableVersion));

  for (const device of [
    { name: "desktop", viewport: { width: 1440, height: 900 }, phone: false, chip: true },
    // The narrowest split Settings: the window just past the 640px split breakpoint, so the pane
    // beside the category rail is at its tightest.
    { name: "narrow", viewport: { width: 1440, height: 900 }, phone: false, chip: false, windowWidth: 660 },
    { name: "phone", viewport: { width: 390, height: 844 }, phone: true, chip: false },
  ]) {
    const context = await harness.browser.newContext({
      viewport: device.viewport,
      ...(device.phone ? { isMobile: true, hasTouch: true, deviceScaleFactor: 2 } : { deviceScaleFactor: 1 }),
    });
    await context.addInitScript(instantInstrumentation, { api: harness.api, blockStorage: false });
    await context.route(/raw\.githubusercontent\.com\/.*CHANGELOG\.md/, (route) =>
      route.fulfill({ status: 200, contentType: "text/plain", body: changelog }));
    const page = await context.newPage();
    const errors = [];
    page.on("pageerror", (e) => errors.push(String(e)));

    await page.goto(`${harness.web}/project/${PROJECT}?openSettings=general`);
    const pane = page.locator('[data-testid="update-channel-setting"]:visible').first();
    await pane.waitFor({ timeout: 30000 });
    const radio = (name) => pane.getByRole("radio", { name });
    // The pane scrolls inside the Settings window; centre the whole section before each shot.
    const showPane = () => pane.evaluate((el) => el.scrollIntoView({ block: "center" }));
    // A click on the popover's full-page backdrop closes it, the way a person dismisses it.
    const closePopover = () => page.locator("div.fixed.inset-0.z-40").first().click({ position: { x: 10, y: 10 } });
    if (device.windowWidth) {
      await page.evaluate(async (w) => {
        const { useWindowStore } = await import("/components/floating-window/window-store.ts");
        const s = useWindowStore.getState();
        const win = Object.values(s.windows).find((x) => x.kind === "settings");
        if (!win) throw new Error("no Settings window");
        s.resize(win.id, { ...win.rect, x: 360, w });
      }, device.windowWidth);
      // The window animates to its new size; measure only once it has got there.
      const shellBox = () => page.locator('[data-testid="settings-window"]').first().boundingBox();
      await until("the Settings window to narrow", async () => ((await shellBox())?.width ?? 9999) <= device.windowWidth, { timeout: 10000 })
        .catch(() => {});
      await page.waitForTimeout(400); // settle: no transition still running when the toggle is measured
      const shell = await shellBox();
      check(`${device.name}: Settings window is split at ~${device.windowWidth}px`,
        !!shell && shell.width >= 640 && shell.width <= device.windowWidth, JSON.stringify(shell));
    }
    // Where the toggle sits inside the section, so scrolling the pane does not count as a move.
    const toggleBox = () => pane.evaluate((el) => {
      const t = el.querySelector('[data-testid="update-channel-toggle"]').getBoundingClientRect();
      const p = el.getBoundingClientRect();
      const b = el.querySelector('[role="radio"]').getBoundingClientRect();
      return { x: Math.round(t.left - p.left), y: Math.round(t.top - p.top), w: Math.round(t.width), h: Math.round(t.height), button: Math.round(b.height) };
    });
    const same = (a, b) => a.x === b.x && a.y === b.y && a.w === b.w && a.h === b.h;
    await until("the channel to load", async () => (await radio("Stable").getAttribute("aria-checked")) === "true", { timeout: 15000 });
    await showPane();
    check(`${device.name}: Stable is selected on a fresh install`, (await radio("Stable").getAttribute("aria-checked")) === "true");
    const atStable = await toggleBox();
    const wantButton = device.phone ? 26 : 28; // design-guidelines §3: text buttons 28px, 26px on a phone
    check(`${device.name}: toggle buttons are ${wantButton}px tall`, atStable.button === wantButton, JSON.stringify(atStable));
    check(`${device.name}: toggle sits on the title's row, right-aligned`, atStable.y === 0 && atStable.x > 0, JSON.stringify(atStable));
    await page.screenshot({ path: join(SHOTS, `${device.name}-stable.png`) });

    // Switch to beta.
    await radio("Beta").click();
    await until("the beta to be offered in the pane", async () => (await pane.innerText()).includes(`v${beta} is available`), { timeout: 15000 });
    check(`${device.name}: Beta is selected after the click`, (await radio("Beta").getAttribute("aria-checked")) === "true");
    const atBeta = await toggleBox();
    check(`${device.name}: toggle does not move switching Stable → Beta`, same(atStable, atBeta), `${JSON.stringify(atStable)} → ${JSON.stringify(atBeta)}`);
    const stored = (await state()).stored;
    check(`${device.name}: update_channel stored as "beta" in the database`, stored === JSON.stringify("beta"), String(stored));
    const api1 = await upgradeStatus();
    check(`${device.name}: API offers the beta on the beta channel`, api1.channel === "beta" && api1.availableVersion === beta, JSON.stringify(api1));
    await showPane();
    await page.screenshot({ path: join(SHOTS, `${device.name}-beta.png`) });

    if (device.chip) {
      // The status-bar chip re-checks on the switch: it now offers the beta.
      const chip = page.locator('button[title^="Update available"]').first();
      await chip.waitFor({ timeout: 15000 });
      check("desktop: the chip offers the beta right after the switch", (await chip.getAttribute("title")) === `Update available: v${beta}`);
      await chip.click();
      await page.locator("text=Beta available").first().waitFor({ timeout: 15000 });
      // The notes load after the popover opens: wait for the beta's line rather than sampling it.
      const line = await page.locator("text=betas reach machines on the beta channel first").first()
        .waitFor({ timeout: 15000 }).then(() => true, () => false);
      check("desktop: the popover names a beta and shows its one line", line);
      await page.screenshot({ path: join(SHOTS, "desktop-beta-popover.png") });
      await closePopover();
    }

    // Back to stable: the offer is withdrawn.
    if (!(await pane.isVisible())) {
      await page.goto(`${harness.web}/project/${PROJECT}?openSettings=general`);
      await pane.waitFor({ timeout: 30000 });
    }
    await radio("Stable").click();
    await until("the stable answer in the pane", async () => (await pane.innerText()).includes("newest stable version"), { timeout: 15000 });
    const backAtStable = await toggleBox();
    check(`${device.name}: toggle does not move switching Beta → Stable`, same(atStable, backAtStable), `${JSON.stringify(atStable)} → ${JSON.stringify(backAtStable)}`);
    const api2 = await upgradeStatus();
    check(`${device.name}: back on stable, nothing is offered`, api2.channel === "stable" && api2.availableVersion === null, JSON.stringify(api2));
    check(`${device.name}: update_channel stored as "stable"`, (await state()).stored === JSON.stringify("stable"));
    if (device.chip) {
      await until("the chip to drop the beta", async () => (await page.locator('button[title^="Update available"]').count()) === 0, { timeout: 15000 });
      check("desktop: the chip no longer offers the beta", true);
      // A stable machine's popover shows the stable notes and never the beta's line.
      await page.locator('button[title^="PPM v"]').first().click();
      await page.locator("text=Release notes").first().waitFor({ timeout: 15000 });
      await until("the notes to load", async () => (await page.locator("text=No approval card for a chat replying").count()) > 0, { timeout: 15000 });
      check("desktop: a stable machine's popover hides the beta's line",
        (await page.locator("text=betas reach machines on the beta channel first").count()) === 0);
      await page.screenshot({ path: join(SHOTS, "desktop-stable-popover.png") });
    }
    check(`${device.name}: no page errors`, errors.length === 0, errors.join(" | "));
    await context.close();
  }
} catch (error) {
  failures.push(`crashed: ${error?.stack ?? error}`);
  console.log(`FAIL crashed — ${error?.stack ?? error}`);
} finally {
  await harness.browser.close().catch(() => {});
  await harness.cleanup();
}

console.log(`\nScreenshots: ${SHOTS}`);
if (failures.length) {
  console.log(`${failures.length} check(s) failed`);
  process.exit(1);
}
console.log("All update channel checks passed");
