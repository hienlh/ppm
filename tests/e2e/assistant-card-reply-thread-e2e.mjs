// Under a card the user replied to, the user's own reply sits above the manager's answer to it, in
// the order they happened, every round of it. End to end on the manager-loop fixture: a manager
// files a Done report, the user replies twice in PPM and the scripted manager answers each time;
// the card in the Assistant's stream shows reply 1, answer 1, reply 2, answer 2 — on a 1440 px
// desktop and a 390 px phone — and the answer that goes to Telegram under the card's copy quotes
// the reply above it. A needs-decision card shows its reply the moment it is sent, waiting for the
// manager (folded and opened), then the answer in the same round; folded, one line of the reply.
// Every control drawn in the cards is measured against docs/design-guidelines.md rule 3.
//
// With PPM_REPLY_THREAD_BEFORE=1 only the screenshots are taken (for a build without this change).
//
// Sample data only (no client, payroll or tax details). Run in the capped e2e image:
//   PPM_ASSISTANT_WEB_DIR=<web build with Monaco> PPM_REPLY_THREAD_SHOTS=<dir> node tests/e2e/assistant-card-reply-thread-e2e.mjs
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

const BEFORE = process.env.PPM_REPLY_THREAD_BEFORE === "1";
const sandbox = await mkdtemp(join(tmpdir(), "ppm-reply-thread-e2e-"));
const shotsDir = resolve(process.env.PPM_REPLY_THREAD_SHOTS ?? join(sandbox, "shots"));
const prefix = BEFORE ? "before" : "after";
const logs = join(sandbox, "logs");
const ppmHome = join(sandbox, "ppm-home"), home = join(sandbox, "home"), projDir = join(sandbox, "demo");
await Promise.all([shotsDir, logs, ppmHome, home, projDir].map((p) => mkdir(p, { recursive: true })));
const webDir = resolve(process.env.PPM_ASSISTANT_WEB_DIR ?? "dist/web");
assert(existsSync(join(webDir, "assets/monaco/vs/loader.js")), `no web build with Monaco at ${webDir}`);
await writeFile(join(projDir, "README.md"), "# demo\n");
const git = (...args) => execFileSync("git", args, { cwd: projDir, stdio: "pipe" });
git("init", "-q");
git("-c", "user.email=e2e@example.invalid", "-c", "user.name=e2e", "add", ".");
git("-c", "user.email=e2e@example.invalid", "-c", "user.name=e2e", "commit", "-q", "-m", "init");

const DONE = {
  kind: "done", title: "DEMO-68 (autoscaler) xong: lịch mới chạy, tối T6 không cần giữ máy tay",
  body: "Merge, apply và xoá 2 stack cũ xong. Lần chạy đầu là 02:00 UTC đêm nay, em đã hẹn kiểm lúc 02:20.",
};
const REPLY_1 = "Comment deploy note lên ticket rồi chuyển Done giúp anh nhé";
const ANSWER_1 = "- **DEMO-68:** em đã comment deploy note và chuyển ticket sang **Done**.\n- Lần chạy đầu vẫn là 02:00 UTC đêm nay.";
const REPLY_2 = "OK. Còn máy dr-bridge thì sao?";
const ANSWER_2 = "Máy dr-bridge cần IP public; chat DR đang soạn PR, có PR thì em gửi anh thẻ xin OK merge.";
const DECIDE = { kind: "needs_decision", title: "DEMO-31: dọn log cũ trên máy staging?", body: "Ổ đĩa đang 91%." };
const DECIDE_REPLY = "Xoá log cũ hơn 30 ngày.\n\nGiữ lại log lỗi nhé.";
const DECIDE_ANSWER = "Dạ, em xoá ngay và giữ log lỗi.";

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

/** The rounds under a card and every control drawn in the stream's cards, as the user sees them. */
const measure = (card) => card.evaluate((root) => {
  const box = (el) => { const r = el.getBoundingClientRect(); return { top: Math.round(r.top), w: Math.round(r.width * 10) / 10, h: Math.round(r.height * 10) / 10 }; };
  const rounds = [...root.querySelectorAll("[data-card-followup-round]")].map((round) => {
    const reply = round.querySelector("[data-card-followup-reply]");
    const answer = round.querySelector("[data-card-followup-answer]");
    return {
      reply: reply?.innerText ?? null, replyBox: reply ? box(reply) : null,
      answer: answer?.innerText ?? null, answerBox: answer ? box(answer) : null,
    };
  });
  const controls = [...root.querySelectorAll("button, a[role=button]")]
    .filter((el) => el.getClientRects().length > 0 && !el.hasAttribute("data-answered-toggle"))
    .map((el) => ({ text: (el.textContent ?? "").trim().slice(0, 30), ...box(el), minHeight: getComputedStyle(el).minHeight }));
  return { rounds, controls };
});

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
  await fx.post("/api/projects", { name: "Demo", path: projDir });
  await until("bridge running", async () => (await fx.tg("bridge")).running, 30000);
  const main = (await fx.post("/api/project/__assistant__/chat/sessions", { providerId: "claude", title: "Assistant" })).data.id;
  await fx.post("/api/assistant/telegram/bind", { sessionId: main, chatId: String(OWNER) });
  const { data: { settings } } = await fx.api("/api/assistant/settings");
  await fx.api("/api/assistant/settings", { method: "PUT", body: JSON.stringify({ ...settings, timezone: "UTC", digest: { enabled: false, time: "08:00" } }) });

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

  // ---- A manager files a Done report and a decision; both go to Telegram in full ----
  const manager = (await fx.post("/api/project/Demo/chat/sessions", { providerId: "claude", title: "Manager" })).data.id;
  await k.managerTurn("Demo", manager, "seed", [], "Keep the plan", "default");
  await k.idle(manager);
  await fx.api("/api/assistant/managers/Demo", { method: "PUT", body: JSON.stringify({ sessionId: manager }) });
  await fx.api("/api/assistant/managers/Demo", { method: "PATCH", body: JSON.stringify({ telegramDetail: "full" }) });
  const file = async (label, card) => {
    await k.managerTurn("Demo", manager, label, [{ session: "report_to_assistant", args: card }], `File ${label}`, "default");
    const [r] = await k.answered(label, 1);
    assert.equal(r.isError, false, r.text);
    await k.idle(manager);
    return k.cardOf(card.kind, card.title);
  };
  const done = await file("c-done", DONE);
  const decide = await file("c-decide", DECIDE);
  const doneCopy = await tg.waitFor(OWNER, "the Done card's copy", (m) => m.text.includes("DEMO-68"));
  ok("a Done report and a decision are filed, and the report went to Telegram");

  /** The user's reply in PPM, the manager's scripted answer, and the round kept on the card. */
  async function replyAndAnswer(card, label, reply, answer, force, { ops = [], whileWaiting } = {}) {
    const before = (await k.cards()).find((c) => c.id === card.id)?.followUp?.at ?? 0;
    await k.script(label, ops, { match: reply.split("\n")[0], sessionId: manager, reply: answer });
    const res = await fx.post(`/api/assistant/cards/${card.id}/reply`, { text: reply, ...(force ? { force: true } : {}) });
    assert.ok(res.ok !== false && !res.error, `reply sent: ${JSON.stringify(res).slice(0, 200)}`);
    await whileWaiting?.();
    await until(`${label} ran`, () => fx.turnOf(label), 30000);
    await k.idle(manager);
    // A provider that names no turn is judged after a short grace on the Assistant's clock.
    await k.advance(3_500);
    return until(`${label}: answer kept`, async () => {
      const f = (await k.cards()).find((c) => c.id === card.id)?.followUp;
      return f && f.at > before ? f : null;
    }, 30000);
  }
  await replyAndAnswer(done, "a-done-1", REPLY_1, ANSWER_1, false);
  await k.advance(60_000);
  await replyAndAnswer(done, "a-done-2", REPLY_2, ANSWER_2, true);
  // The manager takes a while over this one: meanwhile the reply is on the card, waiting.
  await replyAndAnswer(decide, "a-decide", DECIDE_REPLY, DECIDE_ANSWER, false, { ops: [{ sleep: 9000 }], whileWaiting: async () => {
    if (!BEFORE) {
      const [round] = (await k.cards()).find((c) => c.id === decide.id).followUps ?? [];
      assert.equal(round?.state, "waiting", "the reply is kept the moment it is sent");
      assert.equal(round.reply, DECIDE_REPLY);
    }
    await page.goto(`${web}/project/Demo/assistant`);
    const fold = k.body().locator("[data-answered-card]", { hasText: "DEMO-31" });
    await fold.waitFor({ timeout: 15000 });
    await fold.scrollIntoViewIfNeeded();
    await page.waitForTimeout(300);
    await fold.screenshot({ path: join(shotsDir, `${prefix}-desktop-1440-decision-waiting-folded.png`) });
    if (!BEFORE) {
      assert.equal(await fold.locator("[data-answered-reply]").innerText(), "You: Xoá log cũ hơn 30 ngày. Giữ lại log lỗi nhé.");
      assert.ok(await fold.locator("[data-answered-waiting]").isVisible(), "folded, it says the manager is still to answer");
    }
    await fold.locator("[data-answered-toggle]").click();
    await page.waitForTimeout(400);
    await fold.screenshot({ path: join(shotsDir, `${prefix}-desktop-1440-decision-waiting-opened.png`) });
    if (!BEFORE) {
      const round = fold.locator("[data-card-followup-round]");
      assert.equal(await round.count(), 1);
      assert.equal(await round.getAttribute("data-card-followup-state"), "waiting");
      assert.ok((await round.locator("[data-card-followup-reply]").innerText()).includes("Giữ lại log lỗi nhé."));
      assert.ok(await round.locator("[data-card-followup-waiting]").isVisible(), "opened, the reply says it waits");
      assert.equal(await round.locator("[data-card-followup-answer]").count(), 0, "no answer yet");
      ok("the reply shows at once, folded and opened, waiting for the manager's answer");
    }
  } });
  if (!BEFORE) {
    const rounds = (await k.cards()).find((c) => c.id === decide.id).followUps;
    assert.deepEqual(rounds.map((r) => [r.state ?? "answered", r.reply, r.text]), [["answered", DECIDE_REPLY, DECIDE_ANSWER]], "the answer went into the same round");
  }
  ok("two rounds on the report and one on the decision were answered");

  if (!BEFORE) {
    const kept = (await k.cards()).find((c) => c.id === done.id);
    assert.deepEqual(kept.followUps.map((r) => [r.reply, r.text]), [[REPLY_1, ANSWER_1], [REPLY_2, ANSWER_2]]);
    assert.ok(kept.followUps.every((r) => typeof r.repliedAt === "number" && r.repliedAt < r.at), "each reply came before its answer");
    ok("the card keeps both rounds, each reply whole beside its answer");

    // ---- Telegram: the answer under the report's copy quotes the reply above it ----
    const answers = await until("both answers on Telegram", async () => {
      const sent = await tg.sent(OWNER);
      const under = sent.filter((m) => m.reply_to === doneCopy.message_id && m.text.includes("The manager's answer"));
      return under.length >= 2 ? under : null;
    }, 30000);
    for (const [m, reply, answer] of [[answers[0], REPLY_1, "em đã comment deploy note"], [answers[1], REPLY_2, "Máy dr-bridge cần IP public"]]) {
      // `html` is the message as sent; `text` is what Telegram shows once it parsed the HTML.
      assert.ok(m.html?.includes(`<blockquote>${reply}</blockquote>`), `quoted: ${(m.html ?? m.text).slice(0, 300)}`);
      assert.ok(m.text.indexOf(reply) < m.text.indexOf(answer), "the quote comes before the answer");
    }
    await writeFile(join(shotsDir, "telegram-followups.json"), JSON.stringify(answers.map((m) => ({ reply_to: m.reply_to, html: m.html, text: m.text })), null, 2));
    ok("Telegram: each answer quotes the user's reply above it, under the report's copy");
  }

  // ---- The stream, desktop and phone ----
  async function look(pg, kit, name, phoneSize) {
    await pg.goto(`${web}/project/Demo/assistant`);
    const body = kit.body();
    const report = body.locator('[data-assistant-card="done"]', { hasText: "DEMO-68" }).last();
    await report.waitFor({ timeout: 30000 });
    await report.scrollIntoViewIfNeeded();
    await pg.waitForTimeout(600);
    await report.screenshot({ path: join(shotsDir, `${prefix}-${name}-report.png`) });
    await pg.screenshot({ path: join(shotsDir, `${prefix}-${name}-page.png`) });
    const fold = body.locator("[data-answered-card]", { hasText: "DEMO-31" });
    await fold.scrollIntoViewIfNeeded();
    await pg.waitForTimeout(300);
    await fold.screenshot({ path: join(shotsDir, `${prefix}-${name}-decision-folded.png`) });
    const foldedReply = await fold.locator("[data-answered-reply]").innerText().catch(() => null);
    await fold.locator("[data-answered-toggle]").click();
    await fold.locator("[data-card-followup]").waitFor({ timeout: 5000 });
    await pg.waitForTimeout(400);
    await fold.screenshot({ path: join(shotsDir, `${prefix}-${name}-decision-opened.png`) });
    if (BEFORE) return null;
    const seen = await measure(report);
    assert.equal(seen.rounds.length, 2, "two rounds under the report");
    for (const [i, reply, answer] of [[0, REPLY_1, "em đã comment deploy note"], [1, REPLY_2, "Máy dr-bridge cần IP public"]]) {
      const r = seen.rounds[i];
      assert.ok(r.reply?.includes(reply), `round ${i + 1} shows the reply: ${r.reply}`);
      assert.ok(r.answer?.includes(answer), `round ${i + 1} shows the answer: ${r.answer}`);
      assert.ok(r.replyBox.top < r.answerBox.top, `round ${i + 1}: the reply is above the answer`);
    }
    assert.ok(seen.rounds[0].answerBox.top < seen.rounds[1].replyBox.top, "the second reply comes after the first answer");
    assert.ok(!seen.rounds[0].answer.includes("**"), "the answer is rendered, not shown as Markdown");
    assert.equal(foldedReply, "You: Xoá log cũ hơn 30 ngày. Giữ lại log lỗi nhé.", "folded, one line of the reply");
    const opened = await measure(fold);
    assert.ok(opened.rounds[0]?.reply?.includes("Giữ lại log lỗi nhé."), "opened, the decision shows the whole reply");
    const want = phoneSize ? 26 : 28;
    for (const c of [...seen.controls, ...opened.controls]) {
      assert.notEqual(c.minHeight, "44px", `${c.text}: no 44 px minimum`);
      assert.ok(c.h <= want + 0.5, `${c.text}: ${c.h}px tall, at most ${want}px`);
    }
    await fold.locator("[data-answered-toggle]").click();
    return { report: seen, decision: opened };
  }
  const deskSeen = await look(page, k, "desktop-1440", false);
  ok(BEFORE ? "desktop shots taken" : "desktop: reply 1, answer 1, reply 2, answer 2, in order; controls at most 28 px");

  const phoneCtx = await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, serviceWorkers: "block" });
  await phoneCtx.addInitScript(onboardingDone);
  const mob = await phoneCtx.newPage();
  mob.on("pageerror", (e) => pageErrors.push(`${e}\n${e.stack ?? ""}`));
  const mk = loopKit({ web, fx, tg, page: mob, shotsDir, owner: OWNER, record: () => {} });
  const mobSeen = await look(mob, mk, "phone-390", true);
  ok(BEFORE ? "phone shots taken" : "phone: the same order; controls at most 26 px");

  if (!BEFORE) await writeFile(join(shotsDir, "measurements.json"), JSON.stringify({ desktop: deskSeen, phone: mobSeen }, null, 2));
  assert.deepEqual(pageErrors, [], pageErrors.join("\n"));
  ok("no page errors");
} catch (e) {
  failure = e;
} finally {
  await browser?.close().catch(() => {});
  backend?.kill("SIGTERM");
  fake?.kill("SIGTERM");
}
console.log(`\n${checks.length} checks passed; shots in ${shotsDir}; logs in ${logs}`);
if (failure) {
  console.error(`FAIL ${failure.stack ?? failure}`);
  process.exit(1);
}
