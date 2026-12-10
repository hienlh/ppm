// "Open chat" on a manager's card, and `open_for_user`, end to end: the production Vite bundle
// against a disposable server (tests/e2e/fixtures/assistant-server.ts with
// PPM_ASSISTANT_MANAGER_LOOP=1 and PPM_ASSISTANT_FAKE_TELEGRAM=1) whose providers are scripted, and
// a fake Telegram Bot API in place of the phone. No real model, no real PPM data.
//
//   PPM_ASSISTANT_WEB_DIR=<web build with Monaco staged> PPM_PLAYWRIGHT_MODULE=<playwright>/index.mjs \
//     node tests/e2e/card-open-chat-e2e.mjs
//
// What it checks, on a desktop (1440×900) and on a phone (390×844):
//   1. a manager's decision card about a chat shows that chat with "Open chat", and the button opens it;
//   2. the Telegram copy of that card carries a link to the chat;
//   3. after the user replies to the card from a tab, the manager's `open_for_user` opens the chat
//      (desktop) or a file of the project (phone) on that very tab;
//   4. after the user answers from Telegram, `open_for_user` sends the link there instead;
//   5. a chat of another project is refused.
// Screenshots go to PPM_CARD_OPEN_CHAT_SHOTS (plans/reports by default), named ppm-247-*.png.
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { mkdtemp, mkdir, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir, homedir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import assert from "node:assert/strict";
import { fixtureApi, phone, startChild, until } from "./assistant-telegram/harness.mjs";
import { loopKit } from "./assistant-manager-loop/loop-kit.mjs";

const sandbox = await mkdtemp(join(process.env.PPM_E2E_TMP ?? tmpdir(), "ppm-card-open-chat-e2e-"));
const shotsDir = resolve(process.env.PPM_CARD_OPEN_CHAT_SHOTS ?? "plans/reports");
const logs = join(sandbox, "logs");
const ppm = join(sandbox, "ppm"), home = join(sandbox, "home");
const alpha = join(sandbox, "alpha"), beta = join(sandbox, "beta");
await Promise.all([shotsDir, logs, ppm, home, join(alpha, "src"), beta].map((p) => mkdir(p, { recursive: true })));
const webDir = resolve(process.env.PPM_ASSISTANT_WEB_DIR ?? "dist/web");
assert(existsSync(join(webDir, "assets/monaco/vs/loader.js")), `no web build with Monaco at ${webDir}`);

await writeFile(join(alpha, "README.md"), "# Alpha\n");
await writeFile(join(alpha, "src", "app.ts"), "export const answer = 42;\n");
await writeFile(join(beta, "README.md"), "# Beta\n");
for (const dir of [alpha, beta]) {
  const git = (...args) => execFileSync("git", args, { cwd: dir, stdio: "pipe" });
  git("init", "-q");
  git("-c", "user.email=e2e@example.invalid", "-c", "user.name=e2e", "add", ".");
  git("-c", "user.email=e2e@example.invalid", "-c", "user.name=e2e", "commit", "-q", "-m", "init");
}

const OWNER = 1001;
const WORKER = "Fix the login";
const results = [];
const failures = [];
const record = (id, name) => { results.push({ step: id, name }); console.log(`PASS ${id} ${name}`); };
let fake, backend, browser, web, lastPage;

async function freePort() {
  const l = createServer();
  await new Promise((r) => l.listen(0, "127.0.0.1", r));
  const p = l.address().port;
  await new Promise((r) => l.close(r));
  return p;
}

try {
  const f = startChild("bun", ["tests/e2e/fixtures/fake-telegram-server.ts"], { env: { ...process.env }, log: join(logs, "fake-telegram.log"), ready: /FAKE_TELEGRAM (\{.*\})/ });
  fake = f.child;
  const fakeInfo = JSON.parse((await f.ready)[1]);
  const port = await freePort();
  web = `http://127.0.0.1:${port}`;
  const env = {
    ...process.env, PPM_HOME: ppm, HOME: home, USERPROFILE: home, PPM_HTML_TEST_REAL_HOME: homedir(),
    PPM_HTML_TEST_PORT: String(port), PPM_ASSISTANT_WEB_DIR: webDir,
    PPM_ASSISTANT_FIXTURE_STATE: join(sandbox, "scripted-provider-state.json"),
    PPM_ASSISTANT_APPROVAL_TIMEOUT_MS: "180000",
    PPM_ASSISTANT_MANAGER_LOOP: "1",
    PPM_ASSISTANT_FAKE_TELEGRAM: "1", PPM_TELEGRAM_API_BASE: fakeInfo.api, PPM_ASSISTANT_FAKE_TELEGRAM_TOKEN: fakeInfo.token,
    PPM_ASSISTANT_FAKE_TELEGRAM_CHATS: JSON.stringify([[String(OWNER), String(OWNER), "Phone"]]),
    PPM_ASSISTANT_FAKE_TELEGRAM_DEBOUNCE_MS: "200", PPM_ASSISTANT_FIXTURE_TG_DELAY_SCALE: "0.05",
  };
  delete env.PPM_ALLOW_PROD_DB;
  delete env.PPM_ASSISTANT_FIXTURE_RESUME;
  const b = startChild("bun", ["tests/e2e/fixtures/assistant-server.ts"], { env, log: join(logs, "fixture.log"), ready: /Assistant fixture ready/ });
  backend = b.child;
  await b.ready;
  const fx = fixtureApi(web);
  for (const [name, path] of [["alpha", alpha], ["beta", beta]]) await fx.post("/api/projects", { name, path });
  // A new feature, off until asked: answered "on" the way the tour's Turn on does.
  await fx.post("/api/feature-intros/open-for-user-2026-12/answer", { answer: "on" });
  await until("bridge running", async () => (await fx.tg("bridge")).running, 30000);
  const main = (await fx.post("/api/project/__assistant__/chat/sessions", { providerId: "claude", title: "Assistant" })).data.id;
  await fx.post("/api/assistant/telegram/bind", { sessionId: main, chatId: String(OWNER) });
  const { data: { settings } } = await fx.api("/api/assistant/settings");
  await fx.api("/api/assistant/settings", { method: "PUT", body: JSON.stringify({ ...settings, timezone: "UTC", digest: { enabled: false, time: "08:00" }, permission_mode: "ask" }) });

  const manager = (await fx.post("/api/project/alpha/chat/sessions", { providerId: "claude", title: "Alpha lead" })).data.id;
  const worker = (await fx.post("/api/project/alpha/chat/sessions", { providerId: "claude", title: WORKER })).data.id;
  const foreign = (await fx.post("/api/project/beta/chat/sessions", { providerId: "claude", title: "Beta chat" })).data.id;

  const modulePath = process.env.PPM_PLAYWRIGHT_MODULE;
  const pw = modulePath ? await import(pathToFileURL(modulePath).href) : await import("playwright");
  browser = await pw.chromium.launch({
    headless: true, args: ["--disable-dev-shm-usage"],
    ...(process.env.PPM_PLAYWRIGHT_EXECUTABLE ? { executablePath: process.env.PPM_PLAYWRIGHT_EXECUTABLE } : {}),
    ...(process.env.PPM_PLAYWRIGHT_CHANNEL ? { channel: process.env.PPM_PLAYWRIGHT_CHANNEL } : {}),
  });
  const seedOnboarding = () => {
    if (window.top !== window) return;
    localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
  };
  const desktop = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: "block" });
  await desktop.addInitScript(seedOnboarding);
  const page = await desktop.newPage();
  lastPage = page;
  const pageErrors = [];
  page.on("pageerror", (e) => pageErrors.push(`${e}\n${e.stack ?? ""}`));

  const k = loopKit({ web, fx, tg: phone(fakeInfo.control), page, shotsDir, owner: OWNER, record });
  await k.managerTurn("alpha", manager, "seed", [], "Keep the alpha release plan", "default");
  await k.idle(manager);
  await fx.api("/api/assistant/managers/alpha", { method: "PUT", body: JSON.stringify({ sessionId: manager }) });
  await until("alpha has its manager", async () => (await k.managers()).some((m) => m.projectName === "alpha" && m.sessionId === manager));

  // A chat opens as a tab, or on a desktop in a floating window of its own (`openChatInWindow`).
  const openedTab = (p, text) => p.locator("[data-tab-item], [data-window-kind]", { hasText: text });
  /**
   * Replies to a waiting decision in the set ("Other": the user's own words, sent as written), the
   * way a person does it: the same `/reply` route the card's Reply uses, from this very tab.
   */
  async function replyInSet(p, title, words, tap = false) {
    const body = p.locator("[data-assistant-body]:visible").first();
    const set = body.locator("[data-decision-card]", { hasText: title }).first();
    await set.waitFor({ timeout: 30000 });
    const field = set.getByLabel("Your own answer, sent to the manager chat word for word");
    if (tap) await field.tap(); else await field.click();
    await field.fill(words);
    const send = body.getByRole("button", { name: /^Send this/ }).first();
    if (tap) await send.tap(); else await send.click();
  }
  const shot = (p, name) => p.screenshot({ path: join(shotsDir, `ppm-247-${name}.png`) });

  // 1. The manager files a decision about the worker chat: the card names it, with Open chat.
  const DECISION = "Merge the login fix?";
  await k.managerTurn("alpha", manager, "report", [{
    session: "report_to_assistant", args: { kind: "needs_decision", title: DECISION, body: "The fix is ready for review.", chat: worker },
  }], "Report the login decision");
  const [reported] = await k.answered("report", 1);
  assert.equal(reported.isError, false, reported.text);
  const card = await k.cardOf("needs_decision", DECISION);
  assert.equal(card.openChat?.sessionId, worker, "the card names the worker chat");
  assert.equal(card.openChat?.title, WORKER);
  await page.goto(`${web}/project/alpha/assistant`);
  const row = k.body().locator(`[data-card-working-chat="${worker}"]`).first();
  await row.waitFor({ timeout: 30000 });
  assert.match(await row.innerText(), /About\s*Fix the login\s*Open chat/);
  const box = await row.locator("[data-card-open-working-chat]").boundingBox();
  assert.ok(box && box.height <= 28.5, `the button is a 28px text button (got ${box?.height})`);
  await shot(page, "01-desktop-card-open-chat");
  await row.locator("[data-card-open-working-chat]").click();
  await openedTab(page, WORKER).first().waitFor({ timeout: 15000 });
  await shot(page, "02-desktop-chat-opened");
  record("1", "desktop: the card names the chat it is about, and Open chat opens it");

  // 2. The Telegram copy links to the chat (in its text: the fixture's address is localhost).
  const onPhone = await k.tg.waitFor(OWNER, "the card with its chat link", (m) => m.text.includes(DECISION) && m.text.includes(`Open chat · ${WORKER}`));
  assert.ok(onPhone.text.includes(`openChat=${encodeURIComponent(`claude/${worker}`)}`) || onPhone.text.includes(worker), "the link names the worker chat");
  record("2", "Telegram: the card carries a link to the chat");

  // 3. The user replies from this tab; the manager opens the chat for them, here.
  const REPLY = "mở chat đang phụ trách cái này đi";
  await k.script("open-chat", [{ session: "open_for_user", args: { chat: worker } }], { match: REPLY, sessionId: manager });
  await page.goto(`${web}/project/alpha/assistant`);
  await replyInSet(page, DECISION, REPLY);
  const [openedChat] = await k.answered("open-chat", 1);
  assert.equal(openedChat.isError, false, openedChat.text);
  assert.equal(k.parse(openedChat).status, "opened", openedChat.text);
  await openedTab(page, WORKER).first().waitFor({ timeout: 15000 });
  await page.getByText(`The alpha manager opened “${WORKER}”.`).first().waitFor({ timeout: 15000 });
  await shot(page, "03-desktop-open-for-user");
  record("3", "desktop: after a reply from this tab, the manager's open_for_user opens the chat here");

  // 5. Another project's chat is refused (before the phone takes over as the device).
  await k.managerTurn("alpha", manager, "foreign", [{ session: "open_for_user", args: { chat: foreign } }], "Open the beta chat");
  const [refused] = await k.answered("foreign", 1);
  assert.equal(refused.isError, true);
  assert.match(refused.text, /not a chat of alpha/);
  record("5", "a chat of another project is refused");

  // 4 (phone). The same card on a 390px phone: the row and its button, Open chat, then a reply from
  // the phone and the manager opening a file there.
  const mobile = await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, serviceWorkers: "block" });
  await mobile.addInitScript(seedOnboarding);
  const phonePage = await mobile.newPage();
  lastPage = phonePage;
  phonePage.on("pageerror", (e) => pageErrors.push(`${e}\n${e.stack ?? ""}`));
  await k.managerTurn("alpha", manager, "report-2", [{
    session: "report_to_assistant", args: { kind: "needs_decision", title: "Ship the README change?", body: "Small docs fix.", chat: worker },
  }], "Report the docs decision");
  await k.answered("report-2", 1);
  await phonePage.goto(`${web}/project/alpha/assistant`);
  const phoneBody = phonePage.locator("[data-assistant-body]:visible").first();
  const phoneCard = phoneBody.locator("[data-decision-card]", { hasText: "Ship the README change?" }).first();
  await phoneCard.waitFor({ timeout: 30000 });
  const phoneRow = phoneCard.locator(`[data-card-working-chat="${worker}"]`);
  await phoneRow.scrollIntoViewIfNeeded();
  const phoneBox = await phoneRow.locator("[data-card-open-working-chat]").boundingBox();
  assert.ok(phoneBox && phoneBox.height <= 26.5, `26px on a phone (got ${phoneBox?.height})`);
  const rowBox = await phoneRow.boundingBox();
  assert.ok(rowBox && rowBox.x >= 0 && rowBox.x + rowBox.width <= 390, "the row fits the phone's width");
  await shot(phonePage, "04-phone-card-open-chat");
  // Open chat on the phone: the chat opens as a tab of the project (no windows below md).
  await phoneRow.locator("[data-card-open-working-chat]").tap();
  await openedTab(phonePage, WORKER).first().waitFor({ state: "attached", timeout: 15000 });
  // Its back bar names the chat that opened, not "alpha · Manager".
  const backTitle = phonePage.locator("[data-assistant-back-title]:visible").first();
  await backTitle.waitFor({ timeout: 15000 });
  assert.equal((await backTitle.innerText()).trim(), WORKER);
  await shot(phonePage, "05-phone-chat-opened");
  // Back to the card: a reply from the phone, and the manager opens a file there.
  await phonePage.goto(`${web}/project/alpha/assistant`);
  const FILE_REPLY = "mở file app.ts cho anh xem";
  await k.script("open-file", [{ session: "open_for_user", args: { file: "src/app.ts" } }], { match: FILE_REPLY, sessionId: manager });
  await replyInSet(phonePage, "Ship the README change?", FILE_REPLY, true);
  const [openedFile] = await k.answered("open-file", 1);
  assert.equal(k.parse(openedFile).status, "opened", openedFile.text);
  await phonePage.getByText("The alpha manager opened src/app.ts.").first().waitFor({ timeout: 15000 });
  await openedTab(phonePage, "app.ts").first().waitFor({ state: "attached", timeout: 15000 });
  // The editor shows the file's own text.
  await phonePage.locator(".view-lines", { hasText: "answer" }).first().waitFor({ timeout: 30000 });
  await shot(phonePage, "06-phone-open-file");
  // The desktop tab is not the device any more: nothing opened there.
  assert.equal(await openedTab(page, "app.ts").count(), 0, "the file opened on the phone only");
  record("4", "phone 390px: the row fits, Open chat opens the chat, and open_for_user opens a file on the phone the user replied from");

  // 6. The user answers from Telegram: the manager's open_for_user sends the link there.
  // A card still waiting, answered on Telegram (the earlier ones were answered in PPM).
  await k.managerTurn("alpha", manager, "report-3", [{
    session: "report_to_assistant", args: { kind: "needs_decision", title: "Deploy to staging?", body: "Ready when you are.", chat: worker },
  }], "Report the staging decision");
  await k.answered("report-3", 1);
  const latest = await k.tg.waitFor(OWNER, "the third card", (m) => m.text.includes("Deploy to staging?"));
  const TG_REPLY = "gửi anh link chat đó";
  await k.script("open-tg", [{ session: "open_for_user", args: { chat: worker } }], { match: TG_REPLY, sessionId: manager });
  await k.tg.send(OWNER, TG_REPLY, { extra: { reply_to_message: { message_id: latest.message_id, chat: { id: OWNER, type: "private" }, date: 0 } } });
  const [linked] = await k.answered("open-tg", 1);
  assert.equal(k.parse(linked).status, "link_sent", linked.text);
  await k.tg.waitFor(OWNER, "the open_for_user link", (m) => m.text.includes(`Open chat · ${WORKER}`) && !m.text.includes("staging"));
  record("6", "an answer from Telegram gets the link on Telegram instead of a tab");

  const unexpected = pageErrors.filter((e) => !/read the 'serviceWorker' property/.test(e));
  if (unexpected.length) failures.push({ step: "page-errors", error: unexpected.join("\n") });
} catch (error) {
  failures.push({ step: "run", error: String(error.stack ?? error) });
  await lastPage?.screenshot({ path: join(shotsDir, "ppm-247-failure.png") }).catch(() => {});
  console.error(`FAIL ${error.stack ?? error}`);
} finally {
  await browser?.close().catch(() => {});
  if (backend && backend.exitCode === null) {
    const exited = new Promise((r) => backend.once("exit", r));
    await fetch(`${web}/__assistant-test/exit`, { method: "POST" }).catch(() => {});
    const timer = setTimeout(() => backend.kill(), 5000);
    await exited;
    clearTimeout(timer);
  }
  if (fake && fake.exitCode === null) fake.kill();
  for (const f of failures) console.error(`FAILED ${f.step}: ${f.error.split("\n")[0]}`);
  console.log(`${results.length} steps passed, ${failures.length} failed; screenshots in ${shotsDir}; logs in ${logs}`);
  if (failures.length) process.exitCode = 1;
  process.exit(process.exitCode ?? 0);
}
