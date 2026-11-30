// What the user is told and asked when an AI changes the team or the rules. A manager chat's
// scripted turn calls `create_session` with a role (an agent is made at once, no card in the chat,
// a "Team changed" note after) and `org_rules_propose`. With Settings → PPM Assistant → Manager
// chats → "AI rule changes wait for my approval" on (the default) the agent's first rules and the
// proposal wait on rules_change cards; switched off, a proposal is in force at once and leaves a
// "Rules updated" note. Checks the switch, the notes and the waiting cards on desktop, phone and
// Telegram, and photographs each.
//
// Same disposable fixture as the manager loop (scripted provider, fake Telegram, isolated PPM_HOME):
//   PPM_ASSISTANT_WEB_DIR=<web build with Monaco> PPM_ORG_NOTICE_SHOTS=<dir> node tests/e2e/org-notice-cards-e2e.mjs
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

const sandbox = await mkdtemp(join(tmpdir(), "ppm-org-notice-e2e-"));
const shotsDir = resolve(process.env.PPM_ORG_NOTICE_SHOTS ?? join(sandbox, "shots"));
const logs = join(sandbox, "logs");
const ppmHome = join(sandbox, "ppm-home"), home = join(sandbox, "home"), projectDir = join(sandbox, "alpha");
await Promise.all([shotsDir, logs, ppmHome, home, projectDir].map((p) => mkdir(p, { recursive: true })));
const webDir = resolve(process.env.PPM_ASSISTANT_WEB_DIR ?? "dist/web");
assert(existsSync(join(webDir, "assets/monaco/vs/loader.js")), `no web build with Monaco at ${webDir}`);
await writeFile(join(projectDir, "README.md"), "# alpha\n");
const git = (...args) => execFileSync("git", args, { cwd: projectDir, stdio: "pipe" });
git("init", "-q");
git("-c", "user.email=e2e@example.invalid", "-c", "user.name=e2e", "add", ".");
git("-c", "user.email=e2e@example.invalid", "-c", "user.name=e2e", "commit", "-q", "-m", "init");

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
/** A Telegram-like bubble for one message the fake Bot API received, its HTML drawn as Telegram would. */
const telegramPage = (m) => `<!doctype html><meta charset="utf-8"><style>
  body{margin:0;background:#8eb8d6;font:15px/1.4 -apple-system,"Segoe UI",Roboto,sans-serif;padding:12px}
  .head{background:#517da2;color:#fff;margin:-12px -12px 12px;padding:12px 16px;font-weight:600}
  .bubble{max-width:380px;background:#fff;border-radius:12px 12px 12px 4px;padding:8px 11px;white-space:pre-wrap;word-wrap:break-word;color:#000}
  .bubble pre{margin:4px 0;background:#f1f3f5;border-radius:6px;padding:6px 8px;white-space:pre-wrap;font-size:13px}
  .bubble blockquote{margin:4px 0;border-left:3px solid #517da2;padding-left:8px}
  .btn{display:block;max-width:380px;margin-top:4px;text-align:center;background:rgba(0,0,0,.28);color:#fff;border-radius:8px;padding:8px 6px;font-size:14px}
  .note{font-size:11px;color:#234;margin:0 0 10px}
</style><div class="head">PPM Assistant (bot)</div><p class="note">Fake Telegram (tests/helpers/fake-telegram-bot-api.ts): the HTML and buttons PPM sent.</p>
<div class="bubble">${m.html ?? escapeHtml(m.text)}</div>${(m.reply_markup?.inline_keyboard ?? []).flat().map((b) => `<span class="btn">${escapeHtml(b.text)}</span>`).join("")}`;

/** Scrolls the stream so the card is in view, then photographs the page. */
async function cardShot(pg, card, name) {
  await card.evaluate((el) => {
    let box = el.parentElement;
    while (box && !/(auto|scroll)/.test(getComputedStyle(box).overflowY)) box = box.parentElement;
    if (box) box.scrollTop += el.getBoundingClientRect().top - box.getBoundingClientRect().top - 80;
  });
  await pg.waitForTimeout(300);
  await pg.screenshot({ path: join(shotsDir, `${name}.png`) });
}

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
  await fx.post("/api/projects", { name: "alpha", path: projectDir });
  await until("bridge running", async () => (await fx.tg("bridge")).running, 30000);
  const main = (await fx.post("/api/project/__assistant__/chat/sessions", { providerId: "claude", title: "Assistant" })).data.id;
  await fx.post("/api/assistant/telegram/bind", { sessionId: main, chatId: String(OWNER) });
  const { data: { settings } } = await fx.api("/api/assistant/settings");
  await fx.api("/api/assistant/settings", { method: "PUT", body: JSON.stringify({ ...settings, timezone: "UTC", digest: { enabled: false, time: "08:00" } }) });
  await fx.api("/api/org/settings", { method: "PUT", body: JSON.stringify({ enabled: true }) });

  const modulePath = process.env.PPM_PLAYWRIGHT_MODULE;
  const pw = modulePath ? await import(pathToFileURL(modulePath).href) : await import("playwright");
  browser = await pw.chromium.launch({
    headless: true, args: ["--disable-dev-shm-usage"],
    ...(process.env.PPM_PLAYWRIGHT_EXECUTABLE ? { executablePath: process.env.PPM_PLAYWRIGHT_EXECUTABLE } : {}),
    ...(process.env.PPM_PLAYWRIGHT_CHANNEL ? { channel: process.env.PPM_PLAYWRIGHT_CHANNEL } : {}),
  });
  const desk = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: "block" });
  await desk.addInitScript(onboardingDone);
  const page = await desk.newPage();
  const pageErrors = [];
  page.on("pageerror", (e) => pageErrors.push(`${e}\n${e.stack ?? ""}`));
  const tg = phone(fakeInfo.control);
  const k = loopKit({ web, fx, tg, page, shotsDir, owner: OWNER, record: () => {} });

  const manager = (await fx.post("/api/project/alpha/chat/sessions", { providerId: "claude", title: "QL Alpha" })).data.id;
  await k.managerTurn("alpha", manager, "seed", [], "Keep the plan", "default");
  await k.idle(manager);
  await fx.api("/api/assistant/managers/alpha", { method: "PUT", body: JSON.stringify({ sessionId: manager }) });
  await fx.api("/api/assistant/managers/alpha", { method: "PATCH", body: JSON.stringify({ telegramDetail: "full" }) });

  /** A note's head: the kind label on one line, the project as a chip, and the title whole on its own line. */
  async function assertNoteHead(note, title, where) {
    const head = await note.evaluate((el) => {
      const label = el.querySelector("[data-note-head] > span.font-medium");
      const line = parseFloat(getComputedStyle(label).lineHeight) || 16;
      const titleEl = el.querySelector("[data-note-title]");
      return {
        labelLines: Math.round(label.getBoundingClientRect().height / line),
        project: el.querySelector("[data-note-project]")?.textContent ?? null,
        title: titleEl?.textContent ?? "",
        cut: titleEl ? titleEl.scrollWidth > titleEl.clientWidth + 1 : true,
      };
    });
    assert.equal(head.labelLines, 1, `${where}: the label stays on one line`);
    assert.equal(head.project, "alpha", `${where}: the project is a chip`);
    assert.equal(head.title, title, `${where}: the title is whole`);
    assert.equal(head.cut, false, `${where}: the title is not cut`);
  }

  /** The waiting rules card whose change holds `line`. */
  const ruleCard = (line) => until(`a rules card with "${line}"`, async () =>
    (await k.cards()).find((c) => c.kind === "rules_change" && (c.payload.changes ?? []).some((x) => x.line.includes(line))), 30000);

  // ---- Settings: "AI rule changes wait for my approval", on by default ----
  await page.goto(`${web}/?openSettings=assistant:managers`);
  const approval = page.locator('[data-testid="assistant-rules-approval"]');
  await approval.waitFor({ timeout: 30000 });
  const toggle = approval.getByRole("switch");
  assert.equal(await toggle.getAttribute("aria-checked"), "true", "on by default");
  await approval.scrollIntoViewIfNeeded();
  const deskEdit = page.getByRole("button", { name: "Edit template" });
  assert.equal(Math.round((await deskEdit.boundingBox()).height), 28, "Edit template is a 28px text button on a desktop");
  await page.screenshot({ path: join(shotsDir, "desktop-1440-settings-rules-approval.png") });
  ok("Settings → PPM Assistant → Manager chats has the switch, on by default");

  // ---- The manager makes an agent: made at once with no card, its first rules wait ----
  await k.managerTurn("alpha", manager, "make-agent", [{
    session: "create_session",
    args: { title: "Mail", task: "Go through the inbox and sort it.", role: { title: "Mail manager", icon: "send", rules: "- Never send a mail without asking.\n- Answer in English." } },
  }], "Make a mail agent", "default");
  const [made] = await k.answered("make-agent", 1, 60000);
  assert.equal(made.isError, false, made.text);
  const agent = k.parse(made);
  assert.equal(agent.agent?.title, "Mail manager", made.text);
  await k.idle(manager, 60000);
  const created = await k.cardOf("rules_note", 'created the agent "Mail manager"');
  assert.equal(created.status, "info", "a note asks nothing");
  assert.equal(created.payload.teamChange.agentSessionId, agent.sessionId);
  assert.match(created.body, /first rules wait for your approval/);
  const firstRules = await ruleCard("Never send a mail without asking");
  assert.equal(firstRules.payload.rulesReason, "approval_required");
  assert.deepEqual(firstRules.payload.changes.map((c) => c.line), ["- Never send a mail without asking.", "- Answer in English."]);
  ok("an agent made by the manager is made at once; its first rules wait on their own card");

  // ---- The manager proposes a rule: it waits, nothing is in force ----
  await k.managerTurn("alpha", manager, "own-rules", [{
    session: "org_rules_propose", args: { scope: "self", text: "- Never push to main.\n", reason: "Main is shared with the team." },
  }], "Tighten your own rules", "default");
  const [proposed] = await k.answered("own-rules", 1, 60000);
  assert.equal(proposed.isError, false, proposed.text);
  assert.deepEqual([k.parse(proposed).applied, k.parse(proposed).reason], [false, "approval_required"], proposed.text);
  await k.idle(manager, 60000);
  const waitingRule = await ruleCard("Never push to main");
  assert.equal(waitingRule.payload.rulesReason, "approval_required");
  assert.match(waitingRule.body, /Every rule change an AI makes waits for you/);
  ok("a rule the manager proposes waits for the user on a card, with its reason");

  // ---- Desktop: the waiting card and the note in the Assistant's stream ----
  await page.goto(`${web}/project/alpha/assistant`);
  const body = k.body();
  const team = body.locator("[data-assistant-card=\"rules_note\"][data-team-note]").last();
  await team.waitFor({ timeout: 30000 });
  const teamText = await team.innerText();
  for (const want of [/Team changed/, /created the agent "Mail manager"/, /Title:\s*Mail manager/, /Reports to:/, /archive the agent on the chart/]) assert.match(teamText, want);
  assert.equal(await team.locator('[data-testid="team-note-open-chat"]').count(), 1, "Open chat");
  await assertNoteHead(team, created.title, "1440");
  await cardShot(page, team, "desktop-1440-notice-team-changed");
  // The same note in a narrower desktop window.
  await page.setViewportSize({ width: 800, height: 900 });
  await page.waitForTimeout(400);
  await assertNoteHead(team, created.title, "800");
  await cardShot(page, team, "desktop-800-notice-team-changed");
  await page.setViewportSize({ width: 1440, height: 900 });
  const waiting = body.locator("[data-assistant-card=\"rules_change\"]", { hasText: "Never push to main" }).last();
  await waiting.waitFor({ timeout: 30000 });
  const added = waiting.locator('[data-diff-op="add"]').first();
  assert.equal(await added.locator("span[aria-hidden]").innerText(), "+", "the mark sits in its own gutter");
  assert.match(await added.innerText(), /- Never push to main\./, "the rule's own dash stays part of its text");
  await cardShot(page, waiting, "desktop-1440-rule-change-waiting");
  ok("desktop: the Team changed note and the waiting rule change show in the Assistant's stream");

  // ---- Phone ----
  const phoneCtx = await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, serviceWorkers: "block" });
  await phoneCtx.addInitScript(onboardingDone);
  const mob = await phoneCtx.newPage();
  mob.on("pageerror", (e) => pageErrors.push(`${e}\n${e.stack ?? ""}`));
  const mk = loopKit({ web, fx, tg, page: mob, shotsDir, owner: OWNER, record: () => {} });
  await mob.goto(`${web}/project/alpha/assistant`);
  const mteam = mk.body().locator("[data-assistant-card=\"rules_note\"][data-team-note]").last();
  await mteam.waitFor({ timeout: 30000 });
  const open = mteam.locator('[data-testid="team-note-open-chat"]');
  assert.equal(Math.round((await open.boundingBox()).height), 26, "Open chat is a 26px text button on a phone");
  await assertNoteHead(mteam, created.title, "390");
  await cardShot(mob, mteam, "phone-390-notice-team-changed");
  const mwaiting = mk.body().locator("[data-assistant-card=\"rules_change\"]", { hasText: "Never push to main" }).last();
  await mwaiting.waitFor({ timeout: 30000 });
  await cardShot(mob, mwaiting, "phone-390-rule-change-waiting");
  await mob.goto(`${web}/?openSettings=assistant:managers`);
  const mapproval = mob.locator('[data-testid="assistant-rules-approval"]');
  await mapproval.waitFor({ timeout: 30000 });
  for (const name of ["Edit template", "Edit the alpha rules"]) {
    const btn = mob.getByRole("button", { name, exact: true });
    assert.equal(Math.round((await btn.boundingBox()).height), 26, `${name} is a 26px text button on a phone`);
  }
  await mapproval.scrollIntoViewIfNeeded();
  await mob.screenshot({ path: join(shotsDir, "phone-390-settings-rules-approval.png") });
  ok("phone: the note, the waiting change and the Settings switch");

  // ---- Turned off: the change is in force at once, a note after ----
  await page.goto(`${web}/?openSettings=assistant:managers`);
  await approval.waitFor({ timeout: 30000 });
  await toggle.click();
  await until("setting saved off", async () => (await fx.api("/api/assistant/settings")).data.settings.rule_changes_need_approval === false, 15000);
  assert.equal(await toggle.getAttribute("aria-checked"), "false");
  await page.screenshot({ path: join(shotsDir, "desktop-1440-settings-rules-approval-off.png") });
  await k.managerTurn("alpha", manager, "own-rules-off", [{
    session: "org_rules_propose", args: { scope: "self", text: "- Never force push.\n", reason: "History is shared." },
  }], "Add one more rule", "default");
  const [applied] = await k.answered("own-rules-off", 1, 60000);
  assert.equal(applied.isError, false, applied.text);
  assert.equal(k.parse(applied).applied, true, applied.text);
  await k.idle(manager, 60000);
  const rulesNote = await k.cardOf("rules_note", "added 1 line");
  assert.match(rulesNote.body, /restore an earlier version/);
  ok("turned off, a rule change is in force at once and leaves a Rules updated note");

  // ---- Telegram ----
  const sentTeam = await tg.waitFor(OWNER, "the Team changed note", (m) => m.text.includes("Team changed"), 30000);
  assert.ok(sentTeam.text.includes('created the agent "Mail manager"'));
  assert.ok(sentTeam.text.includes("Title: Mail manager"));
  const tgPage = await browser.newPage({ viewport: { width: 420, height: 400 } });
  await tgPage.setContent(telegramPage(sentTeam));
  await tgPage.screenshot({ path: join(shotsDir, "telegram-notice-team-changed.png"), fullPage: true });
  const sentWaiting = await tg.waitFor(OWNER, "the waiting rule change", (m) => m.text.includes("Rules change waiting") && m.text.includes("Never push to main"), 30000);
  await tgPage.setContent(telegramPage(sentWaiting));
  await tgPage.screenshot({ path: join(shotsDir, "telegram-rule-change-waiting.png"), fullPage: true });
  const sentRules = await tg.waitFor(OWNER, "the Rules updated note", (m) => m.text.includes("Rules updated") && m.text.includes("added 1 line"), 30000);
  await tgPage.setContent(telegramPage(sentRules));
  await tgPage.screenshot({ path: join(shotsDir, "telegram-notice-rules-updated.png"), fullPage: true });
  ok("Telegram: the note, the waiting change with its buttons, and the note after the switch is off");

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
  await writeFile(join(shotsDir, "notice-results.json"), JSON.stringify({ checks, failure }, null, 2));
  console.log(`${checks.length} checks passed${failure ? ", then a failure" : ""}; screenshots in ${shotsDir}; logs in ${logs}`);
  if (failure) process.exitCode = 1;
  process.exit(process.exitCode ?? 0);
}
