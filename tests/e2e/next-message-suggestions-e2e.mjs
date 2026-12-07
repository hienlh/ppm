// Next-message suggestions, end to end on the production Vite bundle: after a turn the person typed,
// PPM offers the message it expects next — ghost text in the desktop composer (Tab takes it, never
// sends), a chip on a phone (a tap takes it), a button under the PPM Assistant's answer on Telegram
// (a press sends it). A disposable server (tests/e2e/fixtures/next-message-suggestions-server.ts)
// runs every chat on a scripted provider and the suggestion one-shot on another, whose answer is
// always `<next>run the tests</next>`; the real Claude provider is replaced by a guard that fails
// the run if anything reaches it. Telegram is the fake Bot API (tests/e2e/fixtures/fake-telegram-
// server.ts), a process of its own the driver plays the phone through.
//
//   a  desktop 1440×900: ghost after a turn; Tab puts it in the box and sends nothing; Enter on the
//      empty box sends nothing; one typed character removes the ghost
//   b  phone 390×844: the chip after a turn; a tap puts it in the box and sends nothing
//   c  a turn the server starts (origin `schedule`): no one-shot, no suggestion event
//   d  Settings → AI Provider: the switch on, the scripted model, today's spend
//   e  Telegram: the answer's last page gets the button; a press sends it; a withdrawn button
//      answers "out of date"; the used button pressed again is refused; neither sends anything
//   f  the setting switched off: no one-shot, no suggestion event
//
// Screenshots (desktop-1440-ghost.png, desktop-1440-accepted.png, phone-390-chip.png,
// settings-pane.png), the server and fake Telegram logs, the Telegram chat and results.json go to
// PPM_SUGGEST_SHOTS (default: plans/reports/next-message-suggestions-shots under the working
// directory). PPM_SUGGEST_WEB_DIR is a scratch web build; one is built there when it holds none.
// No real model, no real Telegram, no real PPM data: PPM_HOME and HOME are scratch folders.
//
// Build the scratch bundle once (from the worktree, into a folder outside it):
//
//   bun node_modules/vite/bin/vite.js build --outDir <scratch-web> --emptyOutDir
//
// Run on the host (Node 20+, Bun, a Playwright install; PPM_PLAYWRIGHT_CHANNEL=chrome uses the
// installed Chrome):
//
//   PPM_PLAYWRIGHT_MODULE=<playwright>/index.mjs PPM_PLAYWRIGHT_CHANNEL=chrome \
//     PPM_SUGGEST_WEB_DIR=<scratch-web> PPM_SUGGEST_SHOTS=<main checkout>/plans/reports/next-message-suggestions-shots \
//     node --max-old-space-size=4096 tests/e2e/next-message-suggestions-e2e.mjs
//
// Or in the capped e2e image, worktree read-only (the image names its own Playwright and Chromium
// through PPM_PLAYWRIGHT_MODULE / PPM_PLAYWRIGHT_EXECUTABLE; an empty /web is built in the container):
//
//   docker run --rm --cpus=4 --memory=6g --ulimit core=0 -v <worktree>:/app:ro -v ppm-e2e-nm:/app/node_modules \
//     -v <scratch-web>:/web -v <screenshots>:/out -w /app -e IS_SANDBOX=1 -e NODE_OPTIONS=--max-old-space-size=4096 \
//     -e PPM_SUGGEST_WEB_DIR=/web -e PPM_SUGGEST_SHOTS=/out ppm-e2e-chromium:latest \
//     sh -c 'bun install --frozen-lockfile && node tests/e2e/next-message-suggestions-e2e.mjs'
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { mkdir, mkdtemp, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { homedir, tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const SUGGESTION = "run the tests";
const CHAT_PROVIDER = "scripted-chat";
const PROJECT = "alpha";
/** A phrase of the scripted chat answer: the one-shot's prompt must carry it. */
const REPLY_PHRASE = "trailing commas";
const TG_CHAT = 777;
const DESKTOP = { viewport: { width: 1440, height: 900 } };
const PHONE = { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, deviceScaleFactor: 2 };

const sandbox = await mkdtemp(join(tmpdir(), "ppm-suggest-e2e-"));
const shots = resolve(process.env.PPM_SUGGEST_SHOTS ?? "plans/reports/next-message-suggestions-shots");
const webDir = resolve(process.env.PPM_SUGGEST_WEB_DIR ?? join(sandbox, "web"));
const ppm = join(sandbox, "ppm"), home = join(sandbox, "home"), project = join(sandbox, "projects", PROJECT);
await Promise.all([shots, ppm, home, project].map((p) => mkdir(p, { recursive: true })));
await writeFile(join(project, "README.md"), "# Alpha\n\nA parser.\n");

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const results = [];
const failures = [];
let lastPage = null;

function record(name, detail = {}) {
  results.push({ name, passed: true, ...detail });
  console.log(`PASS ${name}${Object.keys(detail).length ? ` ${JSON.stringify(detail)}` : ""}`);
}
async function scenario(label, fn) {
  try {
    record(label, (await fn()) ?? {});
  } catch (e) {
    const message = String(e?.stack ?? e);
    failures.push({ scenario: label, error: message });
    results.push({ name: label, passed: false, error: message });
    console.log(`FAIL ${label}: ${message}`);
    try { await lastPage?.screenshot({ path: join(shots, `FAIL-${label.replace(/[^a-z0-9]+/gi, "-").slice(0, 60)}.png`) }); } catch { /* page gone */ }
  }
}

/** Polls `fn` until it returns a truthy value or the time runs out. */
async function until(label, fn, timeout = 30000, every = 150) {
  const start = Date.now();
  let last;
  while (Date.now() - start < timeout) {
    try { last = await fn(); if (last) return last; } catch (e) { last = e; }
    await sleep(every);
  }
  throw new Error(`Timeout: ${label} (last: ${last instanceof Error ? last.message : JSON.stringify(last)?.slice(0, 300)})`);
}

function run(cmd, args) {
  return new Promise((done, reject) => {
    const child = spawn(cmd, args, { cwd: process.cwd(), stdio: ["ignore", "pipe", "pipe"] });
    let log = "";
    child.stdout.on("data", (s) => { log += s; });
    child.stderr.on("data", (s) => { log += s; });
    child.on("error", reject);
    child.on("exit", (code) => (code === 0 ? done(log) : reject(new Error(`${cmd} ${args.join(" ")} exited ${code}: ${log.slice(-800)}`))));
  });
}

async function freePort() {
  const listener = createServer();
  await new Promise((r) => listener.listen(0, "127.0.0.1", r));
  const port = listener.address().port;
  await new Promise((r) => listener.close(r));
  return port;
}

/** A child process with its output kept; `ready` resolves with the first match of `pattern`. */
function startChild(args, env, pattern) {
  const child = spawn("bun", args, { cwd: process.cwd(), env, stdio: ["ignore", "pipe", "pipe"] });
  const out = { log: "" };
  const ready = new Promise((resolveReady, reject) => {
    const timer = setTimeout(() => reject(new Error(`${args.join(" ")} did not start: ${out.log.slice(-1500)}`)), 90000);
    const look = () => {
      const m = pattern.exec(out.log);
      if (m) { clearTimeout(timer); resolveReady(m); }
    };
    child.stdout.on("data", (s) => { out.log += s; look(); });
    child.stderr.on("data", (s) => { out.log += s; look(); });
    child.on("exit", (code) => { clearTimeout(timer); reject(new Error(`${args.join(" ")} exited ${code}: ${out.log.slice(-1500)}`)); });
  });
  return { child, out, ready };
}

async function stopChild(child) {
  if (!child || child.exitCode !== null) return;
  const exited = new Promise((r) => child.once("exit", r));
  child.kill("SIGTERM");
  await Promise.race([exited, sleep(5000)]);
  if (child.exitCode === null) child.kill("SIGKILL");
}

let fake, backend, browser, web, control;
try {
  if (!existsSync(join(webDir, "index.html"))) {
    await writeFile(join(shots, "vite.log"), await run("bun", ["node_modules/vite/bin/vite.js", "build", "--outDir", webDir, "--emptyOutDir"]));
  }
  if (!existsSync(join(webDir, "index.html"))) throw new Error(`No web bundle in ${webDir}`);

  fake = startChild(["tests/e2e/fixtures/fake-telegram-server.ts"], { ...process.env }, /FAKE_TELEGRAM (\{[^\n]*\})/);
  const fakeInfo = JSON.parse((await fake.ready)[1]);
  control = fakeInfo.control;

  const port = await freePort();
  web = `http://127.0.0.1:${port}`;
  const fixtureEnv = {
    ...process.env,
    PPM_HOME: ppm, HOME: home, USERPROFILE: home, PPM_HTML_TEST_REAL_HOME: homedir(), PPM_HTML_TEST_PORT: String(port),
    PPM_SUGGEST_WEB_DIR: webDir, PPM_SUGGEST_PROJECT_DIR: project,
    PPM_TELEGRAM_API_BASE: fakeInfo.api,
    PPM_ASSISTANT_FAKE_TELEGRAM_TOKEN: fakeInfo.token,
    PPM_ASSISTANT_FAKE_TELEGRAM_CHATS: JSON.stringify([[String(TG_CHAT), String(TG_CHAT), "Phone"]]),
    PPM_ASSISTANT_FAKE_TELEGRAM_DEBOUNCE_MS: "300",
  };
  delete fixtureEnv.PPM_ALLOW_PROD_DB;
  delete fixtureEnv.PPM_FIXTURE_LEAVE_INTROS;
  backend = startChild(["tests/e2e/fixtures/next-message-suggestions-server.ts"], fixtureEnv, /Next-message suggestions fixture ready/);
  await backend.ready;
  await until("API ready", async () => (await fetch(`${web}/api/health`, { headers: { Connection: "close" } })).ok, 60000);

  const modulePath = process.env.PPM_PLAYWRIGHT_MODULE;
  const pw = modulePath ? await import(pathToFileURL(modulePath).href) : await import("playwright");
  browser = await pw.chromium.launch({
    headless: true,
    // playwright-core ships no browser: the e2e image names its own Chromium.
    ...(process.env.PPM_PLAYWRIGHT_EXECUTABLE
      ? { executablePath: process.env.PPM_PLAYWRIGHT_EXECUTABLE }
      : process.env.PPM_PLAYWRIGHT_CHANNEL ? { channel: process.env.PPM_PLAYWRIGHT_CHANNEL } : {}),
  });

  // ── Helpers over the fixture ───────────────────────────────────────────────────────────────
  async function api(path, init = {}) {
    const response = await fetch(web + path, { ...init, headers: { "Content-Type": "application/json", Connection: "close" } });
    const body = await response.json();
    assert(response.ok, `${path}: ${JSON.stringify(body)}`);
    return body;
  }
  const state = () => api("/__suggest-test/state");
  const skipOf = async (sessionId) => (await api(`/__suggest-test/skip?session=${encodeURIComponent(sessionId)}`)).reason;
  const liveOf = async (sessionId) => (await api(`/__suggest-test/live?session=${encodeURIComponent(sessionId)}`)).live;
  const turnsOf = (s, sessionId) => s.turns.filter((t) => t.sessionId === sessionId);
  const suggestedOf = (s, sessionId) => s.news.filter((n) => n.kind === "suggested" && n.sessionId === sessionId);
  /** The chat ended its turn and is quiet again. */
  const idle = async (sessionId) => { const live = await liveOf(sessionId); return !!live && !live.running && live.phase === "idle"; };

  /** Every `next_message_suggestion*` frame the page's chat socket received. */
  function trackSuggestionFrames(page) {
    const frames = [];
    page.on("websocket", (ws) => {
      if (!ws.url().includes("/chat/")) return;
      ws.on("framereceived", ({ payload }) => {
        if (typeof payload !== "string" || !payload.includes("next_message_suggestion")) return;
        try {
          const m = JSON.parse(payload);
          if (m && typeof m.type === "string" && m.type.startsWith("next_message_suggestion")) frames.push({ type: m.type, id: m.id, text: m.text, at: Date.now() });
        } catch { /* not a JSON frame */ }
      });
    });
    return frames;
  }

  /** The tour put away on this device, so only the chat is on screen. */
  function tourDismissed() {
    if (window.top !== window) return;
    localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
  }

  /** A new chat on the scripted provider, opened on its own page in a fresh browser context. */
  async function openChat(device, title) {
    const created = await api(`/api/project/${PROJECT}/chat/sessions`, { method: "POST", body: JSON.stringify({ providerId: CHAT_PROVIDER, title }) });
    const sessionId = created.data.id;
    const context = await browser.newContext({ ...device, serviceWorkers: "block" });
    await context.addInitScript(tourDismissed);
    const page = await context.newPage();
    lastPage = page;
    const errors = [];
    page.on("pageerror", (e) => errors.push(String(e)));
    const frames = trackSuggestionFrames(page);
    await page.goto(`${web}/project/${PROJECT}/chat/${CHAT_PROVIDER}/${sessionId}`);
    const box = page.locator('textarea[aria-label="Message"]:visible').first();
    await box.waitFor({ timeout: 30000 });
    return { sessionId, context, page, box, errors, frames };
  }

  /** Sends `text` as a person and waits for the turn to end and its suggestion to arrive. */
  async function sendAndAwaitSuggestion(chat, text, send) {
    const before = await state();
    const seen = new Set(suggestedOf(before, chat.sessionId).map((n) => n.id));
    await chat.box.fill(text);
    await send();
    await until(`turn for "${text}" reached the provider`, async () => turnsOf(await state(), chat.sessionId).some((t) => t.message.includes(text)));
    await until("the turn ended", () => idle(chat.sessionId));
    return until("a new suggestion was offered", async () => {
      const fresh = suggestedOf(await state(), chat.sessionId).filter((n) => !seen.has(n.id));
      return fresh.at(-1) ?? null;
    });
  }

  const ghostOf = (page) => page.locator("[data-composer-suggestion]");
  const desk = {};

  // ── a. Desktop ─────────────────────────────────────────────────────────────────────────────
  await scenario("a. desktop 1440: ghost text, Tab takes it without sending, typing and Enter", async () => {
    const chat = await openChat(DESKTOP, "Desktop suggestions");
    Object.assign(desk, chat);
    const { page, box, sessionId } = chat;

    const first = await sendAndAwaitSuggestion(chat, "fix the trailing comma bug in the parser", () => box.press("Enter"));
    assert.equal(first.text, SUGGESTION);
    const ghost = ghostOf(page);
    await ghost.waitFor({ state: "visible", timeout: 15000 });
    assert.ok((await ghost.textContent()).includes(SUGGESTION), "the ghost shows the suggestion");
    assert.equal(await box.inputValue(), "", "the box itself stays empty");
    const describedBy = await box.getAttribute("aria-describedby");
    assert.ok(describedBy, "the textarea names the suggestion for a screen reader");
    assert.equal((await page.locator(`[id="${describedBy}"]`).textContent())?.trim(), `Suggestion: ${SUGGESTION}, press Tab to use it`);
    // The one-shot ran on the scripted target, as configured, with the exchange in its prompt.
    const call = (await state()).oneShots.at(-1);
    assert.equal(call.providerId, "scripted-suggest");
    assert.equal(call.model, "mock-small");
    assert.equal(call.effort, "low");
    assert.equal(call.noThinking, true);
    assert.ok(call.prompt.includes("fix the trailing comma bug in the parser"), "the prompt holds what the person typed");
    assert.ok(call.prompt.includes(REPLY_PHRASE), "the prompt holds the assistant's answer");
    assert.ok(chat.frames.some((f) => f.type === "next_message_suggestion" && f.text === SUGGESTION), "the browser got the suggestion event");
    await page.screenshot({ path: join(shots, "desktop-1440-ghost.png") });

    // Tab puts it in the box and sends nothing.
    const turnsBeforeTab = turnsOf(await state(), sessionId).length;
    await box.focus();
    await page.keyboard.press("Tab");
    await until("Tab put the suggestion in the box", async () => (await box.inputValue()) === SUGGESTION, 5000);
    await sleep(1500);
    assert.equal(turnsOf(await state(), sessionId).length, turnsBeforeTab, "Tab sent nothing");
    assert.equal(await ghost.count(), 0, "the ghost is gone once taken");
    assert.equal(await box.inputValue(), SUGGESTION);
    await page.screenshot({ path: join(shots, "desktop-1440-accepted.png") });

    // An emptied box does not bring a used suggestion back.
    await box.fill("");
    await sleep(500);
    assert.equal(await ghost.count(), 0, "a suggestion already used is not offered again");

    // A fresh turn: a new ghost. Enter on the empty box sends nothing and leaves it.
    const second = await sendAndAwaitSuggestion(chat, "also handle nested arrays", () => box.press("Enter"));
    assert.notEqual(second.id, first.id, "each turn gets its own suggestion");
    await ghost.waitFor({ state: "visible", timeout: 15000 });
    const turnsBeforeEnter = turnsOf(await state(), sessionId).length;
    await box.focus();
    await page.keyboard.press("Enter");
    await sleep(1500);
    assert.equal(turnsOf(await state(), sessionId).length, turnsBeforeEnter, "Enter on an empty box sent nothing");
    assert.equal(await box.inputValue(), "", "Enter did not take the suggestion");
    assert.equal(await ghost.count(), 1, "the ghost is still offered after Enter on the empty box");

    // One typed character turns it down.
    await page.keyboard.type("x");
    await until("typing removed the ghost", async () => (await ghost.count()) === 0, 5000);
    assert.equal(await box.inputValue(), "x");
    await box.fill("");
    await sleep(400);
    assert.equal(await ghost.count(), 0, "a dismissed suggestion does not come back when the box is emptied");
    assert.deepEqual(chat.errors, [], "no page errors");
  });

  // ── b. Phone ───────────────────────────────────────────────────────────────────────────────
  await scenario("b. phone 390: chip after a turn, a tap puts it in the box", async () => {
    const chat = await openChat(PHONE, "Phone suggestions");
    const { page, box, sessionId } = chat;
    const send = page.locator('button[aria-label="Send message"]:visible').first();
    await sendAndAwaitSuggestion(chat, "fix the flaky login test", () => send.click());
    const chip = page.locator("[data-suggestion-chip]");
    await chip.waitFor({ state: "visible", timeout: 15000 });
    assert.equal(await chip.getAttribute("aria-label"), `Use suggestion: ${SUGGESTION}`);
    assert.ok((await chip.textContent()).includes(SUGGESTION));
    assert.equal(await page.locator("[data-composer-suggestion]:visible").count(), 0, "a phone shows the chip, not ghost text");
    // The answer is drawn by a lazily loaded renderer: wait for its words before the picture.
    await page.getByText("The parser now accepts trailing commas").first().waitFor({ state: "visible", timeout: 15000 });
    await page.screenshot({ path: join(shots, "phone-390-chip.png") });

    const turnsBefore = turnsOf(await state(), sessionId).length;
    await chip.tap();
    await until("the tap put the suggestion in the box", async () => (await box.inputValue()) === SUGGESTION, 5000);
    await sleep(1500);
    assert.equal(turnsOf(await state(), sessionId).length, turnsBefore, "the tap sent nothing");
    assert.equal(await chip.count(), 0, "the chip goes once used");
    assert.deepEqual(chat.errors, [], "no page errors");
    await chat.context.close();
  });

  // ── c. A turn the server starts ────────────────────────────────────────────────────────────
  await scenario("c. a turn started by a schedule gets no suggestion", async () => {
    assert.ok(desk.page, "needs the desktop chat of scenario a");
    lastPage = desk.page;
    const before = await state();
    const oneShotsBefore = before.oneShots.length;
    const suggestedBefore = suggestedOf(before, desk.sessionId).length;
    const turnsBefore = turnsOf(before, desk.sessionId).length;
    const framesBefore = desk.frames.filter((f) => f.type === "next_message_suggestion").length;
    await until("the desktop chat is idle", () => idle(desk.sessionId));

    const scheduled = await api("/__suggest-test/schedule", { method: "POST", body: JSON.stringify({ sessionId: desk.sessionId, text: "Nightly: check the parser tests" }) });
    assert.ok(scheduled.result?.ok, `the schedule's message was taken: ${JSON.stringify(scheduled)}`);
    await until("the scheduled turn reached the provider", async () => turnsOf(await state(), desk.sessionId).length > turnsBefore);
    await until("the scheduled turn ended", () => idle(desk.sessionId));
    // Time for a one-shot that should not happen.
    await sleep(3000);

    const after = await state();
    assert.equal(after.oneShots.length, oneShotsBefore, "no one-shot was spent on a scheduled turn");
    assert.equal(suggestedOf(after, desk.sessionId).length, suggestedBefore, "no suggestion was offered");
    assert.equal(desk.frames.filter((f) => f.type === "next_message_suggestion").length, framesBefore, "the browser got no suggestion event");
    assert.equal(await skipOf(desk.sessionId), "not-a-person");
    assert.equal(await ghostOf(desk.page).count(), 0, "no ghost text");
    await desk.context.close();
  });

  // ── d. Settings ────────────────────────────────────────────────────────────────────────────
  await scenario("d. Settings → AI Provider shows the switch on and today's spend", async () => {
    const route = await api("/api/settings/next-message-suggestions");
    const { settings, spentTodayUsd } = route.data;
    assert.equal(settings.enabled, true);
    assert.equal(settings.provider, "scripted-suggest");
    assert.ok(spentTodayUsd > 0, `the one-shots so far were charged (${spentTodayUsd})`);

    const context = await browser.newContext({ ...DESKTOP, serviceWorkers: "block" });
    await context.addInitScript(tourDismissed);
    const page = await context.newPage();
    lastPage = page;
    const errors = [];
    page.on("pageerror", (e) => errors.push(String(e)));
    await page.goto(`${web}/?openSettings=ai-provider`);
    const pane = page.locator('[data-settings="next-message-suggestions"]');
    await pane.waitFor({ state: "visible", timeout: 30000 });
    await pane.scrollIntoViewIfNeeded();
    const toggle = page.locator("#ai-suggestions-enabled");
    assert.equal(await toggle.getAttribute("aria-checked"), "true", "the switch is on");
    assert.equal(await page.locator("#ai-suggestions-model").inputValue(), "mock-small");
    assert.equal(await page.locator("#ai-suggestions-telegram").getAttribute("aria-checked"), "true", "the Telegram button is on");
    const spentLine = await page.locator("#ai-suggestions-cap-description").textContent();
    assert.ok(spentLine.includes(`Spent today: $${spentTodayUsd.toFixed(2)}`), `today's spend is shown: ${spentLine}`);
    await sleep(300);
    await page.screenshot({ path: join(shots, "settings-pane.png") });
    assert.deepEqual(errors, [], "no page errors");
    await context.close();
  });

  // ── e. Telegram ────────────────────────────────────────────────────────────────────────────
  await scenario("e. Telegram: a button on the answer, a press sends it, old buttons send nothing", async () => {
    const post = async (path, body) => {
      const r = await fetch(control + path, { method: "POST", headers: { "Content-Type": "application/json", Connection: "close" }, body: JSON.stringify(body) });
      const j = await r.json();
      assert.ok(r.ok, `${path}: ${JSON.stringify(j)}`);
      return j;
    };
    const chatView = async () => (await (await fetch(`${control}/chat?id=${TG_CHAT}`, { headers: { Connection: "close" } })).json()).sent;
    const answers = async () => (await fetch(`${control}/answers`, { headers: { Connection: "close" } })).json();
    const suggestionButton = (m) => m.reply_markup?.inline_keyboard?.flat().find((b) => b.text === SUGGESTION) ?? null;
    const pageWithButton = async (exceptIds) => {
      const withButton = (await chatView()).filter((m) => suggestionButton(m) && !exceptIds.has(m.message_id));
      return withButton.at(-1) ?? null;
    };
    const byId = async (id) => (await chatView()).find((m) => m.message_id === id) ?? null;
    const press = (messageId, data, stale = false) => post("/press", { chatId: TG_CHAT, userId: TG_CHAT, messageId, data, stale });
    const nextAnswer = async (count, label) => until(label, async () => {
      const all = await answers();
      return all.length > count ? all[count] : null;
    }, 15000);

    await until("the Telegram bridge is running", async () => (await api("/__suggest-test/tg/bridge")).running, 30000);

    // T1, typed on the phone: the answer's last page gets the button.
    await post("/push", { chatId: TG_CHAT, userId: TG_CHAT, text: "what changed in the parser today" });
    const t1 = await until("the message reached the Assistant", async () => (await state()).turns.find((t) => t.message.includes("what changed in the parser today")), 60000);
    const tgSession = t1.sessionId;
    const p1 = await until("the answer got the suggestion button", () => pageWithButton(new Set()), 30000);
    assert.ok((p1.text ?? "").includes(REPLY_PHRASE), `the button is on the answer's page: ${JSON.stringify(p1.text?.slice(0, 200))}`);
    const c1 = suggestionButton(p1).callback_data;

    // T2, typed again: the first button is withdrawn from its page, the new answer gets its own.
    await post("/push", { chatId: TG_CHAT, userId: TG_CHAT, text: "and the docs too" });
    await until("the first button was withdrawn", async () => !suggestionButton(await byId(p1.message_id)), 30000);
    const p2 = await until("the second answer got the button", () => pageWithButton(new Set([p1.message_id])), 30000);
    const c2 = suggestionButton(p2).callback_data;
    assert.notEqual(c2, c1);

    // A press sends the suggestion as the person's next message.
    const turnsBeforePress = turnsOf(await state(), tgSession).length;
    let answered = (await answers()).length;
    await press(p2.message_id, c2);
    assert.equal((await nextAnswer(answered, "the press was answered")).text, "Sent.");
    answered += 1;
    await until("the suggestion reached the Assistant", async () => {
      const after = turnsOf(await state(), tgSession);
      return after.length > turnsBeforePress && after.slice(turnsBeforePress).some((t) => t.message.includes(SUGGESTION));
    }, 30000);
    await until("the press is echoed in the chat", async () => (await chatView()).some((m) => (m.text ?? "").includes(`↳ ${SUGGESTION}`)), 15000);
    await until("the pressed button left its page", async () => !suggestionButton(await byId(p2.message_id)), 15000);
    await until("the Assistant's turn ended", () => idle(tgSession), 30000);

    // Neither an older, withdrawn button nor the used one sends anything.
    const turnsBeforeStale = turnsOf(await state(), tgSession).length;
    await press(p1.message_id, c1, true);
    const outOfDate = await nextAnswer(answered, "the withdrawn button was answered");
    answered += 1;
    assert.equal(outOfDate.text, "This suggestion is out of date.");
    await press(p2.message_id, c2, true);
    const again = await nextAnswer(answered, "the used button pressed again was answered");
    assert.ok(["This button is no longer valid.", "This suggestion is out of date."].includes(again.text), `the used button is refused: ${again.text}`);
    await sleep(2500);
    assert.equal(turnsOf(await state(), tgSession).length, turnsBeforeStale, "no stale press sent a message");
    await writeFile(join(shots, `telegram-${TG_CHAT}.json`), JSON.stringify(await chatView(), null, 2));
    return { usedButtonPressedAgain: again.text };
  });

  // ── f. Switched off ────────────────────────────────────────────────────────────────────────
  await scenario("f. with the setting off, a turn gets no suggestion", async () => {
    const off = await api("/api/settings/next-message-suggestions", { method: "PUT", body: JSON.stringify({ enabled: false }) });
    assert.equal(off.data.settings.enabled, false);
    const chat = await openChat(DESKTOP, "Suggestions off");
    const before = await state();
    await chat.box.fill("rename the parser module");
    await chat.box.press("Enter");
    await until("the turn reached the provider", async () => turnsOf(await state(), chat.sessionId).length > 0);
    await until("the turn ended", () => idle(chat.sessionId));
    await sleep(3000);
    const after = await state();
    assert.equal(after.oneShots.length, before.oneShots.length, "no one-shot while switched off");
    assert.equal(suggestedOf(after, chat.sessionId).length, 0, "no suggestion offered");
    assert.equal(chat.frames.filter((f) => f.type === "next_message_suggestion").length, 0, "the browser got no suggestion event");
    assert.equal(await skipOf(chat.sessionId), "disabled");
    assert.equal(await ghostOf(chat.page).count(), 0);
    assert.deepEqual(chat.errors, [], "no page errors");
    await chat.context.close();
  });

  // ── Nothing reached a real or unscripted model ─────────────────────────────────────────────
  await scenario("no real model was reached", async () => {
    const s = await state();
    assert.deepEqual(s.unexpected, [], `calls the fixture refused: ${JSON.stringify(s.unexpected)}`);
    assert.ok(s.oneShots.length > 0 && s.oneShots.every((c) => c.providerId === "scripted-suggest" && c.model === "mock-small"), "every one-shot ran on the scripted target");
  });
} catch (e) {
  failures.push({ scenario: "setup", error: String(e?.stack ?? e) });
  results.push({ name: "setup", passed: false, error: String(e?.stack ?? e) });
  console.log(`FAIL setup: ${e?.stack ?? e}`);
} finally {
  await writeFile(join(shots, "results.json"), JSON.stringify({ webDir, sandbox, results }, null, 2)).catch(() => {});
  await browser?.close().catch(() => {});
  await stopChild(backend?.child);
  if (control) await fetch(`${control}/exit`, { method: "POST" }).catch(() => {});
  await stopChild(fake?.child);
  await writeFile(join(shots, "server.log"), backend?.out.log ?? "").catch(() => {});
  await writeFile(join(shots, "fake-telegram.log"), fake?.out.log ?? "").catch(() => {});
}

console.log(failures.length ? `FAILED ${failures.length} scenario(s); artifacts in ${shots}` : `All scenarios passed; artifacts in ${shots}`);
process.exitCode = failures.length ? 1 : 0;
