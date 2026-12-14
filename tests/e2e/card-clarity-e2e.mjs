// Card clarity (ppm/280) end to end, against a scratch ppm-rs server, a real Claude CLI driven by the scripted fake
// Anthropic API (a `VAULTTOOL:` line in a message the manager reads is one call to that ppm-sessions tool) and a fake
// Telegram Bot API:
//   1. a decision card whose OK does not say what it does is refused back to the manager;
//   2. an urgent card with two choices reaches Telegram with what each does, whole, and the one that cannot be undone
//      marked; the same in PPM's card list;
//   3. a Telegram reply that only picks a button ("patch 1.5") gets the card back under it with its buttons and
//      "Send my words instead", and the words do not reach the manager;
//   4. `report_update` rewrites the card: the Telegram copy is edited with fresh buttons, one short line goes under it,
//      and a press on the old buttons does nothing;
//   5. a third urgent card within ten minutes is refused, naming the card to update;
//   6. the irreversible button asks again on Telegram (Cancel keeps the card), and Yes answers it.
//
//   PPM_RS_BINARY=<ppm-server> CLAUDE_CLI=<claude> PORT=<free odd port> node tests/e2e/card-clarity-e2e.mjs <out dir>
//
// With PPM_RS_WEB=<dist/web> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> it also takes screenshots
// into the out dir before step 6: the card in PPM (desktop 1440 and phone 390, the manager chat's card and the
// Assistant's decision set, each with its second press open) and the Telegram messages it captured, drawn as a chat.
//
// Run it under `env -i` (only what the server needs reaches it); the scratch home is the out dir. Needs Node 22.5+ and
// bun on PATH (the fakes run in it).
import assert from "node:assert/strict";
import { spawn, execFileSync } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, symlinkSync, writeFileSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const repo = resolve(dirname(fileURLToPath(import.meta.url)), "../..");

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin"), alpha = join(out, "alpha");
for (const d of [home, rsHome, bin, alpha]) mkdirSync(d, { recursive: true });
writeFileSync(join(alpha, "README.md"), "# Alpha\n");
const git = (...args) => execFileSync("git", ["-c", "user.email=e2e@example.invalid", "-c", "user.name=e2e", ...args], { cwd: alpha, stdio: "pipe" });
git("init", "-q");
git("add", ".");
git("commit", "-q", "-m", "init");
copyFileSync(need("PPM_RS_BINARY"), join(bin, "ppm-server"));
chmodSync(join(bin, "ppm-server"), 0o755);
const shots = !!(process.env.PPM_RS_WEB && process.env.PLAYWRIGHT_MODULE && process.env.CHROME);
if (shots) symlinkSync(process.env.PPM_RS_WEB, join(bin, "web"));

const children = [];
const stop = () => { for (const c of children) { try { process.kill(c.pid, "SIGTERM"); } catch { /* gone */ } } };
process.on("exit", stop);

/** A child that prints one line of URLs once it listens. */
async function fixture(script, extraEnv = {}) {
  const child = spawn("bun", ["-e", script], { stdio: ["ignore", "pipe", "inherit"], env: { ...process.env, ...extraEnv } });
  children.push(child);
  return new Promise((ok, no) => {
    let buf = "";
    child.stdout.on("data", (d) => { buf += d; if (buf.includes("\n")) ok(buf.trim().split("\n")[0].split(" ")); });
    child.on("exit", () => no(Error("fixture exited")));
  });
}
mkdirSync(join(out, "api-bodies"), { recursive: true });
const [apiUrl, sideUrl] = await fixture(`
  const {startBashScriptApi}=await import(${JSON.stringify(join(repo, "tests/e2e/fixtures/bash-script-anthropic-api.ts"))});
  const a=startBashScriptApi();
  const side=Bun.serve({hostname:"127.0.0.1",port:0,fetch:()=>Response.json(a.requests.map((r)=>({prompt:r.prompt??null,newText:r.newText??"",results:r.results,call:r.answeredWith??null})))});
  console.log(a.url+" "+side.url.href);`, { BASH_SCRIPT_API_DUMP: join(out, "api-bodies") });
const [tgPort] = await fixture(`
  const {peer}=await import(${JSON.stringify(join(repo, "tests/e2e/fixtures/telegram-bridge-peer.ts"))});
  console.log(String(peer().port));`);
const tgApi = "http://127.0.0.1:" + tgPort;

const requests = async () => (await fetch(sideUrl)).json();
const resultOf = async (tool, since) => {
  const all = await requests();
  const at = all.findIndex((r, i) => i >= since && r.call?.name === "mcp__ppm-sessions__" + tool);
  return at < 0 ? null : all.slice(at + 1).flatMap((r) => r.results).at(-1) ?? null;
};

const env = {
  HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8",
  PATH: [dirname(process.execPath), "/usr/bin", "/bin"].join(":"),
  PPM_RS_CLAUDE_CLI: need("CLAUDE_CLI"),
  ANTHROPIC_BASE_URL: apiUrl, ANTHROPIC_API_KEY: "fixture-only-key", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
  PPM_TELEGRAM_API_BASE: tgApi,
  RUST_BACKTRACE: "1",
};
const server = spawn(join(bin, "ppm-server"), [], { cwd: out, env, stdio: ["ignore", "inherit", "inherit"] });
children.push(server);
let serverExit = null;
server.on("exit", (code, signal) => { serverExit = { code, signal }; });
const base = "http://127.0.0.1:" + port;
for (let i = 0; ; i++) {
  if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
  if (i > 300) assert.fail("server did not start");
  await new Promise((r) => setTimeout(r, 100));
}
const token = new DatabaseSync(join(rsHome, "ppm-rs.db"), { readOnly: true }).prepare("SELECT token FROM auth").get().token;
const call = async (method, path, body) => {
  const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
  const text = await r.text();
  let json = null;
  try { json = JSON.parse(text); } catch { /* not JSON */ }
  return [r.status, json, text];
};
const waitFor = async (what, fn, ms = 60000) => {
  for (const until = Date.now() + ms; Date.now() < until;) {
    const v = await fn();
    if (v) return v;
    await new Promise((r) => setTimeout(r, 250));
  }
  assert.fail("timed out: " + what);
};

// Telegram: the fake's calls, a message or a button press from chat 7.
const owner = { id: 7, first_name: "Ann", username: "ann" }, chat = { id: 7, type: "private" };
const tgCalls = async () => (await (await fetch(tgApi + "/__requests")).json()).filter((r) => r.method !== "getUpdates");
const tgPush = async (message) => (await fetch(tgApi + "/__push", { method: "POST", body: JSON.stringify({ chat, from: owner, ...message }) })).json();
const tgPress = async (data, messageId) => (await fetch(tgApi + "/__push_callback", { method: "POST", body: JSON.stringify({ from: owner, data, message: { message_id: messageId, chat } }) })).json();
const tgWait = (what, from, pred, ms = 30000) => waitFor("telegram " + what, async () => (await tgCalls()).slice(from).find(pred), ms);
const buttons = (c) => (c.body.reply_markup?.inline_keyboard ?? []).flat();
const buttonData = (c, text) => buttons(c).find((b) => b.text === text)?.callback_data ?? assert.fail(`no button “${text}” in ${JSON.stringify(buttons(c))}`);

/** Telegram's HTML as the app draws it: a bubble per message, its buttons under it, a reply quoting what it answers. */
function telegramPage(messages) {
  const esc = (t) => String(t).replace(/&/g, "&amp;").replace(/</g, "&lt;");
  const bubble = (m) => `<div class="msg ${m.mine ? "mine" : ""}">${m.quote ? `<div class="quote">${esc(m.quote)}</div>` : ""}<div class="text">${m.mine ? esc(m.html) : m.html.replace(/\n/g, "<br>")}</div>${(m.buttons ?? []).map((row) => `<div class="row">${row.map((b) => `<span class="btn">${esc(b.text)}</span>`).join("")}</div>`).join("")}</div>`;
  return `<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width"><style>
    body{margin:0;background:#8fb1d2;font:15px/1.35 -apple-system,system-ui,sans-serif;padding:12px}
    .msg{background:#fff;border-radius:12px;padding:8px 10px;margin:8px 0;max-width:min(560px,92%);box-shadow:0 1px 1px #0002}
    .mine{background:#e1ffc7;margin-left:auto}.quote{border-left:3px solid #3a8bd1;padding-left:6px;color:#3a8bd1;font-size:13px;margin-bottom:4px}
    .row{display:flex;gap:4px;margin-top:4px}.btn{flex:1;text-align:center;background:#5a8fbf22;color:#2b6ca3;border-radius:8px;padding:7px 4px;font-size:14px}
    pre,code{white-space:pre-wrap}blockquote{margin:4px 0;border-left:3px solid #ccc;padding-left:6px}</style>${messages.map(bubble).join("")}`;
}

/** The screenshots: the card in PPM (desktop and phone) and on Telegram. */
async function screenshots({ cardId, sent, offered, manager }) {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE);
  const browser = await chromium.launch({ executablePath: process.env.CHROME, headless: true });
  const seed = (ctx) => ctx.addInitScript((t) => {
    try {
      if (window.top !== window) return;
      localStorage.setItem("ppm-auth-token", t);
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
    } catch { /* opaque origin */ }
  }, token);
  try {
    for (const [name, viewport, mobile] of [["desktop", { width: 1440, height: 1000 }, false], ["phone", { width: 390, height: 844 }, true]]) {
      const ctx = await browser.newContext({ serviceWorkers: "block", viewport, isMobile: mobile, hasTouch: mobile, deviceScaleFactor: mobile ? 3 : 1 });
      await seed(ctx);
      const pg = await ctx.newPage();
      // The card where PPM shows decisions, the set of decisions: in the manager chat (above its composer) and in the
      // Assistant. The tile that cannot be undone warns; Send asks again with what it does, and is not answered here.
      for (const [where, url] of [["manager", `${base}/project/alpha/chat/claude/${manager}`], ["assistant", `${base}/project/alpha/assistant`]]) {
        await pg.goto(url);
        const set = pg.locator(`[data-decision-card="${cardId}"]:visible`).first();
        // A phone folds "Waiting on you" into one bar above the composer: open it, as the user would.
        const folded = pg.getByText(/decisions? waiting/).first();
        if (mobile && !(await set.isVisible().catch(() => false)) && await folded.waitFor({ timeout: 15000 }).then(() => true, () => false)) await folded.tap();
        await set.waitFor({ timeout: 45000 }).catch(async (e) => {
          await pg.screenshot({ path: join(out, `card-clarity-${name}-${where}-missing.png`) });
          throw e;
        });
        await set.scrollIntoViewIfNeeded();
        const warn = set.locator("[data-irreversible]").first();
        assert.ok(await warn.isVisible(), "the irreversible tile warns");
        await pg.screenshot({ path: join(out, `card-clarity-${name}-${where}-set.png`) });
        const tile = set.getByText("Restore 1.4", { exact: true }).first();
        if (mobile) await tile.tap(); else await tile.click();
        const send = pg.getByRole("button", { name: /^Send this/ }).first();
        if (mobile) await send.tap(); else await send.click();
        const ask = pg.locator("[data-decision-confirm]:visible").first();
        await ask.waitFor({ timeout: 15000 });
        await ask.scrollIntoViewIfNeeded();
        assert.match(await ask.textContent(), /This cannot be undone\. “Restore 1\.4”/);
        const yes = await ask.getByRole("button", { name: "Yes, do it" }).boundingBox();
        console.log(`${name} ${where}: "Yes, do it" is ${yes?.height}px tall`);
        await pg.screenshot({ path: join(out, `card-clarity-${name}-${where}-confirm.png`) });
        const cancel = ask.getByRole("button", { name: "Cancel" });
        if (mobile) await cancel.tap(); else await cancel.click();
        await ask.waitFor({ state: "hidden", timeout: 10000 });
        const now = ((await call("GET", "/api/assistant/cards"))[1]?.data?.cards ?? []).find((c) => c.id === cardId);
        assert.equal(now.status, "open", "asking again answered nothing");
      }
      await ctx.close();
    }
  } finally {
    await browser.close();
  }
}

/** The Telegram side of the screenshots, once the confirm message has been sent too. */
async function telegramShots({ sent, offered }) {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE);
  const browser = await chromium.launch({ executablePath: process.env.CHROME, headless: true });
  try {
    const tg = await browser.newContext({ viewport: { width: 390, height: 844 }, deviceScaleFactor: 3 });
    const page = await tg.newPage();
    const asked = (await tgCalls()).filter((c) => c.method === "sendMessage" && c.body.text.includes("This cannot be undone.")).at(-1);
    const edits = (await tgCalls()).filter((c) => c.method === "editMessageText" && c.body.message_id === sent.message_id);
    const updatedLine = (await tgCalls()).filter((c) => c.method === "sendMessage" && /Card \w+ updated/.test(c.body.text)).at(-1);
    const msgs = [
      { html: sent.body.text, buttons: sent.body.reply_markup?.inline_keyboard },
      { mine: true, html: "patch 1.5", quote: "Site down: which way?" },
      { html: offered.body.text, buttons: offered.body.reply_markup?.inline_keyboard, quote: "patch 1.5" },
    ];
    await page.setContent(telegramPage(msgs));
    await page.screenshot({ path: join(out, "card-clarity-telegram-card-and-reply.png"), fullPage: true });
    const after = [
      { html: edits.at(-1)?.body.text ?? "", buttons: edits.at(-1)?.body.reply_markup?.inline_keyboard },
      ...(updatedLine ? [{ html: updatedLine.body.text, quote: "Site down: which way?" }] : []),
      ...(asked ? [{ html: asked.body.text, buttons: asked.body.reply_markup?.inline_keyboard }] : []),
    ];
    await page.setContent(telegramPage(after));
    await page.screenshot({ path: join(out, "card-clarity-telegram-updated-and-confirm.png"), fullPage: true });
  } finally {
    await browser.close();
  }
}

try {
  assert.equal((await call("POST", "/api/projects", { path: alpha, name: "alpha" }))[0], 201);
  for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) {
    await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
  }
  // The Haiku check needs a real Claude account; here it is off, and its decisions are unit-tested in Rust.
  assert.ok((await call("PUT", "/api/assistant/settings", { card_button_ai: false }))[0] < 300, "button check off");
  assert.equal((await call("GET", "/api/assistant/settings"))[1]?.data?.settings?.card_button_ai, false, "the setting reads back");

  // Telegram connected (chat 7) before any card, so every card goes there.
  assert.equal((await call("PUT", "/api/settings/clawbot/telegram", { bot_token: "123456789:" + "A".repeat(35) }))[0], 200);
  assert.equal((await call("PUT", "/api/settings/clawbot", { enabled: true, debounce_ms: 50, quiet_while_in_ppm: false }))[0], 200);
  await waitFor("bridge running", async () => (await call("GET", "/api/assistant/telegram"))[1]?.data?.running === true);
  const [, connect] = await call("POST", "/api/settings/clawbot/telegram/connect");
  const link = /start=([A-Za-z0-9_-]+)/.exec(connect.data.url)[1];
  const before = (await tgCalls()).length;
  await tgPush({ text: `/start ${link}` });
  await tgWait("connected", before, (c) => c.method === "sendMessage" && c.body.text.includes("Connected"));

  const [, created] = await call("POST", "/api/project/alpha/chat/sessions", { providerId: "claude", title: "Alpha lead" });
  const manager = created.data.id;
  assert.ok((await call("PUT", "/api/assistant/managers/alpha", { sessionId: manager }))[0] < 300, "manager assigned");
  {
    const db = new DatabaseSync(join(rsHome, "ppm-rs.db"));
    db.prepare("UPDATE manager_chats SET telegram_detail='full' WHERE session_id=?").run(manager);
    db.close();
  }

  const managerTurn = (script) => new Promise((ok, no) => {
    const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/project/alpha/chat/${manager}?providerId=claude&token=${encodeURIComponent(token)}`);
    const timer = setTimeout(() => { ws.close(); no(Error("the manager chat did not take the message")); }, 30000);
    let sent = false;
    ws.onmessage = (e) => {
      const f = JSON.parse(String(e.data));
      if (!sent && f.type === "session_state") {
        sent = true;
        ws.send(JSON.stringify({ type: "message", clientMessageId: "e2e-" + Date.now(), content: script, permissionMode: "bypassPermissions" }));
      } else if (sent && (f.type === "message_accepted" || f.type === "turn_started")) {
        clearTimeout(timer); ws.close(); ok();
      }
    };
    ws.onerror = () => { clearTimeout(timer); no(Error("socket")); };
  });
  const phase = () => new Promise((ok, no) => {
    const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/project/alpha/chat/${manager}?providerId=claude&token=${encodeURIComponent(token)}&viewer=0`);
    ws.onmessage = (e) => { const f = JSON.parse(String(e.data)); if (f.type === "session_state") { ok(f.phase); ws.close(); } };
    ws.onerror = () => no(Error("socket"));
  });
  const tool = (name, input) => `VAULTTOOL: ${JSON.stringify({ name, input })}`;
  /** One tool call by the manager; its MCP result. */
  async function managerCalls(name, input) {
    await waitFor("manager idle", async () => (await phase()) === "idle", 90000);
    const since = (await requests()).length;
    await managerTurn(tool(name, input));
    const r = await waitFor(name + " result", () => resultOf(name, since), 90000);
    await waitFor("manager idle after " + name, async () => (await phase()) === "idle", 90000);
    return r;
  }
  const cards = async () => (await call("GET", "/api/assistant/cards"))[1]?.data?.cards ?? [];

  // 1. An OK that does not say what it does is refused.
  const refused = await managerCalls("report_to_assistant", { kind: "needs_decision", title: "Merge #12?" });
  assert.equal(refused.isError, true, refused.text);
  assert.match(refused.text, /needs `does`/);
  console.log("PASS 1 an OK without does is refused back to the manager");

  // 2. Two choices, one that cannot be undone: whole on Telegram and in PPM.
  const BACK = "Puts release 1.4 back now; the site is down about 30 minutes.";
  const WAIT = "Keeps 1.5 up; a patch by 20:00 tonight.";
  const sentBefore = (await tgCalls()).length;
  const filed = await managerCalls("report_to_assistant", {
    kind: "urgent", title: "Site down: which way?", body: "Checkout fails for 4% of users since 18:40.",
    options: [{ id: "back", label: "Restore 1.4", does: BACK, irreversible: true }, { id: "wait", label: "Patch 1.5", does: WAIT }],
  });
  assert.equal(filed.isError, false, filed.text);
  const cardId = JSON.parse(filed.text).cardId;
  const sent = await tgWait("the card", sentBefore, (c) => c.method === "sendMessage" && c.body.text.includes("Site down: which way?"));
  assert.ok(sent.body.text.includes(BACK) && sent.body.text.includes(WAIT), "what each button does, whole");
  assert.ok(sent.body.text.includes("cannot be undone"), "the warning");
  assert.deepEqual(buttons(sent).map((b) => b.text).slice(0, 2), ["⚠️ 1. Restore 1.4", "2. Patch 1.5"]);
  const card = (await cards()).find((c) => c.id === cardId);
  assert.deepEqual(card.payload.options.map((o) => [o.description, o.irreversible ?? false]), [[BACK, true], [WAIT, false]]);
  assert.equal(card.okOffered, true);
  console.log("PASS 2 each button's does reaches Telegram and PPM whole, the irreversible one marked");

  // 3. A reply that only picks a button: the card comes back under it; the words stay with the user.
  const managerSawBefore = (await requests()).length;
  const replyBefore = (await tgCalls()).length;
  const reply = await tgPush({ text: "patch 1.5", reply_to_message: { message_id: sent.message_id, chat } });
  const offered = await tgWait("the card offered again", replyBefore, (c) => c.method === "sendMessage" && c.body.text.includes("Did you mean to press “Patch 1.5”?"));
  assert.equal(offered.body.reply_parameters?.message_id ?? offered.body.reply_to_message_id, reply.message_id, "under the user's own message");
  assert.ok(buttons(offered).some((b) => b.text === "Send my words instead"));
  assert.ok(buttons(offered).some((b) => b.text === "2. Patch 1.5"));
  await new Promise((r) => setTimeout(r, 2000));
  assert.ok(!(await requests()).slice(managerSawBefore).some((r) => (r.prompt ?? "").includes("patch 1.5") || r.newText.includes("patch 1.5")), "the words did not reach the manager");
  assert.equal((await cards()).find((c) => c.id === cardId).status, "open");
  console.log("PASS 3 a reply that only picks a button gets the card back with its buttons, words not sent");

  // 4. report_update: edited in place, one short line, the old buttons spent.
  const oldPatch = buttonData(sent, "2. Patch 1.5");
  const updBefore = (await tgCalls()).length;
  const NEW_WAIT = "Keeps 1.5 up; the patch is ready, deployed at 19:30.";
  const upd = await managerCalls("report_update", {
    card: cardId.slice(0, 8), reason: "19:10: patch ready",
    options: [{ id: "back", label: "Restore 1.4", does: BACK, irreversible: true }, { id: "wait", label: "Deploy the patch", does: NEW_WAIT }],
  });
  assert.equal(upd.isError, false, upd.text);
  assert.equal(JSON.parse(upd.text).rev, 1);
  const edited = await tgWait("the card edited", updBefore, (c) => c.method === "editMessageText" && c.body.message_id === sent.message_id && c.body.text.includes(NEW_WAIT));
  assert.ok(buttons(edited).some((b) => b.text === "2. Deploy the patch"), "fresh buttons for the new version");
  await tgWait("the updated line", updBefore, (c) => c.method === "sendMessage" && c.body.text.includes(`Card ${cardId.slice(0, 8)} updated`) && c.body.text.includes("19:10: patch ready"));
  const updated = (await cards()).find((c) => c.id === cardId);
  assert.equal(updated.payload.rev, 1);
  assert.equal(updated.payload.updateNote, "19:10: patch ready");
  const staleBefore = (await tgCalls()).length;
  await tgPress(oldPatch, sent.message_id);
  const toast = await tgWait("the old button's answer", staleBefore, (c) => c.method === "answerCallbackQuery");
  assert.match(toast.body.text ?? "", /no longer valid/);
  assert.equal((await cards()).find((c) => c.id === cardId).status, "open", "an old button answers nothing");
  // A press drawn for the old version is refused by the server too.
  const [stale] = await call("POST", `/api/assistant/cards/${cardId}/choose`, { optionId: "wait", rev: 0, deviceId: "dev-e2e" });
  assert.equal(stale, 409);
  console.log("PASS 4 report_update edits the card in place, says so once, and the old buttons are spent");

  // 5. A third urgent card within ten minutes is refused, naming the card to update.
  const second = await managerCalls("report_to_assistant", { kind: "urgent", title: "Payments slow", does: "Restarts the payments worker now; a minute of failed payments." });
  assert.equal(second.isError, false, second.text);
  const third = await managerCalls("report_to_assistant", { kind: "urgent", title: "REMINDER: site down", does: "Tells you again." });
  assert.equal(third.isError, true, third.text);
  assert.match(third.text, /2 urgent cards in the last 10 minutes/);
  assert.match(third.text, /report_update/);
  console.log("PASS 5 a third urgent card in ten minutes is refused, pointing at the card to update");

  if (shots) await screenshots({ cardId, sent, offered, manager });

  // 6. The irreversible button asks again: Cancel keeps the card, Yes answers it.
  const fresh = (await tgCalls()).filter((c) => c.method === "editMessageText" && c.body.message_id === sent.message_id).at(-1);
  const back = buttonData(fresh, "⚠️ 1. Restore 1.4");
  let at = (await tgCalls()).length;
  await tgPress(back, sent.message_id);
  const ask = await tgWait("the confirm message", at, (c) => c.method === "sendMessage" && c.body.text.includes("This cannot be undone."));
  assert.ok(ask.body.text.includes("Restore 1.4") && ask.body.text.includes(BACK), ask.body.text);
  assert.equal((await cards()).find((c) => c.id === cardId).status, "open", "the first press did nothing");
  at = (await tgCalls()).length;
  await tgPress(buttonData(ask, "Cancel"), ask.message_id);
  await tgWait("cancelled", at, (c) => c.method === "answerCallbackQuery" && /Cancelled/.test(c.body.text ?? ""));
  assert.equal((await cards()).find((c) => c.id === cardId).status, "open", "Cancel keeps the card waiting");
  at = (await tgCalls()).length;
  await tgPress(back, sent.message_id);
  const again = await tgWait("asked again", at, (c) => c.method === "sendMessage" && c.body.text.includes("This cannot be undone."));
  await tgPress(buttonData(again, "Yes, do it"), again.message_id);
  const answered = await waitFor("card answered", async () => (await cards()).find((c) => c.id === cardId && c.status === "answered"));
  assert.equal(answered.answer.choice.id, "back");
  assert.equal(answered.answer.channel, "telegram");
  console.log("PASS 6 the irreversible button acts only after Yes; Cancel keeps the card");
  if (shots) await telegramShots({ sent, offered });

  assert.equal(serverExit, null, "the server is still running");
  console.log("ALL PASS");
} finally {
  stop();
}
