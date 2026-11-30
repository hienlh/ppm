// A held rules change too long for its card's stored copy (over 40 changed lines), reviewed and
// decided without leaving the card: the card in the Assistant reads the whole change and shows it,
// scrollable, with Approve and Revert; its "Open in Settings" button opens that project's manager
// rules dialog on the held change; the Telegram copy links to /rules-change/<card id>, which opens
// the same card over the app on a phone, where Approve puts the change in force.
//
//   PPM_ASSISTANT_WEB_DIR=<web build with Monaco staged> node tests/e2e/rules-card-review-e2e.mjs
//
// Same fixture as the manager loop (tests/e2e/fixtures/assistant-server.ts with
// PPM_ASSISTANT_MANAGER_LOOP=1 and a fake Telegram Bot API): scripted providers, scratch PPM_HOME
// and HOME. Screenshots go to PPM_RULES_CARD_SHOTS (desktop 1440 and phone 390).
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, readdirSync, rmSync } from "node:fs";
import { mkdtemp, mkdir, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir, homedir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import assert from "node:assert/strict";
import { fixtureApi, phone, startChild, until } from "./assistant-telegram/harness.mjs";
import { loopKit } from "./assistant-manager-loop/loop-kit.mjs";

const sandbox = await mkdtemp(join(tmpdir(), "ppm-rules-card-e2e-"));
const shotsDir = resolve(process.env.PPM_RULES_CARD_SHOTS ?? join(sandbox, "shots"));
const logs = join(sandbox, "logs");
const ppm = join(sandbox, "ppm"), home = join(sandbox, "home"), alpha = join(sandbox, "alpha");
await Promise.all([shotsDir, logs, ppm, home, alpha].map((p) => mkdir(p, { recursive: true })));
for (const name of readdirSync(shotsDir)) if (/\.png$/.test(name)) rmSync(join(shotsDir, name), { force: true });
const webDir = resolve(process.env.PPM_ASSISTANT_WEB_DIR ?? "dist/web");
assert(existsSync(join(webDir, "assets/monaco/vs/loader.js")), `no web build with Monaco at ${webDir}`);

await writeFile(join(alpha, "README.md"), "# Alpha\n");
const git = (...args) => execFileSync("git", args, { cwd: alpha, stdio: "pipe" });
git("init", "-q");
git("-c", "user.email=e2e@example.invalid", "-c", "user.name=e2e", "add", ".");
git("-c", "user.email=e2e@example.invalid", "-c", "user.name=e2e", "commit", "-q", "-m", "init");

const OWNER = 1001;
const steps = [];
const pass = (name) => { steps.push(name); console.log(`PASS ${name}`); };
let fake, backend, browser, web, failed = null;

async function freePort() {
  const l = createServer();
  await new Promise((r) => l.listen(0, "127.0.0.1", r));
  const p = l.address().port;
  await new Promise((r) => l.close(r));
  return p;
}

/** Every button of a card, with its rendered height, in order. */
async function cardButtons(card) {
  return card.locator("button:visible").evaluateAll((all) => all.map((b) => ({ text: b.textContent.trim(), h: Math.round(b.getBoundingClientRect().height) })));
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
  console.log(`fixture pid ${backend.pid}, fake Telegram pid ${fake.pid}`);
  const fx = fixtureApi(web);
  await fx.post("/api/projects", { name: "alpha", path: alpha });
  await until("bridge running", async () => (await fx.tg("bridge")).running, 30000);
  const main = (await fx.post("/api/project/__assistant__/chat/sessions", { providerId: "claude", title: "Assistant" })).data.id;
  await fx.post("/api/assistant/telegram/bind", { sessionId: main, chatId: String(OWNER) });
  const { data: { settings } } = await fx.api("/api/assistant/settings");
  await fx.api("/api/assistant/settings", { method: "PUT", body: JSON.stringify({ ...settings, timezone: "UTC", digest: { enabled: false, time: "08:00" }, permission_mode: "ask" }) });

  const aChat = (await fx.post("/api/project/alpha/chat/sessions", { providerId: "claude", title: "Alpha lead" })).data.id;

  const modulePath = process.env.PPM_PLAYWRIGHT_MODULE;
  const pw = modulePath ? await import(pathToFileURL(modulePath).href) : await import("playwright");
  browser = await pw.chromium.launch({
    headless: true, args: ["--disable-dev-shm-usage"],
    ...(process.env.PPM_PLAYWRIGHT_EXECUTABLE ? { executablePath: process.env.PPM_PLAYWRIGHT_EXECUTABLE } : {}),
  });
  const onboarded = () => {
    if (window.top !== window) return;
    localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
  };
  const desktop = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: "block" });
  await desktop.addInitScript(onboarded);
  const page = await desktop.newPage();
  const pageErrors = [];
  page.on("pageerror", (e) => pageErrors.push(`${e}\n${e.stack ?? ""}`));
  const k = loopKit({ web, fx, tg: phone(fakeInfo.control), page, shotsDir, owner: OWNER, record: () => {} });
  await k.managerTurn("alpha", aChat, "seed-alpha", [], "Keep the alpha release plan", "default");
  await k.idle(aChat);
  // Made the manager the way Settings does, so the rules file is written.
  await fx.api("/api/assistant/managers/alpha", { method: "PUT", body: JSON.stringify({ sessionId: aChat }) });
  await until("rules file written", () => existsSync(join(alpha, ".ppm", "manager.md")), 30000);

  // The manager rewrites its rules: three template lines gone and 45 lines added — 48 changed lines.
  const rulesPath = join(alpha, ".ppm", "manager.md");
  const original = readFileSync(rulesPath, "utf8");
  const bullets = original.split("\n").filter((l) => /^- /.test(l.trim()));
  assert.ok(bullets.length >= 3, "the template has rule lines to remove");
  const dropped = bullets.slice(0, 3).map((l) => l.trim());
  const added = Array.from({ length: 45 }, (_, i) => `- Rule ${String(i + 1).padStart(2, "0")}: keep step ${i + 1} of the release checklist written down in the plan file.`);
  const rewritten = `${original.split("\n").filter((l) => !dropped.includes(l.trim())).join("\n").trimEnd()}\n${added.join("\n")}\n`;
  await k.managerTurn("alpha", aChat, "rw-write", [{ writeFile: { path: ".ppm/manager.md", text: rewritten } }], "rewrite your rules");
  await k.idle(aChat);
  await k.managerTurn("alpha", aChat, "rw-next", [], "carry on");
  await k.idle(aChat);
  const card = await k.cardOf("rules_change");
  assert.notEqual(card.payload.rulesComplete, true, "the card's stored copy is not the whole change");
  assert.equal(card.payload.changes.length, 40, "the stored copy keeps 40 lines");
  const { change } = (await fx.api(`/api/assistant/cards/${card.id}/rules-change`)).data;
  assert.equal(change.waiting, true);
  assert.equal(change.changes.length, 48, "the route gives every changed line");
  pass("a 48-line held change: the card keeps 40, the route gives all 48");

  // Desktop: the card in the Assistant shows the whole change with Approve on it.
  await page.goto(`${web}/project/alpha/assistant`);
  const streamCard = k.body().locator('[data-assistant-card="rules_change"][data-card-status="open"]').last();
  await streamCard.locator("[data-rules-change-full]").waitFor({ timeout: 30000 });
  assert.equal(await streamCard.locator("[data-rules-change-full] [data-diff-op]").count(), 48, "all 48 lines on the card");
  assert.match(await streamCard.locator("[data-rules-change-count]").innerText(), /48 lines/);
  const pre = streamCard.locator("[data-rules-change-full] pre");
  const box = await pre.evaluate((el) => ({ scroll: el.scrollHeight, client: el.clientHeight, overflow: getComputedStyle(el).overflowY }));
  assert.ok(box.scroll > box.client && box.overflow === "auto", `the diff scrolls (${JSON.stringify(box)})`);
  const desktopButtons = await cardButtons(streamCard);
  assert.deepEqual(desktopButtons.filter((x) => ["Approve change", "Revert", "Open in Settings"].includes(x.text)).map((x) => x.text), ["Approve change", "Revert", "Open in Settings"]);
  for (const x of desktopButtons) assert.equal(x.h, 28, `"${x.text}" is 28px on a desktop (${x.h})`);
  await streamCard.scrollIntoViewIfNeeded();
  await k.shot("01-desktop-card-whole-change");
  await streamCard.screenshot({ path: join(shotsDir, "02-desktop-card-only.png") });
  pass("desktop: the card shows all 48 lines, scrollable, with Approve / Revert / Open in Settings at 28px");

  // "Open in Settings" opens that project's manager rules dialog on the held change.
  await streamCard.getByRole("button", { name: "Open in Settings" }).click();
  const held = page.locator("[data-rules-change]").first();
  await held.waitFor({ timeout: 20000 });
  assert.match(await page.getByRole("dialog").last().innerText(), /alpha manager rules/);
  assert.ok(await held.getByRole("button", { name: "Approve change" }).isVisible(), "the dialog offers the decision");
  await k.shot("03-desktop-open-in-settings");
  await page.keyboard.press("Escape");
  pass("desktop: Open in Settings lands on alpha's manager rules dialog with the held change");

  // Telegram: too long to approve there, so the copy links to the card in PPM.
  const tgCard = await k.tg.waitFor(OWNER, "rules card", (m) => m.text.includes("Open the whole change in PPM"), 30000);
  const link = /href="([^"]*\/rules-change\/[0-9a-f-]{36})"/.exec(tgCard.html ?? "")?.[1];
  assert.ok(link?.endsWith(`/rules-change/${card.id}`), `the Telegram copy links to the card (${link})`);
  const tgLabels = (tgCard.reply_markup?.inline_keyboard ?? []).flat().map((x) => x.text);
  assert.ok(tgLabels.includes("Revert") && !tgLabels.includes("Approve change"), `Revert but no Approve on Telegram (${tgLabels.join(", ")})`);
  await writeFile(join(shotsDir, "04-telegram-copy.txt"), `${tgCard.text}\n\nHTML:\n${tgCard.html}\n`);
  pass("Telegram: the copy says it is too long and links to /rules-change/<card id>");

  // Phone 390: the card in the Assistant, the Settings jump, then the Telegram link, where Approve works.
  const phoneCtx = await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, deviceScaleFactor: 2, serviceWorkers: "block" });
  await phoneCtx.addInitScript(onboarded);
  const mobile = await phoneCtx.newPage();
  mobile.on("pageerror", (e) => pageErrors.push(`${e}\n${e.stack ?? ""}`));
  await mobile.goto(`${web}/project/alpha/assistant`);
  const phoneCard = mobile.locator('[data-assistant-body]:visible [data-assistant-card="rules_change"][data-card-status="open"]').last();
  await phoneCard.locator("[data-rules-change-full]").waitFor({ timeout: 30000 });
  assert.equal(await phoneCard.locator("[data-rules-change-full] [data-diff-op]").count(), 48);
  for (const x of await cardButtons(phoneCard)) assert.equal(x.h, 26, `"${x.text}" is 26px on a phone (${x.h})`);
  await phoneCard.scrollIntoViewIfNeeded();
  await mobile.screenshot({ path: join(shotsDir, "05-phone-card-whole-change.png") });
  await phoneCard.getByRole("button", { name: "Open in Settings" }).click();
  await mobile.locator("[data-rules-change]").first().waitFor({ timeout: 20000 });
  await mobile.screenshot({ path: join(shotsDir, "06-phone-open-in-settings.png") });
  pass("phone: the card shows all 48 lines with 26px buttons; Open in Settings opens the rules sheet on the held change");

  // The manager writes a newer change before anyone decided: the first card closes by itself, in PPM
  // and on Telegram, and the newer one waits with its own link.
  const added2 = [...added, "- Rule 46: tag every release in git before announcing it."];
  const rewritten2 = `${original.split("\n").filter((l) => !dropped.includes(l.trim())).join("\n").trimEnd()}\n${added2.join("\n")}\n`;
  await k.managerTurn("alpha", aChat, "rw2-write", [{ writeFile: { path: ".ppm/manager.md", text: rewritten2 } }], "rewrite your rules again");
  await k.idle(aChat);
  await k.managerTurn("alpha", aChat, "rw2-next", [], "carry on again");
  await k.idle(aChat);
  const card2 = await until("the newer card", async () => (await k.cards()).find((c) => c.kind === "rules_change" && c.status === "open" && c.id !== card.id));
  const first = await until("the first card closed", async () => (await k.cards()).find((c) => c.id === card.id && c.status !== "open"));
  assert.equal(first.answer?.note, "Replaced by a newer proposal");
  await until("the first Telegram copy says it was replaced", async () =>
    (await k.tg.sent(OWNER)).find((m) => m.message_id === tgCard.message_id && m.text.includes("Replaced by a newer proposal")));
  await phoneCard.waitFor({ state: "detached", timeout: 15000 }).catch(() => {});
  pass("a newer change replaces the waiting one: the first card closes in PPM and its Telegram copy says so");
  const tgCard2 = await k.tg.waitFor(OWNER, "newer rules card", (m) => m.message_id !== tgCard.message_id && (m.html ?? "").includes(`/rules-change/${card2.id}`), 30000);
  const link2 = /href="([^"]*\/rules-change\/[0-9a-f-]{36})"/.exec(tgCard2.html)[1];

  await mobile.goto(link2.replace(/^https?:\/\/[^/]+/, web));
  const viewer = mobile.locator('[data-testid="rules-change-viewer"]');
  await viewer.locator("[data-rules-change-full]").waitFor({ timeout: 30000 });
  assert.equal(await viewer.locator("[data-rules-change-full] [data-diff-op]").count(), 49);
  assert.ok(!new URL(mobile.url()).pathname.startsWith("/rules-change/"), `the card's address is dropped once it is open (${mobile.url()})`);
  await mobile.screenshot({ path: join(shotsDir, "07-phone-telegram-link.png") });
  await viewer.getByRole("button", { name: "Approve change" }).click();
  await until("approved", async () => (await k.rules("alpha")).rules.proposed === null, 20000);
  const approved = readFileSync(rulesPath, "utf8");
  assert.ok(added2.every((l) => approved.includes(l)) && dropped.every((l) => !approved.includes(l)), "the whole change is in force");
  await viewer.locator('[data-card-status="answered"]').waitFor({ timeout: 15000 });
  await mobile.screenshot({ path: join(shotsDir, "08-phone-approved.png") });
  pass("phone: the newer card's Telegram link opens it with all 49 lines; Approve puts the whole change in force");

  const unexpected = pageErrors.filter((e) => !/read the 'serviceWorker' property/.test(e));
  assert.deepEqual(unexpected, [], "no page errors");
} catch (error) {
  failed = error;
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
  console.log(`${steps.length} checks passed${failed ? ", 1 failed" : ""}; screenshots in ${shotsDir}; logs in ${logs}`);
  // A failed run inside a throwaway container takes its logs with it: print the end of each.
  if (failed) {
    for (const name of existsSync(logs) ? readdirSync(logs) : []) {
      const text = readFileSync(join(logs, name), "utf8").split("\n").slice(-40).join("\n");
      console.error(`--- ${name} (last 40 lines)\n${text}`);
    }
  }
  if (failed) process.exitCode = 1;
  else rmSync(sandbox, { recursive: true, force: true });
  process.exit(process.exitCode ?? 0);
}
