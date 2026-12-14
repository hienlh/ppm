// Paired TS (76b70b9d1) == Rust (ppm-server) contract for P4, the cards the user answered:
// 1. The main Assistant session hears, on its next turn, which cards the user answered themselves (a choice, an OK on a
//    draft, their own words, a card they dismissed): the "Cards the user answered" entry of its shared context.
// 2. `card_lookup` lists the latest answers, shows one card whole by its id or its first 8 characters, and refuses what
//    is not an id.
// 3. With Telegram linked to the Assistant session, a project that shows card titles only keeps its choice, draft and
//    words out of both the entry and `card_lookup`.
// 4. A press on a Telegram card says plainly which choice or OK it gave: the toast, the check mark beside the choice and
//    the end line under the card.
import assert from "node:assert/strict";
import { mkdirSync, readFileSync } from "node:fs";
import { assertNoCard, runPaired, toolText } from "./p8-assistant-tools-lib.mjs";

const H = process.env.HOME;
const FIXTURE = "http://127.0.0.1:8295";
const peers = JSON.parse(readFileSync("/scratch/peers.json", "utf8"));
const GOOD_TG_TOKEN = "123456789:" + "C".repeat(35);
const OWNER = { id: 78, first_name: "Sam", username: "sam" };
const PRIVATE_CHAT = { id: 78, type: "private" };
const ENTRY_START = "Cards the user answered since your last turn";
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const sessionCall = (name, input = {}) => `TOOL: ${JSON.stringify({ name: `mcp__ppm-sessions__${name}`, input })}`;

async function waitFor(fn, label, timeoutMs = 45_000) {
  const end = Date.now() + timeoutMs;
  let last;
  while (Date.now() < end) {
    last = await fn();
    if (last) return last;
    await sleep(50);
  }
  throw new Error(`timed out waiting for ${label} (last=${JSON.stringify(last)})`);
}

await runPaired("p15 assistant cards", async (kit) => {
  const { call, rec, turn, label, port, token } = kit;
  const tgBase = `http://127.0.0.1:${peers[label].telegram}`;
  const root = `${H}/cards-${label}`;
  mkdirSync(`${root}/site`, { recursive: true });
  mkdirSync(`${root}/beta`, { recursive: true });
  assert.equal((await call("POST", "/api/projects", { path: `${root}/site`, name: "site" }))[0], 201);
  assert.equal((await call("POST", "/api/projects", { path: `${root}/beta`, name: "beta" }))[0], 201);

  // One turn of a project's chat, typed by the user, to its end; the tool results it showed.
  const runChat = (project, id, content) => new Promise((resolve, reject) => {
    const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/project/${project}/chat/${id}?providerId=claude&token=${encodeURIComponent(token)}`);
    const timer = setTimeout(() => { ws.close(); reject(Error("chat run timed out")); }, 60_000);
    const results = [];
    let sent = false;
    ws.onmessage = (e) => {
      const f = JSON.parse(e.data);
      if (f.type === "session_state" && !sent) {
        sent = true;
        ws.send(JSON.stringify({ type: "message", content, permissionMode: "bypassPermissions", clientMessageId: crypto.randomUUID() }));
      }
      if (f.type === "approval_request") ws.send(JSON.stringify({ type: "approval_response", requestId: f.requestId, approved: true }));
      if (f.type === "tool_result") results.push(toolText(f.output));
      if (f.type === "done") { clearTimeout(timer); ws.close(); resolve(results); }
    };
  });

  // Each project's manager chat exists before its first run, so it starts with `report_to_assistant`.
  const managers = {};
  for (const project of ["site", "beta"]) {
    const [st, body] = await call("POST", `/api/assistant/managers/${project}/create`, { title: `Manager ${project}` });
    assert.equal(st, 201, JSON.stringify(body));
    managers[project] = body.data.sessionId;
  }
  assert.equal((await call("PATCH", "/api/assistant/managers/beta", { telegramDetail: "full" }))[0], 200);
  const me = await kit.chat();
  assert.equal((await call("PUT", "/api/assistant/main-session", { sessionId: me }))[0], 200);

  const ids = [];
  const idOf = (card) => { if (!ids.includes(card)) ids.push(card); return card; };
  // Every card id becomes its position in the story; the first 8 characters too.
  const tidy = (text) => {
    let out = String(text);
    ids.forEach((id, i) => { out = out.replaceAll(id, `<CARD${i + 1}>`).replaceAll(id.slice(0, 8), `<CARD${i + 1}:8>`); });
    return out
      // The user's clock, then the exact time: both move with the run.
      .replace(/\d\d:\d\d \d+ \w+ \([^)]*\) = \d{4}-\d\d-\d\dT[\d:.]+Z/g, "<TIME>")
      .replace(/\d{4}-\d\d-\d\dT[\d:.]+Z/g, "<ISO>")
      .replace(/(in PPM|on Telegram) · (\d+ \w+ )?\d\d:\d\d/g, "$1 · <WHEN>");
  };

  async function report(project, input) {
    const results = await runChat(project, managers[project], sessionCall("report_to_assistant", input));
    return idOf(JSON.parse(results[0]).cardId);
  }
  const cardOf = async (id) => {
    const [, b] = await call("GET", "/api/assistant/cards?limit=100");
    return b.data.cards.find((c) => c.id === id);
  };
  const sentPrompts = async () => (await (await fetch(`${FIXTURE}/requests`)).json()).requests.map((r) => r.prompt ?? "");
  // The "Cards the user answered" entry of the Assistant turn that follows, and what `card_lookup` answered in it.
  async function assistantTurn(input) {
    const before = (await sentPrompts()).length;
    const out = await turn(`tool card_lookup ${JSON.stringify(input)}`, undefined, undefined, { chatId: me });
    assertNoCard(out, "card_lookup asks nobody");
    const prompts = (await sentPrompts()).slice(before);
    const prompt = prompts.find((p) => p.includes(ENTRY_START)) ?? "";
    const start = prompt.indexOf(ENTRY_START);
    const entry = start < 0 ? null : tidy(prompt.slice(start, prompt.indexOf("</ppm-shared-context>", start)).trimEnd());
    return { entry, answer: tidy(out.results[0] ?? null) };
  }
  const parsed = (text) => { try { return JSON.parse(text); } catch { return text; } };

  // ---- 1. Four answers given in PPM, none of them on a phone ----
  const plan = await report("site", {
    kind: "needs_decision", title: "Which release plan?", body: "Two ways to ship NX-6398.",
    options: [{ id: "tonight", label: "Ship tonight", description: "Merge and release tonight" }, { id: "wait", label: "Wait for review", description: "Keep the branch open until review" }],
  });
  const post = await report("site", {
    kind: "needs_decision", title: "Post the summary?", body: "Summary of the sprint.", draft: { to: "Slack #dev", text: "Sprint done." },
  });
  const note = await report("site", { kind: "done", title: "Released 0.27", body: "Shipped." });
  // Rust asks what OK does on a card with no choices and no draft (`does`); the TS reference refuses that field.
  const ask = await report("site", { kind: "needs_decision", title: "Ask QA first?", body: "Before we ship.", ...(label === "rust" ? { does: "Ships after QA signs off" } : {}) });
  const draftSha = (await cardOf(post)).payload.draft.sha256;

  rec("answer: choice", (await call("POST", `/api/assistant/cards/${plan}/choose`, { optionId: "tonight" }))[0]);
  await sleep(20);
  rec("answer: ok on the draft", (await call("POST", `/api/assistant/cards/${post}/ok`, { draftSha256: draftSha }))[0]);
  await sleep(20);
  rec("answer: reply", (await call("POST", `/api/assistant/cards/${ask}/reply`, { text: "Hold on, ask QA first." }))[0]);
  await sleep(20);
  rec("answer: dismiss", (await call("POST", `/api/assistant/cards/${note}/dismiss`, {}))[0]);
  // The managers answer the words; what is told of that is part of the card by now.
  await sleep(2500);

  const first = await assistantTurn({});
  rec("entry after four answers", first.entry);
  rec("card_lookup: the latest answers", parsed(first.answer));
  // The entry is news once: the next turn carries none.
  rec("entry is told once", (await assistantTurn({ limit: 2 })).entry);

  const byPrefix = await assistantTurn({ card: plan.slice(0, 8).toUpperCase() });
  rec("card_lookup: one card by its first 8 characters", parsed(byPrefix.answer));
  rec("card_lookup: an OK on a draft", parsed((await assistantTurn({ card: post })).answer));
  rec("card_lookup: a reply", parsed((await assistantTurn({ card: ask })).answer));
  rec("card_lookup: a dismissed card", parsed((await assistantTurn({ card: note })).answer));
  for (const [name, input] of [
    ["limit out of range", { limit: 50 }],
    ["limit null", { limit: null }],
    ["too short", { card: "ad" }],
    ["not an id", { card: "DROP TABLE" }],
    ["not a string", { card: 5 }],
    ["no such card", { card: "ffff0000" }],
    ["several share the start", { card: plan.slice(0, 4) }],
  ]) {
    rec(`card_lookup: ${name}`, parsed((await assistantTurn(input)).answer));
  }

  // ---- 2. Telegram linked: a title-only project's details stay out, a full one shows ----
  assert.equal((await call("PUT", "/api/settings/clawbot/telegram", { bot_token: GOOD_TG_TOKEN }))[0], 200);
  assert.equal((await call("PUT", "/api/settings/clawbot", { enabled: true, debounce_ms: 50, quiet_while_in_ppm: false }))[0], 200);
  await waitFor(async () => (await call("GET", "/api/assistant/telegram"))[1]?.data?.running === true, `${label} bridge running`);
  const [connSt, connBody] = await call("POST", "/api/settings/clawbot/telegram/connect");
  assert.equal(connSt, 200);
  const linkToken = /start=([A-Za-z0-9_-]+)/.exec(connBody.data.url)[1];
  const tgOutgoing = async () => (await (await fetch(`${tgBase}/__requests`)).json()).filter((r) => r.method !== "getUpdates");
  await fetch(`${tgBase}/__push`, { method: "POST", body: JSON.stringify({ chat: PRIVATE_CHAT, from: OWNER, text: `/start ${linkToken}` }) });
  await waitFor(async () => (await tgOutgoing()).find((c) => c.method === "sendMessage" && String(c.body?.text || "").includes("Connected")), `${label} telegram connected`);

  const hiddenPlan = await report("site", {
    kind: "needs_decision", title: "Which hosting plan?", body: "Private details.",
    options: [{ id: "a", label: "Plan A", description: "Costs 5k" }, { id: "b", label: "Plan B", description: "Costs 3k" }],
  });
  const hiddenOk = await report("site", { kind: "needs_decision", title: "Send the invoice?", body: "Private.", draft: { to: "client@example.com", text: "Invoice." } });
  const hiddenSha = (await cardOf(hiddenOk)).payload.draft.sha256;
  rec("linked: choice on a title-only project", (await call("POST", `/api/assistant/cards/${hiddenPlan}/choose`, { optionId: "a" }))[0]);
  await sleep(20);
  rec("linked: ok on a title-only project", (await call("POST", `/api/assistant/cards/${hiddenOk}/ok`, { draftSha256: hiddenSha }))[0]);
  await sleep(1500);
  const linked = await assistantTurn({});
  rec("linked: entry hides a title-only project's details", linked.entry);
  rec("linked: card_lookup list hides them too", parsed(linked.answer));
  rec("linked: card_lookup of one card", parsed((await assistantTurn({ card: hiddenPlan })).answer));

  // ---- 3. A press on Telegram says which choice or OK it gave ----
  const pick = await report("beta", {
    kind: "needs_decision", title: "Pick a color", body: "For the logo.",
    options: [{ id: "red", label: "Red <hot>", description: "Warm" }, { id: "blue", label: "Blue", description: "Cool" }],
  });
  const sendOk = await report("beta", { kind: "needs_decision", title: "Send the note?", body: "Short.", draft: { to: "Slack #team", text: "Hello team." } });
  const findMessage = (title) => waitFor(async () => (await tgOutgoing()).find((c) => c.method === "sendMessage" && String(c.body?.text || "").includes(title)), `${label} telegram card ${title}`);
  const pickMsg = await findMessage("Pick a color");
  const okMsg = await findMessage("Send the note?");
  const buttons = (m) => m.body.reply_markup?.inline_keyboard?.flat() ?? [];
  const blue = buttons(pickMsg).find((b) => b.text.includes("Blue"));
  const okButton = buttons(okMsg).find((b) => b.text.startsWith("OK"));
  assert.ok(blue && okButton, `${label} buttons`);

  const press = async (button, messageId, endTitle) => {
    const from = (await tgOutgoing()).length;
    await fetch(`${tgBase}/__push_callback`, { method: "POST", body: JSON.stringify({ from: OWNER, data: button.callback_data, message: { message_id: messageId, chat: PRIVATE_CHAT } }) });
    const toast = await waitFor(async () => (await tgOutgoing()).slice(from).find((c) => c.method === "answerCallbackQuery"), `${label} toast`);
    const edit = await waitFor(
      async () => (await tgOutgoing()).slice(from).find((c) => c.method === "editMessageText" && String(c.body?.text || "").includes(endTitle)),
      `${label} edited card ${endTitle}`,
    );
    return { toast: tidy(toast.body.text), edited: tidy(edit.body.text), buttonsGone: !edit.body.reply_markup?.inline_keyboard?.length };
  };
  rec("telegram: a choice press", await press(blue, 961, "Pick a color"));
  rec("telegram: an OK press", await press(okButton, 962, "Send the note?"));
  return kit.log;
}, { scrub: (text, label) => text.replaceAll(`/scratch/home/cards-${label}`, "<ROOT>") });
