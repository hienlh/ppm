// Feature-introduction e2e, part 2: putting the one screen off on three days leaves every feature
// on it off and marked NEW in Settings → Tools, where they can still be turned on (c); several
// screens open at once count one skip (g); and a switch already set counts as that feature's
// answer — saved through Settings before any device asked, set from the screen's own Settings
// link, or written with no route seeing it while a device shows the screen (d).
import assert from "node:assert/strict";
import {
  allSwitches, assertNotAsked, closeSettings, featureRow, featureScreen, gotoLoaded, INTRO_ID, INTRO_TOOLS, openPage, openTools,
  screenButton, screenRows, seedInUse, startInstall, switchStates, toolSwitch, tourDismissed,
} from "./feature-intros-helpers.mjs";

export async function runLaterSteps(ctx) {
  const { kit } = ctx;
  const record = async (install, id = INTRO_ID) => (await install.state()).featureIntros[id] ?? { answer: null, skips: 0 };
  const skipsAre = (install, n) => kit.until(`${n} skip(s) recorded`, async () => (await record(install)).skips === n, 10000, 150);

  // ── c: Later ×3 over three app opens → all off and NEW in Settings → Tools → on there → NEW gone ──
  await kit.scenario("c later three times", async () => {
    const install = await startInstall(ctx, "c-later-three-times");
    try {
      await seedInUse(install);
      const ids = (await install.view()).pending.map((i) => i.id);
      const { page } = await openPage(ctx, install, { init: tourDismissed });
      ctx.current = page;

      // Open 1: Later. A refetch in the same open (any device's change) neither brings it back nor skips again.
      await featureScreen(page).waitFor({ timeout: 20000 });
      await screenButton(page, "Later").click();
      await featureScreen(page).waitFor({ state: "detached", timeout: 10000 });
      await skipsAre(install, 1);
      for (const id of ids) assert.equal((await record(install, id)).skips, 1, `${id}: one skip for the whole screen`);
      await page.evaluate(() => window.dispatchEvent(new Event("feature-intros:changed")));
      await assertNotAsked(page, 1500);
      assert.equal((await record(install)).skips, 1, "one skip for the first open");
      await kit.shot(page, "c1-later-once");

      // Two reloads with the screen left alone: a reload records nothing by itself.
      for (let n = 0; n < 2; n++) {
        await gotoLoaded(page);
        await featureScreen(page).waitFor({ timeout: 20000 });
      }
      await page.waitForTimeout(1000);
      assert.equal((await record(install)).skips, 1, "reloading without answering records no skip");
      // Closed again the same day: within the window it is not counted.
      await screenButton(page, "Close, ask me later").click();
      await featureScreen(page).waitFor({ state: "detached", timeout: 10000 });
      await page.waitForTimeout(1000);
      assert.equal((await record(install)).skips, 1, "a second close within 12 hours is not counted");

      // Open 2, a day later: the X. Open 3, another day later: Escape, the last allowed skip.
      await install.post("/__intro-test/later-day", {});
      await gotoLoaded(page);
      await featureScreen(page).waitFor({ timeout: 20000 });
      await screenButton(page, "Close, ask me later").click();
      await skipsAre(install, 2);
      await install.post("/__intro-test/later-day", {});
      await gotoLoaded(page);
      await featureScreen(page).waitFor({ timeout: 20000 });
      await page.keyboard.press("Escape");
      await featureScreen(page).waitFor({ state: "detached", timeout: 10000 });
      await skipsAre(install, 3);
      for (const id of ids) assert.deepEqual([(await record(install, id)).answer, (await record(install, id)).via], ["off", "skips"], id);
      assert.deepEqual(await install.state().then((s) => s.ppmTools), {}, "three skips write no switch: off by default");
      assert.deepEqual((await install.view()).newInSettings, ids);

      await gotoLoaded(page);
      await assertNotAsked(page);
      await openTools(page);
      await page.locator("[data-new-tool]").first().waitFor({ timeout: 10000 });
      const marked = await page.locator("[data-new-tool]").evaluateAll((els) => els.map((e) => e.getAttribute("data-new-tool")));
      for (const tool of INTRO_TOOLS) assert(marked.includes(tool), `${tool} marked NEW`);
      assert.deepEqual(await switchStates(page), allSwitches(false), "the six switches show off");
      await toolSwitch(page, "search_sessions").scrollIntoViewIfNeeded();
      await kit.shot(page, "c2-settings-tools-new-marker");

      for (const tool of INTRO_TOOLS) {
        await toolSwitch(page, tool).click();
        await kit.until(`${tool} saved on`, async () => (await install.state()).ppmTools[tool] === true, 10000, 150);
      }
      assert.deepEqual(await switchStates(page), allSwitches(true));
      assert.deepEqual((await install.view()).newInSettings, [], "the visit counted as seen");
      await closeSettings(page);
      await openTools(page);
      await page.waitForTimeout(1000);
      assert.equal(await page.locator("[data-new-tool]").count(), 0, "no NEW marker on the next visit");
      kit.record("c: Later, the X and Escape on three days (plain reloads, a same-open refetch and a second close the same day recording nothing) leave every feature on the screen off and NEW in Settings → Tools, where turning the six on works and the marker clears", { features: ids.length });
    } finally { await install.stop(); }
  });

  // ── g: several screens open at once: one "Later" closes it on all of them, one skip ──
  await kit.scenario("g several screens put off once", async () => {
    const install = await startInstall(ctx, "g-several-screens");
    try {
      await seedInUse(install);
      const first = await openPage(ctx, install, { init: tourDismissed });
      const second = await openPage(ctx, install, { init: tourDismissed });
      await featureScreen(first.page).waitFor({ timeout: 20000 });
      await featureScreen(second.page).waitFor({ timeout: 20000 });
      ctx.current = first.page;
      await screenButton(first.page, "Later").click();
      await skipsAre(install, 1);
      ctx.current = second.page;
      await featureScreen(second.page).waitFor({ state: "detached", timeout: 10000 });
      await kit.shot(second.page, "g1-other-screen-closed-by-later");
      // Both reopened the same day: closing it again (here with Escape on the second screen) closes the
      // first one too, and the sitting still counts one skip.
      for (const { page } of [first, second]) {
        await gotoLoaded(page);
        await featureScreen(page).waitFor({ timeout: 20000 });
      }
      await featureScreen(second.page).focus();
      await second.page.keyboard.press("Escape");
      await featureScreen(second.page).waitFor({ state: "detached", timeout: 10000 });
      await featureScreen(first.page).waitFor({ state: "detached", timeout: 10000 });
      await first.page.waitForTimeout(1000);
      assert.deepEqual(await record(install).then((r) => [r.answer, r.skips]), [null, 1], "one skip for the whole sitting");
      kit.record("g: Later on one screen closes it on another without a skip of its own, and closing it again the same day still counts one skip");
      await first.context.close(); await second.context.close();
    } finally { await install.stop(); }
  });

  // ── d1: a switch saved in Settings before any device asked: that feature is never on the screen ──
  await kit.scenario("d pre-set in settings", async () => {
    const install = await startInstall(ctx, "d1-preset-in-settings");
    try {
      await seedInUse(install);
      // Exactly what flipping the switch in Settings → Tools sends.
      await install.put("/api/settings/ai", { ppm_tools: { search_sessions: true } });
      const expected = { ...allSwitches(false), search_sessions: true };
      for (const [tool, on] of Object.entries(expected)) assert.equal((await install.state()).ppmTools[tool], on, `${tool}: siblings written at their state`);
      const { page } = await openPage(ctx, install, { init: tourDismissed });
      ctx.current = page;
      await featureScreen(page).waitFor({ timeout: 20000 });
      assert(!(await screenRows(page)).includes(INTRO_ID), "the feature decided in Settings is not on the screen");
      await kit.shot(page, "d1-preset-not-on-the-screen");
      assert.deepEqual(await record(install).then((r) => [r.answer, r.via]), ["on", "settings"]);
      kit.record("d1: a switch saved in Settings → Tools before the screen was shown counts as that feature's answer: it is not on the screen, the other five stay off");
    } finally { await install.stop(); }
  });

  // ── d2: the screen's own "Settings → Tools" link: deciding there is answering ──
  await kit.scenario("d settings link", async () => {
    const install = await startInstall(ctx, "d2-settings-link");
    try {
      await seedInUse(install);
      const { page } = await openPage(ctx, install, { init: tourDismissed });
      ctx.current = page;
      await featureScreen(page).waitFor({ timeout: 20000 });
      await screenButton(page, "Change single tools in Settings → Tools").click();
      await featureScreen(page).waitFor({ state: "detached", timeout: 10000 });
      await toolSwitch(page, "create_session").waitFor({ timeout: 15000 });
      assert.deepEqual(await switchStates(page), allSwitches(false), "off before any answer");
      await toolSwitch(page, "create_session").click();
      await kit.until("create_session saved on", async () => (await install.state()).ppmTools.create_session === true, 10000, 150);
      const r = await record(install);
      assert.deepEqual([r.answer, r.via, r.skips], ["on", "settings", 0], "answered in Settings, no skip for leaving the screen");
      await gotoLoaded(page);
      await featureScreen(page).waitFor({ timeout: 20000 });
      assert(!(await screenRows(page)).includes(INTRO_ID), "the next open asks only what is still open");
      kit.record("d2: the screen's Settings link hides it without a skip, and one switch set there settles that feature");
    } finally { await install.stop(); }
  });

  // ── d3: a switch written with no route seeing it; the next load records it and drops its row elsewhere ──
  await kit.scenario("d raw switch closes other devices", async () => {
    const install = await startInstall(ctx, "d3-raw-switch");
    try {
      await seedInUse(install);
      const first = await openPage(ctx, install, { init: tourDismissed });
      ctx.current = first.page;
      await featureRow(first.page).waitFor({ timeout: 20000 });
      await install.post("/__intro-test/raw-switch", { tool: "read_session_turns", on: false });
      // A second device opening the app is what reads the switch and records the answer.
      const second = await openPage(ctx, install, { init: tourDismissed });
      await featureScreen(second.page).waitFor({ timeout: 20000 });
      assert(!(await screenRows(second.page)).includes(INTRO_ID));
      await featureRow(first.page).waitFor({ state: "detached", timeout: 10000 });
      await kit.shot(first.page, "d3-row-dropped-by-recorded-switch");
      const r = await record(install);
      assert.deepEqual([r.answer, r.via, r.skips], ["off", "settings", 0]);
      kit.record("d3: a switch set outside Settings is recorded as the answer on the next load, and its row on the screen open on another device goes");
      await first.context.close(); await second.context.close();
    } finally { await install.stop(); }
  });
}
