// Feature-introduction e2e, part 1: a new install is asked nothing — every feature takes its
// recommended answer, Settings → Tools marks them NEW, and a chat gets no session tools (a); an
// install in use gets every open feature on one screen at once, without the tour, and saves its
// switches (b); a tour reloaded mid-way keeps the panel even though its chat made the install
// "in use" (h); the phone's bottom sheet (e); and a save on one device closing the screen on
// another (f).
import assert from "node:assert/strict";
import {
  addProject, assertNotAsked, featureScreen, gotoLoaded, INTRO_ID, INTRO_TOOLS, newChat, openPage,
  openTools, rowSwitch, screenButton, screenRows, seedInUse, sendInChat, startInstall, tourDismissed, tourMidway, tourOffer,
  tourStatus,
} from "./feature-intros-helpers.mjs";

export async function runAnswerSteps(ctx) {
  const { kit } = ctx;
  const intro = async (install) => (await install.state()).featureIntros[INTRO_ID];

  // ── a: new install — asked nothing; recommended answers recorded; NEW in Settings; no session tools ──
  await kit.scenario("a new install", async () => {
    const install = await startInstall(ctx, "a-new-install");
    try {
      // `ppm init` adds the repositories it finds: a project, but no chat yet.
      await addProject(install);
      const view = await install.view();
      assert.equal(view.isExistingUser, false, "a project alone is a new install");
      assert.deepEqual(view.pending, [], "a new install is asked nothing");
      const states = (await install.state()).featureIntros;
      // A new install's config already turns Smart approvals and Allow & remember on
      // (`configService.createDefault`): those keep "on", the rest take their recommendation,
      // and all of them are the install's, not a choice the user made.
      for (const [id, s] of Object.entries(states)) assert.equal(s.via, "install", `${id} decided by the install`);
      assert.equal(states["smart-approvals-2026-11"].answer, "on", "the new config's Smart default kept");
      assert.equal(states["remembered-approvals-2026-11"].answer, "on", "the new config's Allow & remember default kept");
      assert.equal(states[INTRO_ID].answer, "off", "the session tools spend the account: recommended off");
      for (const tool of INTRO_TOOLS) assert.equal((await install.state()).ppmTools[tool], false, `${tool} written off`);
      assert.equal(view.newInSettings.length, Object.keys(states).length, "every feature is NEW in Settings");

      const phone = await openPage(ctx, install, { phone: true });
      await phone.page.getByRole("button", { name: "Start guided tour" }).waitFor({ timeout: 20000 });
      await assertNotAsked(phone.page);
      await kit.shot(phone.page, "a0-phone-new-install-only-the-tour-offer");
      await phone.context.close();

      const { page } = await openPage(ctx, install);
      ctx.current = page;
      await page.getByRole("button", { name: "Start guided tour" }).waitFor({ timeout: 20000 });
      await assertNotAsked(page);
      await kit.shot(page, "a1-new-install-only-the-tour-offer");

      await page.getByRole("button", { name: "Maybe later" }).click();
      assert.equal(await tourStatus(page), "dismissed");
      await assertNotAsked(page);
      await kit.shot(page, "a2-tour-put-away-still-nothing-asked");

      await openTools(page);
      await page.locator("[data-new-tool]").first().waitFor({ timeout: 10000 });
      const marked = await page.locator("[data-new-tool]").evaluateAll((els) => els.map((e) => e.getAttribute("data-new-tool")));
      for (const tool of INTRO_TOOLS) assert(marked.includes(tool), `${tool} marked NEW`);
      const listed = await page.locator("[data-new-feature]").evaluateAll((els) => els.map((e) => e.getAttribute("data-new-feature")));
      assert(listed.includes("web-browser-2026-11") && listed.includes("agent-org-2026-11"), `setting features listed: ${listed}`);
      await page.locator("[data-new-features-block]").scrollIntoViewIfNeeded();
      await kit.shot(page, "a3-settings-tools-new-features");
      assert.deepEqual((await install.view()).newInSettings, [], "the visit counted as seen");

      const chat = await newChat(install, "Tool check");
      await sendInChat(page, install, chat, "Which session tools do you have?");
      const turn = await kit.until("the chat's turn ran", async () => (await install.turns()).find((t) => t.sessionId === chat.id), 30000, 200);
      assert.deepEqual(turn.tools, [], `no session tools handed to the turn: ${JSON.stringify(turn)}`);
      await page.getByText("No session tools were handed to this turn.").first().waitFor({ timeout: 15000 });
      await gotoLoaded(page);
      await assertNotAsked(page);
      kit.record("a: a new install (a project, no chat) is asked nothing, before or after its tour: every feature takes its recommended answer, Settings → Tools marks them NEW once, and a chat gets none of the session tools (recommended off)", { decided: Object.keys(states).length });
    } finally { await install.stop(); }
  });

  // ── b: an install in use — one screen at once, the tour does not start; a switch moved and saved ──
  await kit.scenario("b existing install", async () => {
    const install = await startInstall(ctx, "b-existing-install");
    try {
      await seedInUse(install);
      const pending = (await install.view()).pending.map((i) => i.id);
      const { page } = await openPage(ctx, install);
      ctx.current = page;
      await featureScreen(page).waitFor({ timeout: 20000 });
      assert.deepEqual(await screenRows(page), pending, "every open feature on the one screen");
      assert.equal(await tourOffer(page).count(), 0, "the basic tour is not offered over it");
      assert(["unseen", null].includes(await tourStatus(page)), `the tour did not start (${await tourStatus(page)})`);
      assert(await featureScreen(page).evaluate((el) => el.contains(document.activeElement)), "focus moved into the screen");
      assert.equal(await rowSwitch(page).getAttribute("aria-checked"), "false", "the session tools start at their recommendation, off");
      assert(await rowSwitch(page, "voice-self-learning-2026-11").isDisabled(), "self-learning waits for voice messages");
      assert(await rowSwitch(page, "voice-replies-2026-12").isDisabled(), "voice replies wait for voice messages too");
      await kit.shot(page, "b1-existing-install-one-screen");

      await rowSwitch(page).click();
      assert.equal(await rowSwitch(page).getAttribute("aria-checked"), "true");
      await screenButton(page, "Save choices").click();
      await featureScreen(page).waitFor({ state: "detached", timeout: 10000 });
      await page.waitForTimeout(1000);
      assert.equal(await tourOffer(page).count(), 0, "no basic-tour offer once it is answered either");
      await kit.shot(page, "b2-saved-no-tour-offer");
      const state = await install.state();
      for (const tool of INTRO_TOOLS) assert.equal(state.ppmTools[tool], true, `${tool} written on`);
      assert.deepEqual([(await intro(install)).answer, (await intro(install)).via], ["on", "tour"]);
      assert.equal(state.featureIntros["voice-self-learning-2026-11"], undefined, "self-learning left for when voice messages are on");
      assert.equal(state.featureIntros["voice-replies-2026-12"], undefined, "voice replies left for when voice messages are on");
      assert.equal((await install.view()).pending.length, 0, "nothing left to ask");

      const chat = await newChat(install, "Tool check");
      await sendInChat(page, install, chat, "Which session tools do you have?");
      const turn = await kit.until("the chat's turn listed its tools", async () => (await install.turns()).find((t) => t.sessionId === chat.id), 30000, 200);
      for (const tool of INTRO_TOOLS) assert(turn.tools.includes(tool), `${tool} in tools/list: ${JSON.stringify(turn)}`);
      await page.getByText("Session tools handed to this turn").first().waitFor({ timeout: 15000 });
      await kit.shot(page, "b3-chat-tools-list-has-the-six");
      kit.record("b: an install with a chat gets every open feature on one screen at once, with no basic-tour offer before or after; switching the session tools on and saving reaches a new chat's tools/list", { rows: pending.length });
    } finally { await install.stop(); }
  });

  // ── h: a new user's own tour chat makes the install "in use"; a reload mid-tour keeps the tour ──
  await kit.scenario("h tour reloaded midway", async () => {
    const install = await startInstall(ctx, "h-tour-midway");
    try {
      await seedInUse(install);
      const { page } = await openPage(ctx, install, { init: tourMidway });
      ctx.current = page;
      // The reload brings the running tour back paused, and it keeps the panel. (Storage still says
      // "active" here: the store writes only on its next change, so the card is the evidence.)
      await page.getByRole("button", { name: "Resume tour" }).waitFor({ timeout: 20000 });
      await page.getByRole("heading", { name: "Continue when you're ready" }).waitFor({ timeout: 5000 });
      await assertNotAsked(page);
      await kit.shot(page, "h1-reloaded-tour-paused-no-screen");

      await page.getByRole("button", { name: "Resume tour" }).click();
      await kit.until("the tour runs again", async () => (await tourStatus(page)) === "active", 10000, 100);
      await assertNotAsked(page);

      await gotoLoaded(page);
      await page.getByRole("button", { name: "Resume tour" }).waitFor({ timeout: 20000 });
      await assertNotAsked(page, 1000);
      await page.getByRole("button", { name: "Maybe later" }).click();
      await featureScreen(page).waitFor({ timeout: 10000 });
      assert.equal(await tourStatus(page), "dismissed");
      await kit.shot(page, "h2-screen-after-tour-put-away");
      assert.equal((await intro(install))?.skips ?? 0, 0, "nothing was skipped while the tour ran");
      kit.record("h: an install in use with this browser's tour under way (reloaded mid-tour) keeps the tour on screen through resume and another reload, and gets the new-features screen once the tour is put away");
    } finally { await install.stop(); }
  });

  // ── e + f: the phone's bottom sheet; a save on the phone closes the desktop's screen ──
  await kit.scenario("e f phone and second device", async () => {
    const install = await startInstall(ctx, "ef-two-devices");
    try {
      await seedInUse(install);
      const desktop = await openPage(ctx, install, { init: tourDismissed });
      const phone = await openPage(ctx, install, { phone: true, init: tourDismissed });
      await featureScreen(desktop.page).waitFor({ timeout: 20000 });
      ctx.current = phone.page;
      await featureScreen(phone.page).waitFor({ timeout: 20000 });
      for (const name of ["Turn on recommended", "Later"]) {
        const box = await screenButton(phone.page, name).boundingBox();
        // The button standard (docs/design-guidelines.md rule 3): 26px tall below `md`.
        assert(box && Math.abs(box.height - 26) <= 1 && box.y >= 0 && box.y + box.height <= 844, `${name} is 26px and on screen (${JSON.stringify(box)})`);
      }
      const sheet = await featureScreen(phone.page).boundingBox();
      assert(sheet.y + sheet.height >= 844 - 120 && sheet.y > 844 * 0.1, `the screen sits in a bottom sheet (${JSON.stringify(sheet)})`);
      await kit.shot(phone.page, "e1-phone-bottom-sheet");
      const deskBox = await screenButton(desktop.page, "Turn on recommended").boundingBox();
      assert(deskBox && Math.abs(deskBox.height - 28) <= 1, `28px on desktop (${JSON.stringify(deskBox)})`);
      await kit.shot(desktop.page, "e0-desktop-one-screen");
      kit.record("e: on a 390x844 phone the screen is a bottom sheet with 26px Turn on recommended / Later (28px on desktop)", { sheet });

      await screenButton(phone.page, "Turn on recommended").tap();
      await featureScreen(phone.page).waitFor({ state: "detached", timeout: 10000 });
      ctx.current = desktop.page;
      await featureScreen(desktop.page).waitFor({ state: "detached", timeout: 10000 });
      await kit.shot(desktop.page, "f1-desktop-closed-by-phone-save");
      const record = await intro(install);
      assert.deepEqual([record.answer, record.via, record.skips], ["off", "tour", 0], "the recommendation saved, no skip on the desktop");
      const agentOrg = (await install.state()).featureIntros["agent-org-2026-11"];
      assert.equal(agentOrg.answer, "on", "a feature recommended on was turned on");
      kit.record("f: Turn on recommended tapped on the phone saves every switch and closes the open screen on the desktop, with no skip recorded there");
      await desktop.context.close(); await phone.context.close();
    } finally { await install.stop(); }
  });
}
