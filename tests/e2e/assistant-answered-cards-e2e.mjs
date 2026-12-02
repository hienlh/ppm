// "Which card did I just press?" — the user answers three cards (a choice on Telegram, an OK on a
// draft in PPM, a choice on a project that shows only titles on Telegram), then tells the Assistant
// on Telegram they pressed the wrong one. Checks, with the real server, bridge and Assistant tool
// endpoint (scripted provider, fake Telegram Bot API, no real model or PPM data):
//   - Allow on Telegram and Deny in PPM on cards asking to run a tool are listed for the Assistant
//     with the tool and the chat, never the command (it holds a fake token here);
//   - each press is confirmed at once on Telegram: a toast naming it, and the card's message
//     rewritten with ✅ beside the choice and "You chose: …" / "You gave your OK: send this draft to …";
//   - the Assistant's next turn carries "Cards the user answered", newest first, with title, what the
//     answer set off, the label, the time and the channel — and, answering on the phone, no details of
//     the title-only project;
//   - `card_lookup` lists the latest answers and shows one card whole, drawn as a proper tool card
//     in the Assistant window (desktop 1440 and phone 390).
//
//   PPM_ASSISTANT_WEB_DIR=<web build with Monaco> PPM_ANSWERED_CARDS_SHOTS=<dir> node tests/e2e/assistant-answered-cards-e2e.mjs
import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, rmSync } from "node:fs";
import { mkdtemp, mkdir, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir, homedir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import assert from "node:assert/strict";
import { fixtureApi, phone, startChild, until, labelsOf } from "./assistant-telegram/harness.mjs";
import { loopKit } from "./assistant-manager-loop/loop-kit.mjs";

const sandbox = await mkdtemp(join(tmpdir(), "ppm-answered-cards-e2e-"));
const shotsDir = resolve(process.env.PPM_ANSWERED_CARDS_SHOTS ?? join(sandbox, "shots"));
const logs = join(sandbox, "logs");
const ppmHome = join(sandbox, "ppm-home"), home = join(sandbox, "home");
const nxDir = join(sandbox, "nxsys"), payDir = join(sandbox, "payroll");
await Promise.all([shotsDir, logs, ppmHome, home, nxDir, payDir].map((p) => mkdir(p, { recursive: true })));
for (const name of readdirSync(shotsDir)) if (/^\d\d-|^results|^telegram-|^assistant-/.test(name)) rmSync(join(shotsDir, name), { force: true });
const webDir = resolve(process.env.PPM_ASSISTANT_WEB_DIR ?? "dist/web");
assert(existsSync(join(webDir, "assets/monaco/vs/loader.js")), `no web build with Monaco at ${webDir}`);
for (const dir of [nxDir, payDir]) {
  await writeFile(join(dir, "README.md"), "# project\n");
  const git = (...args) => execFileSync("git", args, { cwd: dir, stdio: "pipe" });
  git("init", "-q");
  git("-c", "user.email=e2e@example.invalid", "-c", "user.name=e2e", "add", ".");
  git("-c", "user.email=e2e@example.invalid", "-c", "user.name=e2e", "commit", "-q", "-m", "init");
}

/** Written for this test: ticket ids and a PR, no client, payroll or tax details. */
const SHIP = {
  kind: "needs_decision",
  title: "NX-6402: export fix is ready — how do we ship it?",
  body: "The nightly export fix is in PR #4120: CI green, one approval.",
  options: [
    { id: "merge-now", label: "Merge and deploy to staging now", description: "Merge PR #4120 into develop today." },
    { id: "staging-first", label: "Test on staging first", description: "Deploy the branch to staging, run the export once, then merge." },
    { id: "hold", label: "Hold until Monday", description: "Wait for the second review." },
  ],
};
const POST = {
  kind: "needs_decision",
  title: "NX-6398: post the fix summary to the team?",
  body: "Short summary for the dev channel.",
  draft: { to: "Slack #nxsys-dev", text: "NX-6398 is fixed in PR #4118, on staging this afternoon." },
};
const PRIVATE = {
  kind: "needs_decision",
  title: "PAY-12: rerun the March export?",
  body: "Two ways to redo it.",
  options: [
    { id: "tonight", label: "Rerun tonight", description: "PRIVATE-DETAIL rerun the batch after hours." },
    { id: "monday", label: "Rerun on Monday", description: "PRIVATE-DETAIL wait for the new template." },
  ],
};

const OWNER = 1001;
const checks = [];
const ok = (name) => { checks.push(name); console.log(`PASS ${name}`); };
let fake, backend, browser, web, failure = null;

async function freePort() {
  const l = createServer();
  await new Promise((r) => l.listen(0, "127.0.0.1", r));
  const p = l.address().port;
  await new Promise((r) => l.close(r));
  return p;
}
const onboardingDone = () => {
  if (window.top !== window) return;
  localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
};
const escapeHtml = (s) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");

/** A Telegram-like page of messages the fake Bot API received, with keyboards and the button toasts. */
function telegramPage(messages, toasts = []) {
  const bubble = (m) => {
    const rows = (m.reply_markup?.inline_keyboard ?? []).map((row) =>
      `<div class="row">${row.map((b) => `<span class="btn">${escapeHtml(b.text)}${b.url ? " ↗" : ""}</span>`).join("")}</div>`).join("");
    const mine = m.fromUser ? " mine" : "";
    return `<div class="msg${mine}"><div class="bubble">${m.html ?? escapeHtml(m.text)}</div>${rows ? `<div class="kb">${rows}</div>` : ""}</div>`;
  };
  return `<!doctype html><meta charset="utf-8"><style>
    body{margin:0;background:#8eb8d6;font:15px/1.4 -apple-system,"Segoe UI",Roboto,sans-serif;padding:12px}
    .head{background:#517da2;color:#fff;margin:-12px -12px 12px;padding:12px 16px;font-weight:600}
    .msg{max-width:380px;margin:0 0 12px}.msg.mine{margin-left:auto}
    .bubble{background:#fff;border-radius:12px 12px 12px 4px;padding:8px 11px;white-space:pre-wrap;word-wrap:break-word;color:#000}
    .mine .bubble{background:#effdde;border-radius:12px 12px 4px 12px}
    .kb{margin-top:4px}.row{display:flex;gap:4px;margin-top:4px}
    .btn{flex:1;text-align:center;background:rgba(0,0,0,.28);color:#fff;border-radius:8px;padding:8px 6px;font-size:14px;font-weight:500}
    .toast{background:rgba(0,0,0,.75);color:#fff;border-radius:10px;padding:8px 12px;margin:0 auto 12px;max-width:340px;font-size:14px}
    .note{font-size:11px;color:#234;margin:0 0 10px}
  </style><div class="head">PPM Assistant (bot)</div><p class="note">Fake Telegram (tests/helpers/fake-telegram-bot-api.ts): the HTML and buttons PPM sent, drawn as Telegram would; toasts are the button answers.</p>${toasts.map((t) => `<div class="toast">${escapeHtml(t)}</div>`).join("")}${messages.map(bubble).join("")}`;
}
const toastText = (answer) => String(answer?.text ?? answer?.params?.text ?? JSON.stringify(answer));

try {
  const f = startChild("bun", ["tests/e2e/fixtures/fake-telegram-server.ts"], { env: { ...process.env }, log: join(logs, "fake-telegram.log"), ready: /FAKE_TELEGRAM (\{.*\})/ });
  fake = f.child;
  const fakeInfo = JSON.parse((await f.ready)[1]);
  const port = await freePort();
  web = `http://127.0.0.1:${port}`;
  const env = {
    ...process.env, PPM_HOME: ppmHome, HOME: home, USERPROFILE: home, PPM_HTML_TEST_REAL_HOME: homedir(),
    PPM_HTML_TEST_PORT: String(port), PPM_ASSISTANT_WEB_DIR: webDir,
    PPM_ASSISTANT_FIXTURE_STATE: join(sandbox, "scripted-provider-state.json"),
    PPM_ASSISTANT_APPROVAL_TIMEOUT_MS: "600000",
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
  console.log(`fixture server pid=${backend.pid} port=${port}; fake telegram pid=${fake.pid}`);
  const fx = fixtureApi(web);
  await fx.post("/api/projects", { name: "Nxsys", path: nxDir });
  await fx.post("/api/projects", { name: "Payroll", path: payDir });
  await until("bridge running", async () => (await fx.tg("bridge")).running, 30000);
  const main = (await fx.post("/api/project/__assistant__/chat/sessions", { providerId: "claude", title: "Assistant" })).data.id;
  await fx.post("/api/assistant/telegram/bind", { sessionId: main, chatId: String(OWNER) });
  const { data: { settings } } = await fx.api("/api/assistant/settings");
  await fx.api("/api/assistant/settings", { method: "PUT", body: JSON.stringify({ ...settings, timezone: "Asia/Saigon", digest: { enabled: false, time: "08:00" } }) });

  const modulePath = process.env.PPM_PLAYWRIGHT_MODULE;
  const pw = modulePath ? await import(pathToFileURL(modulePath).href) : await import("playwright");
  browser = await pw.chromium.launch({
    headless: true, args: ["--disable-dev-shm-usage"],
    ...(process.env.PPM_PLAYWRIGHT_EXECUTABLE ? { executablePath: process.env.PPM_PLAYWRIGHT_EXECUTABLE } : {}),
    ...(process.env.PPM_PLAYWRIGHT_CHANNEL ? { channel: process.env.PPM_PLAYWRIGHT_CHANNEL } : {}),
  });
  const desk = await browser.newContext({ viewport: { width: 1440, height: 1000 }, serviceWorkers: "block" });
  await desk.addInitScript(onboardingDone);
  const page = await desk.newPage();
  const pageErrors = [];
  page.on("pageerror", (e) => pageErrors.push(`${e}\n${e.stack ?? ""}`));
  const tg = phone(fakeInfo.control);
  const k = loopKit({ web, fx, tg, page, shotsDir, owner: OWNER, record: () => {} });

  // Two managers: Nxsys shows cards whole on Telegram, Payroll titles only.
  const nxManager = (await fx.post("/api/project/Nxsys/chat/sessions", { providerId: "claude", title: "QL Nxsys" })).data.id;
  const payManager = (await fx.post("/api/project/Payroll/chat/sessions", { providerId: "claude", title: "QL Payroll" })).data.id;
  for (const [project, sid] of [["Nxsys", nxManager], ["Payroll", payManager]]) {
    await k.managerTurn(project, sid, `seed-${project}`, [], `Keep the plan ${project}`, "default");
    await k.idle(sid);
    await fx.api(`/api/assistant/managers/${project}`, { method: "PUT", body: JSON.stringify({ sessionId: sid }) });
  }
  await fx.api("/api/assistant/managers/Nxsys", { method: "PATCH", body: JSON.stringify({ telegramDetail: "full" }) });
  await fx.api("/api/assistant/managers/Payroll", { method: "PATCH", body: JSON.stringify({ telegramDetail: "title" }) });

  async function report(project, sid, label, args) {
    await k.managerTurn(project, sid, label, [{ session: "report_to_assistant", args }], `Report ${label}`, "default");
    const [r] = await k.answered(label, 1);
    assert.equal(r.isError, false, r.text);
    await k.idle(sid);
  }
  await report("Nxsys", nxManager, "r-ship", SHIP);
  await report("Nxsys", nxManager, "r-post", POST);
  await report("Payroll", payManager, "r-private", PRIVATE);
  const cardsNow = await k.cards();
  const ship = cardsNow.find((c) => c.title === SHIP.title);
  const post = cardsNow.find((c) => c.title === POST.title);
  const priv = cardsNow.find((c) => c.title === PRIVATE.title);
  assert.ok(ship && post && priv, "three cards are open");
  ok("three cards filed: a choice and a draft (Nxsys, whole on Telegram), a choice (Payroll, titles only)");

  // ---- 1. A choice pressed on Telegram ----
  const shipCopy = await tg.waitText(OWNER, "NX-6402");
  const before = (await tg.answers()).length;
  await tg.pressLabel(OWNER, shipCopy, "2. Test on staging first");
  const toast = toastText(await tg.answerAfter(before));
  assert.equal(toast, 'You chose "Test on staging first". Sent to the Nxsys manager.');
  const shipEnded = await tg.waitFor(OWNER, "the card's message says what was pressed", (m) => m.message_id === shipCopy.message_id && m.text.includes("✅ You chose:"));
  assert.ok(shipEnded.text.includes("✅ You chose: 2. Test on staging first"), shipEnded.text);
  assert.ok(shipEnded.text.includes("✅ 2. Test on staging first: Deploy the branch"), "the list marks the choice");
  assert.match(shipEnded.text, /on Telegram · \d\d:\d\d/);
  assert.equal(labelsOf(shipEnded).filter((l) => /^\d\. /.test(l)).length, 0, "the buttons are gone");
  await k.idle(nxManager);
  const tgPage = await browser.newPage({ viewport: { width: 420, height: 400 } });
  await tgPage.setContent(telegramPage([shipEnded], [toast]));
  await tgPage.screenshot({ path: join(shotsDir, "01-telegram-choice-confirmed.png"), fullPage: true });
  ok("Telegram choice: the toast names it, the message is rewritten with ✅ and \"You chose: 2. Test on staging first\"");

  // ---- 2. An OK on a draft given in PPM, and a choice on the title-only project ----
  const postCopy = await tg.waitText(OWNER, "NX-6398");
  const okRes = await fx.api(`/api/assistant/cards/${post.id}/ok`, { method: "POST", body: JSON.stringify({ draftSha256: post.payload.draft.sha256 }) });
  assert.equal(okRes.ok ?? true, true, JSON.stringify(okRes));
  const postEnded = await tg.waitFor(OWNER, "the draft card says the OK", (m) => m.message_id === postCopy.message_id && m.text.includes("✅ You gave your OK"));
  assert.ok(postEnded.text.includes("✅ You gave your OK: send this draft to Slack #nxsys-dev"), postEnded.text);
  assert.match(postEnded.text, /in PPM · \d\d:\d\d/);
  await k.idle(nxManager);
  const privCopy = await tg.waitText(OWNER, "PAY-12");
  assert.ok(!privCopy.text.includes("PRIVATE-DETAIL"), "a title-only card shows no body on Telegram");
  await fx.api(`/api/assistant/cards/${priv.id}/choose`, { method: "POST", body: JSON.stringify({ optionId: "monday" }) });
  const privEnded = await tg.waitFor(OWNER, "the private card ended", (m) => m.message_id === privCopy.message_id && m.text.includes("✅ You chose"));
  assert.ok(privEnded.text.includes("✅ You chose one of its choices"), privEnded.text);
  assert.ok(!privEnded.text.includes("Rerun on Monday"), "the title-only card names no choice on Telegram");
  await k.idle(payManager);
  await tgPage.setContent(telegramPage([postEnded, privEnded]));
  await tgPage.screenshot({ path: join(shotsDir, "02-telegram-ok-and-private-confirmed.png"), fullPage: true });
  await writeFile(join(shotsDir, "telegram-confirmations.txt"), [shipEnded, postEnded, privEnded]
    .map((m) => `--- message ${m.message_id} (parse_mode ${m.parse_mode})\nHTML:\n${m.html}\n\nAs Telegram shows it:\n${m.text}\n`).join("\n") + `\nToast after the Telegram press: ${toast}\n`);
  ok("PPM OK on a draft: Telegram says \"You gave your OK: send this draft to Slack #nxsys-dev\"; the title-only card names no choice");

  // ---- 2b. Cards asking to run a tool: Allow on Telegram, Deny in PPM ----
  const SECRET = "SECRET-TOKEN-123";
  const openApprovals = async () => (await k.cards()).filter((c) => c.kind === "approval" && c.status === "open");
  await k.managerTurn("Nxsys", nxManager, "a-allow", [{ builtin: "Bash", input: { command: `npm run deploy -- --token ${SECRET}` } }], "Deploy nxsys to staging", "default");
  const allowCard = await until("the first tool card", async () => (await openApprovals())[0], 30000);
  const allowCopy = await tg.waitFor(OWNER, "the tool card on Telegram", (m) => m.text.includes("npm run deploy") && labelsOf(m).includes("Allow"));
  const beforeAllow = (await tg.answers()).length;
  await tg.pressLabel(OWNER, allowCopy, "Allow");
  await tg.answerAfter(beforeAllow);
  await until("Allow on Telegram ended the card", async () => (await k.cards()).find((c) => c.id === allowCard.id)?.status === "resolved", 30000);
  await k.idle(nxManager);
  await k.managerTurn("Nxsys", nxManager, "a-deny", [{ builtin: "Bash", input: { command: `rm -rf tmp --token ${SECRET}` } }], "Clean the temp folder", "default");
  const denyCard = await until("the second tool card", async () => (await openApprovals()).find((c) => c.id !== allowCard.id), 30000);
  await fx.api(`/api/assistant/cards/${denyCard.id}/answer`, { method: "POST", body: JSON.stringify({ decision: "deny" }) });
  await until("Deny in PPM answered the card", async () => (await k.cards()).find((c) => c.id === denyCard.id)?.status === "answered", 30000);
  await k.idle(nxManager);
  ok("tool cards: Allow pressed on Telegram, Deny pressed in PPM");

  // ---- 3. "I pressed the wrong one" on Telegram: the Assistant's turn knows which cards ----
  const WRONG = "A mới nhấn lộn thẻ trên, hỏi lại a đi";
  await k.script("t-wrong", [{ mcp: "card_lookup", args: {} }], { match: WRONG, reply: "Anh vừa bấm 3 thẻ; thẻ mới nhất là PAY-12. Anh muốn chọn lại thẻ nào?" });
  await tg.send(OWNER, WRONG);
  const wrongTurn = await until("the Assistant's turn from Telegram", () => fx.turnOf("t-wrong"), 30000);
  const ctx = wrongTurn.sharedContext ?? "";
  await writeFile(join(shotsDir, "assistant-context-telegram-turn.txt"), ctx);
  const block = ctx.slice(ctx.indexOf("Cards the user answered since your last turn"));
  assert.ok(block.startsWith("Cards the user answered"), "the turn carries the answered-cards entry");
  const at = (s) => block.indexOf(s);
  const order = [denyCard, allowCard, priv, post, ship].map((c) => at(`card ${c.id.slice(0, 8)}`));
  assert.ok(order.every((pos, i) => pos > 0 && (i === 0 || pos > order[i - 1])), `newest first: ${order.join(", ")}`);
  assert.ok(block.includes(`, in PPM: approval card ${denyCard.id.slice(0, 8)}`) && block.includes(`, on Telegram: approval card ${allowCard.id.slice(0, 8)}`), "each tool card with its channel");
  assert.ok(block.includes("Answer: pressed Deny on that project's manager chat's request to use \"Bash\"."));
  assert.ok(block.includes("Answer: pressed Allow on that project's manager chat's request to use \"Bash\"."));
  assert.ok(block.includes("it went ahead.") && block.includes("it was told no."));
  assert.ok(!block.includes(SECRET) && !block.includes("npm run deploy") && !block.includes("rm -rf"), "no command or argument of a tool card");
  assert.ok(block.includes('Title: "PAY-12: rerun the March export?"'));
  assert.ok(block.includes("Answer: pressed one of its choices. The choice, draft and words are left out: this project shows card titles only on Telegram, and your answer can reach the phone."), "title-only details stay out on the phone");
  assert.ok(!block.includes("PRIVATE-DETAIL") && !block.includes("Rerun on Monday"));
  assert.ok(block.includes('Answer: OK on the draft: send this draft to "Slack #nxsys-dev"'));
  assert.ok(block.includes('Answer: pressed the choice "Test on staging first" (id staging-first). The card says this choice means: "Deploy the branch to staging, run the export once, then merge."'));
  assert.match(block, /#5 \d\d:\d\d \d+ \w+ \(Asia\/Saigon\) = \d{4}-\d\d-\d\dT[\d:.]+Z, on Telegram/);
  assert.match(block, /#4 \d\d:\d\d \d+ \w+ \(Asia\/Saigon\) = [^,]+, in PPM/);
  const [lookupAll] = await k.answered("t-wrong", 1);
  assert.equal(lookupAll.isError, false, lookupAll.text);
  const listed = JSON.parse(lookupAll.text);
  assert.deepEqual(listed.answered.map((c) => c.id), [denyCard.id, allowCard.id, priv.id, post.id, ship.id], "card_lookup lists the latest answers first");
  assert.equal(listed.answered[0].answer.what, "denied");
  assert.equal(listed.answered[1].answer.what, "allowed");
  assert.ok(!lookupAll.text.includes(SECRET), "card_lookup's list carries no command either");
  assert.ok(!lookupAll.text.includes("PRIVATE-DETAIL") && !lookupAll.text.includes("Rerun on Monday"), "and keeps the title-only project's details out on the phone");
  assert.equal(listed.answered[4].answer.label, "Test on staging first");
  const reply = await tg.waitText(OWNER, "Anh vừa bấm 3 thẻ");
  ok("Assistant turn from Telegram: answered cards newest first (Deny and Allow on tool cards included, with no command) with title, effect, label, time and channel; title-only details left out; card_lookup lists them");

  // ---- 4. In PPM: one card looked up, drawn as a tool card (desktop 1440, phone 390) ----
  await page.goto(`${web}/project/Nxsys/assistant`);
  const body = k.body();
  await body.locator('[data-ppm-tool-card="mcp__ppm-assistant__card_lookup"]').first().waitFor({ timeout: 30000 });
  const ASK = `Thẻ ${ship.id.slice(0, 8)} là gì?`;
  await k.askAssistant("t-one", [{ mcp: "card_lookup", args: { card: ship.id.slice(0, 8) } }], ASK, { reply: "Thẻ NX-6402: anh đã chọn \"Test on staging first\" trên Telegram." });
  const [lookupOne] = await k.answered("t-one", 1);
  const one = JSON.parse(lookupOne.text).card;
  assert.equal(one.id, ship.id);
  assert.equal(one.answer.what, "choice");
  assert.equal(one.answer.setsOff, "Deploy the branch to staging, run the export once, then merge.");
  assert.equal(one.choices.length, 3, "typed in PPM, the card is shown whole");
  const oneTurn = await fx.turnOf("t-one");
  assert.ok(!(oneTurn.sharedContext ?? "").includes("Cards the user answered"), "the entry is news once");
  const toolCards = body.locator('[data-ppm-tool-card="mcp__ppm-assistant__card_lookup"]');
  await until("both tool cards drawn", async () => (await toolCards.count()) >= 2, 30000);
  const listCard = toolCards.first();
  const oneCard = toolCards.last();
  await oneCard.waitFor({ timeout: 15000 });
  assert.match(await listCard.textContent(), /Listed answered cards.*latest: “Bash” · denied.*5 cards/s);
  assert.match(await oneCard.textContent(), /Looked up card.*“NX-6402: export fix is ready — how do we ship it\?”.*chose “Test on staging first”/s);
  assert.equal(await oneCard.locator(`[data-ppm-tool-open-chat="${nxManager}"]`).count(), 1, "Open chat for the card's manager chat");
  assert.equal(await body.locator("[data-tool-ref]", { hasText: /mcp__ppm-assistant__card_lookup/ }).count(), 0, "never the raw tool name");
  await oneCard.scrollIntoViewIfNeeded();
  await page.waitForTimeout(400);
  await page.screenshot({ path: join(shotsDir, "03-desktop-1440-card-lookup-tool-cards.png") });
  await oneCard.screenshot({ path: join(shotsDir, "04-desktop-card-lookup-one-card.png") });
  ok("PPM: card_lookup shows one card whole; its tool cards read \"Listed answered cards\" and \"Looked up card · title · chose …\" with Open chat");

  // The answered card itself in PPM: the choice ticked, and how it ended.
  await body.locator("[data-answered-card]", { hasText: SHIP.title }).locator("[data-answered-toggle]").click();
  const doneCard = body.locator(`[data-assistant-card="needs_decision"][data-card-status="answered"]`, { hasText: SHIP.title }).last();
  await doneCard.waitFor({ timeout: 15000 });
  await doneCard.scrollIntoViewIfNeeded();
  assert.equal(await doneCard.locator('[data-card-choice="staging-first"][data-chosen]').count(), 1, "PPM ticks the choice pressed");
  assert.match(await doneCard.locator("[data-card-status-line]").textContent(), /Chose "Test on staging first" on Telegram/);
  await doneCard.screenshot({ path: join(shotsDir, "05-desktop-answered-card-in-ppm.png") });
  ok("PPM's own card ticks the choice pressed on Telegram and says so under it");

  const phoneCtx = await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, serviceWorkers: "block" });
  await phoneCtx.addInitScript(onboardingDone);
  const mob = await phoneCtx.newPage();
  mob.on("pageerror", (e) => pageErrors.push(`${e}\n${e.stack ?? ""}`));
  const mk = loopKit({ web, fx, tg, page: mob, shotsDir, owner: OWNER, record: () => {} });
  await mob.goto(`${web}/project/Nxsys/assistant`);
  const mobCards = mk.body().locator('[data-ppm-tool-card="mcp__ppm-assistant__card_lookup"]');
  await until("phone: tool cards drawn", async () => (await mobCards.count()) >= 2, 30000);
  await mobCards.last().scrollIntoViewIfNeeded();
  await mob.waitForTimeout(500);
  const box = await mobCards.last().boundingBox();
  assert.ok(box && box.x >= 0 && box.x + box.width <= 390, `phone: the tool card fits the screen (${JSON.stringify(box)})`);
  await mob.screenshot({ path: join(shotsDir, "06-phone-390-card-lookup-tool-cards.png") });
  ok("phone 390: the card_lookup tool cards fit the screen");
  await phoneCtx.close();

  await tgPage.setContent(telegramPage([shipEnded, postEnded, privEnded, { text: WRONG, fromUser: true }, reply]));
  await tgPage.screenshot({ path: join(shotsDir, "07-telegram-whole-conversation.png"), fullPage: true });

  const unexpected = pageErrors.filter((e) => !/read the 'serviceWorker' property/.test(e));
  if (unexpected.length) throw new Error(`page errors:\n${unexpected.join("\n")}`);
} catch (error) {
  failure = String(error.stack ?? error);
  console.error(`FAIL ${failure}`);
  try { for (const [i, p] of (browser?.contexts() ?? []).flatMap((c) => c.pages()).entries()) await p.screenshot({ path: join(shotsDir, `failure-${i}.png`) }); } catch { /* none */ }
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
  console.log(`stopped fixture pid=${backend?.pid} (exit ${backend?.exitCode}), fake telegram pid=${fake?.pid}`);
  await writeFile(join(shotsDir, "results.json"), JSON.stringify({ checks, failure }, null, 2));
  console.log(`${checks.length} checks passed${failure ? ", then a failure" : ""}; screenshots in ${shotsDir}; logs in ${logs}`);
  if (failure) process.exitCode = 1;
  process.exit(process.exitCode ?? 0);
}
