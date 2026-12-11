/**
 * Signing in to an MCP server never waits on the user. End to end, on a scratch PPM with one
 * scripted provider (no model, no Claude CLI, no real PPM data):
 *
 * 1. Sign-in cards an older PPM filed as approvals close when the cards start.
 * 2. A chat whose MCP server only needs a sign-in, and never calls it, makes no notice.
 * 3. A chat that calls the server's tool and is refused makes one notice, outside "Waiting on you";
 *    the chat's sign-in bar names the server even though the user hid it there.
 * 4. A second chat in another project joins the same notice; the configuration sweep drops it once
 *    that project no longer configures the server.
 * 5. Dismiss on the Assistant's notice closes it, and the chat's bar follows.
 * 6. An error that only reads like a lost sign-in makes a notice only once the chat's CLI, asked to
 *    reconnect the server, reports `needs-auth`; PPM's own servers are never asked. X on the bar
 *    then hides the bar and dismisses the notice behind it.
 *
 * Screenshots of the chat bar and the notice at desktop width and at 390px.
 *
 *   PPM_PLAYWRIGHT_MODULE=<playwright>/index.mjs [PPM_PLAYWRIGHT_CHANNEL=chrome] PPM_MCP_NOTICE_SHOTS=<dir> node tests/e2e/mcp-sign-in-notice-e2e.mjs
 */
import { mkdir } from "node:fs/promises";
import { join, resolve } from "node:path";
import { createHtmlPreviewHarness } from "./fixtures/html-preview-harness.mjs";
import { bootProject, closeAllTabs, instantInstrumentation, openChatTab, sleep, until } from "./fixtures/new-chat-instant-helpers.mjs";

const NX = "Nxsys";
const PERSONAL = "Personal";
let failures = 0;
const check = (ok, label, detail = "") => { console.log(`${ok ? "PASS" : "FAIL"} ${label}${detail ? ` — ${detail}` : ""}`); if (!ok) failures++; };

const harness = await createHtmlPreviewHarness({ serverScript: "tests/e2e/fixtures/mcp-sign-in-notice-server.ts" });
const SHOTS = resolve(process.env.PPM_MCP_NOTICE_SHOTS ?? join(harness.artifacts, "shots"));
await mkdir(SHOTS, { recursive: true });
console.log(`  scratch servers: ${JSON.stringify(harness.pids())}`);

const api = async (path, init) => {
  const res = await fetch(`${harness.api}${path}`, init);
  const body = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(`${path}: ${res.status} ${JSON.stringify(body)}`);
  return body.data ?? body;
};
const post = (path, body) => api(path, { method: "POST", headers: { "Content-Type": "application/json" }, ...(body ? { body: JSON.stringify(body) } : {}) });
const notices = async () => (await api("/api/assistant/cards/mcp-sign-in")).cards;
const waiting = async () => (await api("/api/assistant/waiting")).total;
const turnsEnded = async () => (await api("/__mcp-test/state")).turns.filter((t) => t.ended).length;

async function send(page, text) {
  const before = await turnsEnded();
  const box = page.locator("textarea:visible").first();
  await box.click();
  await page.keyboard.type(text);
  await page.keyboard.press("Enter");
  await until(`the turn "${text}" to end`, async () => (await turnsEnded()) > before, { timeout: 60000, interval: 100 });
  await sleep(600);
}

async function openAssistant(page) {
  await page.evaluate(async () => {
    const { openAssistant } = await import("/components/assistant/open-assistant.ts");
    openAssistant({ providerId: "claude" });
  });
}

const box = (loc) => loc.evaluate((el) => { const r = el.getBoundingClientRect(); return { w: Math.round(r.width), h: Math.round(r.height) }; });

let context = null;
try {
  const personalDir = join(harness.sandbox, "personal");
  await mkdir(personalDir, { recursive: true });
  await post("/api/projects", { path: harness.project, name: NX });
  await post("/api/projects", { path: personalDir, name: PERSONAL });

  // 1. Old approvals close when the cards start.
  const legacy = await post(`/__mcp-test/seed-legacy?project=${NX}&n=3`);
  check((await waiting()) === 3, "three old sign-in approvals count as waiting before the fix runs");
  await post("/__mcp-test/start-cards");
  const all = (await api("/api/assistant/cards?limit=20")).cards;
  const closed = all.filter((c) => legacy.ids.includes(c.id));
  check(closed.length === 3 && closed.every((c) => c.status === "resolved"), "the old sign-in approvals are closed when the cards start", closed.map((c) => c.status).join(","));
  check((await waiting()) === 0, "nothing waits on the user");

  await post(`/__mcp-test/probe?path=${encodeURIComponent(harness.project)}&servers=vanta:needs-auth,linear:connected`);
  await post(`/__mcp-test/probe?path=${encodeURIComponent(personalDir)}&servers=linear:connected`);
  // The user hid vanta from the bar long ago.
  await api("/api/settings/ui-prefs", { method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ mcpSignInDismissed: ["vanta"] }) });

  context = await harness.browser.newContext({ viewport: { width: 1280, height: 860 } });
  await context.addInitScript(instantInstrumentation, { api: harness.api, blockStorage: false });
  const page = await context.newPage();
  page.on("pageerror", (e) => console.log(`  pageerror: ${e.message}`));
  await bootProject(page, harness.web, NX);
  await closeAllTabs(page);
  await openChatTab(page, NX);
  await page.locator("textarea:visible").first().waitFor({ timeout: 30000 });

  // 2. Configured, never called: nothing.
  await send(page, "configured-only please");
  check((await notices()).length === 0, "a server that is only configured makes no notice");
  check(await page.locator("[data-mcp-sign-in-bar]").count() === 0, "the bar stays hidden for a server the user hid and the chat never called");

  // 3. Called and refused: one notice, outside the waiting counts, and the bar shows it.
  await send(page, "call-vanta now");
  const n1 = await notices();
  check(n1.length === 1 && n1[0].kind === "failed" && n1[0].payload.mcpServer === "vanta", "a refused call makes one sign-in notice", JSON.stringify(n1.map((c) => [c.kind, c.payload.mcpServer])));
  check((await waiting()) === 0, "the notice is outside \"Waiting on you\"");
  const chip = page.locator('[data-mcp-sign-in-bar] [data-mcp-server="vanta"]');
  await chip.waitFor({ timeout: 15000 });
  check(await chip.getAttribute("data-refused") !== null, "the chat's bar names vanta, though the user had hidden it");
  const chipBox = await box(chip);
  const hideBox = await box(page.locator('[data-mcp-sign-in-bar] button[aria-label="Hide these servers"]'));
  check(chipBox.h === 28 && hideBox.h === 24, "desktop bar buttons are 28px and the icon button 24px", `${JSON.stringify(chipBox)} ${JSON.stringify(hideBox)}`);
  await page.screenshot({ path: join(SHOTS, "mcp-sign-in-desktop-chat-bar.png") });

  await send(page, "db-password check");
  await send(page, "call-github-401 check");
  const st = await api("/__mcp-test/state");
  check(!st.reconnects.includes("ppm-db") && st.reconnects.includes("github"), "PPM's own server is never asked; a 401 elsewhere is checked with the CLI", JSON.stringify(st.reconnects));
  check((await notices()).length === 1, "neither a database password error nor a 401 the CLI does not confirm makes a notice");

  await send(page, "call-vanta again");
  const n2 = await notices();
  check(n2.length === 1 && (n2[0].payload.mcpChats ?? []).length === 1, "a second refusal in the same chat adds nothing");

  await openAssistant(page);
  const card = page.locator('[data-assistant-card="failed"]', { has: page.locator("[data-card-mcp-server]") });
  await card.first().waitFor({ timeout: 30000 });
  await card.first().scrollIntoViewIfNeeded();
  check(await card.first().locator("[data-card-provenance]").count() === 0, "the notice is PPM's own: no manager is named as its author");
  check(await card.first().locator("button", { hasText: "Dismiss" }).count() === 1, "the notice has a Dismiss button");
  await page.screenshot({ path: join(SHOTS, "mcp-sign-in-desktop-assistant-notice.png") });

  // 4. Another project's chat joins the notice; the sweep drops it once that project lacks the server.
  await bootProject(page, harness.web, PERSONAL);
  await closeAllTabs(page);
  await openChatTab(page, PERSONAL);
  await page.locator("textarea:visible").first().waitFor({ timeout: 30000 });
  await send(page, "call-vanta from personal");
  const n3 = await notices();
  check(n3.length === 1 && n3[0].payload.mcpChats.length === 2, "a chat of another project joins the same notice", JSON.stringify(n3[0]?.payload.mcpChats?.map((c) => c.projectName)));
  const swept = await post("/__mcp-test/sweep");
  const n4 = await notices();
  check(swept?.trimmed === 1 && n4.length === 1 && n4[0].payload.mcpChats.map((c) => c.projectName).join() === NX,
    "the sweep drops the chat whose project no longer configures vanta", JSON.stringify(swept));

  // Phone, 390px: the bar and the notice.
  const phone = await harness.browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, deviceScaleFactor: 2 });
  await phone.addInitScript(instantInstrumentation, { api: harness.api, blockStorage: false });
  const mobile = await phone.newPage();
  await bootProject(mobile, harness.web, NX);
  await closeAllTabs(mobile);
  await openChatTab(mobile, NX);
  await mobile.locator("textarea:visible").first().waitFor({ timeout: 30000 });
  await send(mobile, "call-vanta on the phone");
  const mChip = mobile.locator('[data-mcp-sign-in-bar] [data-mcp-server="vanta"]');
  await mChip.waitFor({ timeout: 15000 });
  const mChipBox = await box(mChip);
  const mHideBox = await box(mobile.locator('[data-mcp-sign-in-bar] button[aria-label="Hide these servers"]'));
  check(mChipBox.h === 26 && mHideBox.h === 22, "phone bar buttons are 26px and the icon button 22px", `${JSON.stringify(mChipBox)} ${JSON.stringify(mHideBox)}`);
  await mobile.screenshot({ path: join(SHOTS, "mcp-sign-in-phone-390-chat-bar.png") });
  await openAssistant(mobile);
  const mCard = mobile.locator('[data-assistant-card="failed"]', { has: mobile.locator("[data-card-mcp-server]") }).first();
  await mCard.waitFor({ timeout: 30000 });
  await mCard.scrollIntoViewIfNeeded();
  await mobile.screenshot({ path: join(SHOTS, "mcp-sign-in-phone-390-assistant-notice.png") });

  // 5. Dismiss closes it; the chat's bar follows (vanta is hidden there again).
  await mCard.locator("button", { hasText: "Dismiss" }).click();
  await until("the notice to be dismissed", async () => (await notices()).length === 0, { timeout: 15000 });
  const after = (await api("/api/assistant/cards?limit=30")).cards.find((c) => c.id === n4[0].id);
  check(after?.status === "dismissed" && /go on without vanta/.test(after?.answer?.note ?? ""), "Dismiss closes the notice as the user's", after?.answer?.note);
  await bootProject(page, harness.web, NX);
  await openChatTab(page, NX);
  await sleep(1500);
  check(await page.locator('[data-mcp-sign-in-bar] [data-mcp-server="vanta"]').count() === 0, "once dismissed, the hidden server leaves the chat's bar");

  // 6. A 401 the CLI confirms makes a notice; X on the bar hides it and dismisses the notice.
  await closeAllTabs(page);
  await openChatTab(page, NX);
  await page.locator("textarea:visible").first().waitFor({ timeout: 30000 });
  await send(page, "call-linear-401 now");
  await until("the linear notice", async () => (await notices()).some((c) => c.payload.mcpServer === "linear"), { timeout: 15000 });
  check(true, "a 401 the chat's CLI confirms as needs-auth makes a notice");
  const linearChip = page.locator('[data-mcp-sign-in-bar] [data-mcp-server="linear"]');
  await linearChip.waitFor({ timeout: 15000 });
  await page.locator('[data-mcp-sign-in-bar] button[aria-label="Hide these servers"]').click();
  await until("the linear notice to be dismissed", async () => !(await notices()).some((c) => c.payload.mcpServer === "linear"), { timeout: 15000 });
  await sleep(500);
  check(await page.locator("[data-mcp-sign-in-bar]").count() === 0, "X on the bar hides it and dismisses the notice behind it");
  await phone.close();
} catch (e) {
  failures++;
  console.log(`FAIL ${e.stack ?? e}`);
  for (const [i, p] of (context?.pages() ?? []).entries()) await p.screenshot({ path: join(SHOTS, `failure-${i}.png`) }).catch(() => {});
} finally {
  await context?.close().catch(() => {});
  await harness.browser.close().catch(() => {});
  console.log(`  stopping scratch servers ${JSON.stringify(harness.pids())}`);
  await harness.cleanup();
  console.log(`  screenshots: ${SHOTS}`);
  console.log(failures ? `${failures} check(s) failed` : "all checks passed");
  process.exit(failures ? 1 : 0);
}
