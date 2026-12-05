/**
 * The PPM Assistant's cards on Telegram, end to end: a fake Bot API plays the phone, the real chat
 * socket layer runs the manager chat and the main Assistant session (a scripted Claude), the real
 * report tool files cards, the real bridge sends them, and the card routes answer from PPM. Time
 * is a fake clock, so quiet hours can begin and end.
 */
import { afterAll, beforeAll, beforeEach, describe, expect, it, spyOn } from "bun:test";
import "../test-setup.ts";
import { Hono } from "hono";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { providerRegistry } from "../../src/providers/registry.ts";
import { configService } from "../../src/services/config.service.ts";
import { getDb, setSessionAssistant, setSessionMetadata, setSessionProvider, setSessionTitle, upsertApprovedPairing } from "../../src/services/db.service.ts";
import { chatControl } from "../../src/services/chat-control/chat-control.ts";
import { managerChats } from "../../src/services/assistant-managers/manager-chats.service.ts";
import { clearMainSessionIf, setMainSession } from "../../src/services/assistant/assistant-main-session.ts";
import { sessionCollabMcpHandler } from "../../src/services/session-collab/session-collab-endpoint.ts";
import { sessionCollabMcpTokens } from "../../src/services/session-collab/session-collab-tokens.ts";
import { pairCounter } from "../../src/services/session-collab/pair-counter.ts";
import { assistantCardRoutes } from "../../src/server/routes/assistant-cards.ts";
import { setAssistantClock } from "../../src/services/assistant-wake/assistant-clock.ts";
import { assistantWakeQueue } from "../../src/services/assistant-wake/assistant-wake-queue.ts";
import { startAssistantCards, stopAssistantCards } from "../../src/services/assistant-cards/assistant-cards-startup.ts";
import { presenceTracker } from "../../src/services/presence-tracker.ts";
import { assistantCards } from "../../src/services/assistant-cards/assistant-cards.service.ts";
import { assistantTelegramBridge } from "../../src/services/assistant-telegram/assistant-telegram.service.ts";
import { CLOSED_CARD_NOT_SENT } from "../../src/services/assistant-telegram/assistant-telegram-card-replies.ts";
import { BRIDGE_STATE_ROW } from "../../src/services/assistant-telegram/assistant-telegram-state.ts";
import { TELEGRAM_API_BASE_ENV } from "../../src/services/telegram/telegram-api-base.ts";
import { decodeMessageBlocks } from "../../src/shared/chat-message-blocks.ts";
import { ASSISTANT_PROJECT_NAME } from "../../src/shared/assistant-project.ts";
import { startFakeTelegram } from "../helpers/fake-telegram-bot-api.ts";
import type { AIProvider, ChatEvent } from "../../src/types/chat.ts";
import type { PpmConfig } from "../../src/types/config.ts";

const fake = startFakeTelegram();
process.env[TELEGRAM_API_BASE_ENV] = fake.url;

// ── A scripted Claude ────────────────────────────────────────────────────────────
const received: Array<{ sessionId: string; message: string }> = [];
const answers = new Map<string, (approved: boolean) => void>();
let original: AIProvider | undefined;
const stub = {
  id: "claude", name: "Scripted Claude", supportsAssistantSessions: true, supportsSharedContext: true,
  async createSession() { return { id: crypto.randomUUID(), providerId: "claude", title: "", createdAt: "" }; },
  async resumeSession(id: string) { return { id, providerId: "claude", title: "", createdAt: "" }; },
  async listSessions() { return []; },
  async deleteSession() {},
  async *sendMessage(sessionId: string, message: string): AsyncIterable<ChatEvent> {
    received.push({ sessionId, message });
    if (message.includes("ASK-BASH")) {
      const requestId = crypto.randomUUID();
      const answer = new Promise<boolean>((resolve) => answers.set(requestId, resolve));
      yield { type: "approval_request", requestId, tool: "Bash", input: { command: "npm publish" } };
      yield { type: "text", content: (await answer) ? "Published." : "Not published." };
    } else {
      yield { type: "text", content: "Noted." };
    }
    yield { type: "done", sessionId };
  },
  // Each scripted turn is its own stream: a message for a chat whose turn is ending waits for it
  // and opens the next turn, as with a stream that has closed.
  hasStreamingSession() { return false; },
  pushMessage(sessionId: string, message: string) { received.push({ sessionId, message }); },
  resolveApproval(requestId: string, approved: boolean) { answers.get(requestId)?.(approved); answers.delete(requestId); },
  abortQuery() {},
} as unknown as AIProvider;

// ── Fixtures ─────────────────────────────────────────────────────────────────────
const home = process.env.PPM_HOME!;
const projectPath = join(home, "tg-cards-proj");
const app = new Hono();
app.all("/mcp", sessionCollabMcpHandler);
app.route("/api/assistant", assistantCardRoutes);
const PHONE = 8_500_001;
let projectsBefore: PpmConfig["projects"] = [];
let assistantBefore: unknown;
const clawbotBefore = configService.get("clawbot");
let manager = "";
let assistant = "";
let clock = Date.UTC(2026, 10, 10, 9, 0, 0);
const timers: Array<{ at: number; fn: () => void; live: boolean }> = [];
const advance = (ms: number) => {
  clock += ms;
  for (const t of timers) if (t.live && t.at <= clock) { t.live = false; t.fn(); }
};
let notifySpy: ReturnType<typeof spyOn>;

beforeAll(async () => {
  getDb().query("DELETE FROM config WHERE key = ?").run(BRIDGE_STATE_ROW);
  getDb().query("DELETE FROM clawbot_paired_chats").run();
  upsertApprovedPairing(String(PHONE), String(PHONE), "Phone");
  mkdirSync(projectPath, { recursive: true });
  original = providerRegistry.get("claude");
  providerRegistry.register(stub);
  const saved = configService.get("assistant");
  assistantBefore = saved === undefined ? undefined : structuredClone(saved);
  configService.set("assistant", { ...(saved as object ?? {}), quiet_hours: { enabled: true, start: "22:00", end: "07:00" }, timezone: "UTC" } as never);
  configService.set("clawbot", { enabled: true, show_tool_calls: false, debounce_ms: 30 } as never);
  setAssistantClock({ now: () => clock, setTimer: (fn, ms) => { const t = { at: clock + ms, fn, live: true }; timers.push(t); return () => { t.live = false; }; } });
  projectsBefore = [...configService.get("projects")];
  configService.set("projects", [...projectsBefore, { name: "tgcards", path: projectPath }]);
  await import("../../src/server/ws/chat.ts");
  const { notificationService } = await import("../../src/services/notification.service.ts");
  notifySpy = spyOn(notificationService, "broadcast").mockImplementation(async () => {});
  manager = `c-${crypto.randomUUID()}`;
  setSessionMetadata(manager, "tgcards", projectPath);
  setSessionProvider(manager, "claude");
  setSessionTitle(manager, "Manager");
  await managerChats.assign("tgcards", manager, "user");
  assistant = `asst-${crypto.randomUUID()}`;
  setSessionMetadata(assistant, ASSISTANT_PROJECT_NAME, join(home, "assistant-work"));
  setSessionProvider(assistant, "claude");
  setSessionAssistant(assistant);
  setMainSession(assistant);
  startAssistantCards();
  await assistantTelegramBridge.start({
    token: fake.token, client: { editIntervalMs: 0, sleep: async () => {} },
    debounceMs: 30, pollTimeoutS: 1, scaleDelay: (ms) => ms / 1000,
    sessionLink: async (p, id) => `http://localhost:8080/assistant?session=${p}/${id}`,
    chatLink: async (project, p, id) => `http://localhost:8080/project/${project}?openChat=${p}/${id}`,
  });
});

afterAll(async () => {
  await assistantTelegramBridge.stop();
  stopAssistantCards();
  assistantWakeQueue.stop();
  clearMainSessionIf(assistant);
  // Quiet hours must not follow this file into the next one.
  configService.set("assistant", (assistantBefore ?? {}) as never);
  getDb().query("DELETE FROM clawbot_paired_chats WHERE telegram_chat_id = ?").run(String(PHONE));
  configService.set("clawbot", clawbotBefore!);
  managerChats.unassign("tgcards");
  configService.set("projects", projectsBefore);
  setAssistantClock(null);
  notifySpy?.mockRestore();
  if (original) providerRegistry.register(original);
  fake.stop();
  delete process.env[TELEGRAM_API_BASE_ENV];
});

// Every test starts at 09:00 the next day (outside quiet hours) with no cards.
beforeEach(() => {
  getDb().run("DELETE FROM assistant_cards");
  advance(24 * 60 * 60_000 - ((clock - Date.UTC(2026, 10, 10, 9, 0, 0)) % (24 * 60 * 60_000)));
});

const ctl = () => chatControl()!;
const until = (check: () => unknown, ms = 5000) => fake.waitFor(() => check(), ms);
const idle = (id: string) => until(() => (ctl().liveState(id)?.phase ?? "idle") === "idle");
const lastWith = (part: string) => fake.sent(PHONE).findLast((m) => m.text.includes(part));
const button = (messageId: number, text: string) => fake.buttons(PHONE, messageId).flat().find((b) => b.text === text)?.callback_data;
const toManager = () => received.filter((r) => r.sessionId === manager);
const replyTo = (messageId: number, text: string, extra: Record<string, unknown> = {}) =>
  fake.pushText(PHONE, PHONE, text, "private", { reply_to_message: { message_id: messageId, chat: { id: PHONE, type: "private" }, date: 0 }, ...extra });

async function report(args: Record<string, unknown>): Promise<string> {
  const token = sessionCollabMcpTokens.mint({ sessionId: manager });
  const res = await app.request("/mcp", {
    method: "POST", headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
    body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "report_to_assistant", arguments: args } }),
  });
  const result = (await res.json() as { result: { content: Array<{ text: string }>; isError?: boolean } }).result;
  if (result.isError) throw new Error(result.content[0]!.text);
  return (JSON.parse(result.content[0]!.text) as { cardId: string }).cardId;
}

/** A real PNG of `w`×`h` (one grey colour), as `design_screenshot` writes one. */
function pngOf(w: number, h: number): Uint8Array {
  const crc = (buf: Uint8Array) => {
    let c = 0xffffffff;
    for (const x of buf) { c ^= x; for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1; }
    return (c ^ 0xffffffff) >>> 0;
  };
  const chunk = (type: string, data: Uint8Array) => {
    const out = new Uint8Array(12 + data.length);
    const view = new DataView(out.buffer);
    view.setUint32(0, data.length);
    out.set(new TextEncoder().encode(type), 4);
    out.set(data, 8);
    view.setUint32(8 + data.length, crc(out.subarray(4, 8 + data.length)));
    return out;
  };
  const ihdr = new Uint8Array(13);
  new DataView(ihdr.buffer).setUint32(0, w);
  new DataView(ihdr.buffer).setUint32(4, h);
  ihdr.set([8, 0, 0, 0, 0], 8);
  const raw = new Uint8Array((w + 1) * h).fill(0xc0);
  for (let y = 0; y < h; y++) raw[y * (w + 1)] = 0;
  const parts = [new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), chunk("IHDR", ihdr), chunk("IDAT", Bun.deflateSync(raw, { level: 9 }) as Uint8Array), chunk("IEND", new Uint8Array())];
  const png = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) { png.set(p, at); at += p.length; }
  return png;
}

/**
 * The Telegram calls made since `from`, as a record a person can read: method, chat, what each
 * message or file was and its caption. Written under `PPM_TG_CALL_LOG_DIR` when that is set.
 */
function logCalls(name: string, from: number): void {
  const dir = process.env.PPM_TG_CALL_LOG_DIR;
  if (!dir) return;
  const value = (v: unknown): unknown => (v instanceof File ? { file: v.name, bytes: v.size, type: v.type } : v);
  const calls = fake.calls.slice(from).filter((c) => c.method !== "getUpdates").map((c) => {
    const body = Object.fromEntries(Object.entries(c.body).map(([k, v]) => {
      if (k === "media" && typeof v === "string") return [k, JSON.parse(v)];
      if (k === "reply_parameters" && typeof v === "string") return [k, JSON.parse(v)];
      return [k, value(v)];
    }));
    return { method: c.method, ...(c.failed ? { failed: c.failed } : {}), body };
  });
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, `${name}.json`), `${JSON.stringify(calls, null, 2)}\n`);
}

/** Keeps a design screenshot as `design_screenshot` would, for this test's project. */
function keepShot(id: string, file: string, label: string, png: Uint8Array = new Uint8Array(64).fill(1)): void {
  const dir = join(home, "design-shots");
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, `${id}.png`), png);
  writeFileSync(join(dir, `${id}.json`), JSON.stringify({
    id, projectPath, slug: "kho-task", designTitle: "Kho task", file, label, width: 1280, height: 900, createdAt: new Date().toISOString(),
  }));
}

const DRAFT = { to: "#culi-devs → @Top", text: "Anh Top ơi, lỗi pension kỳ 32 em fix xong ở PR #1301 rồi 🙏" };

describe("OK on a card", () => {
  it("from Telegram reaches the manager as the user's OK on that draft; a later OK in PPM is told it was answered", async () => {
    const cardId = await report({ kind: "needs_decision", title: "Slack draft to Top", body: "Fix is ready.", draft: DRAFT });
    const shown = await until(() => lastWith("Slack draft to Top"));
    expect(shown.text).toContain("Written by the tgcards manager AI");
    const before = toManager().length;
    fake.pressButton(PHONE, PHONE, shown.message_id, button(shown.message_id, "OK, send")!);
    await until(() => toManager().length > before);
    const sent = decodeMessageBlocks(toManager().at(-1)!.message);
    const card = assistantCards.get(cardId)!;
    expect(sent.content).toBe("OK");
    expect(sent.userWords).toMatchObject({ cardId, channel: "telegram", ok: true, draftSha256: card.payload.draft!.sha256 });
    // The card's message says at once what the press did, so a mis-tap shows.
    await until(() => fake.sent(PHONE).find((m) => m.message_id === shown.message_id)?.text.includes("✅ You gave your OK: send this draft to #culi-devs → @Top"));
    expect(fake.sent(PHONE).find((m) => m.message_id === shown.message_id)!.text).toMatch(/on Telegram · \d\d:\d\d/);
    expect(fake.buttons(PHONE, shown.message_id).flat().some((b) => b.text === "OK, send")).toBe(false);

    const again = await app.request(`/api/assistant/cards/${cardId}/ok`, {
      method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ draftSha256: card.payload.draft!.sha256 }),
    });
    expect(again.status).toBe(409);
    const body = await again.json() as { error: string; data: { question: string } };
    expect(body.data.question).toMatch(/^Already answered on Telegram at /);
    await idle(manager);
    expect(toManager().filter((r) => decodeMessageBlocks(r.message).userWords?.cardId === cardId)).toHaveLength(1);
  });
});

describe("a reply on Telegram", () => {
  it("reaches the manager byte for byte, says where it went, and resets the pair counts", async () => {
    await report({ kind: "needs_decision", title: "Release 2.14?", draft: DRAFT });
    const shown = await until(() => lastWith("Release 2.14?"));
    pairCounter.record(assistant, manager);
    expect(pairCounter.count(assistant, manager)).toBe(1);
    const text = "Sửa “chiều nay” thành “sáng mai” rồi gửi nhé 👍\nCảm ơn";
    const before = toManager().length;
    replyTo(shown.message_id, text);
    await until(() => toManager().length > before);
    const sent = decodeMessageBlocks(toManager().at(-1)!.message);
    expect(sent.content).toBe(text);
    expect(sent.userWords).toMatchObject({ channel: "telegram" });
    expect(sent.userWords?.ok).toBeUndefined();
    await until(() => lastWith("manager, word for word"));
    expect(pairCounter.count(assistant, manager)).toBe(0);
    await idle(manager);
  });

  it("to a card from two days ago that still waits asks first, and Send anyway forwards it", async () => {
    await report({ kind: "done", title: "Nightly build green" });
    const shown = await until(() => lastWith("Nightly build green"));
    advance(2 * 24 * 60 * 60_000);
    const before = toManager().length;
    replyTo(shown.message_id, "Run it again tonight");
    const ask = await until(() => lastWith("send anyway?"));
    expect(ask.text).toMatch(/^This card is from .* — send anyway\?$/);
    expect(toManager().length).toBe(before);
    fake.pressButton(PHONE, PHONE, ask.message_id, button(ask.message_id, "Send anyway")!);
    await until(() => toManager().length > before);
    expect(decodeMessageBlocks(toManager().at(-1)!.message).content).toBe("Run it again tonight");
    await idle(manager);
  });

  it("to a card answered only in words asks first, and Send anyway goes on with that conversation", async () => {
    await report({ kind: "needs_decision", title: "Which day for the demo?" });
    const shown = await until(() => lastWith("Which day for the demo?"));
    const before = toManager().length;
    replyTo(shown.message_id, "Thursday, if the build is green");
    await until(() => toManager().length > before);
    await idle(manager);
    // The card is answered by those words, not decided: more words continue the conversation.
    const seen = Math.max(...fake.sent(PHONE).map((m) => m.message_id));
    replyTo(shown.message_id, "Make it Friday instead");
    // This reply's own question, not one an earlier test left in the chat.
    const ask = await until(() => fake.sent(PHONE).find((m) => m.message_id > seen && m.text.includes("send anyway?")));
    fake.pressButton(PHONE, PHONE, ask.message_id, button(ask.message_id, "Send anyway")!);
    await until(() => toManager().length > before + 1);
    expect(decodeMessageBlocks(toManager().at(-1)!.message).content).toBe("Make it Friday instead");
    await idle(manager);
  });

  it("to a card that was decided (dismissed) is refused at once, with no Send anyway", async () => {
    const cardId = await report({ kind: "done", title: "Nightly build red" });
    const shown = await until(() => lastWith("Nightly build red"));
    await app.request(`/api/assistant/cards/${cardId}/dismiss`, { method: "POST" });
    const before = toManager().length;
    replyTo(shown.message_id, "Run it again tonight");
    const said = await until(() => lastWith(CLOSED_CARD_NOT_SENT));
    expect(button(said.message_id, "Send anyway")).toBeUndefined();
    await new Promise((r) => setTimeout(r, 200));
    expect(toManager().length).toBe(before);
  });

  it("Send anyway on a waiting card decided elsewhere after the question was asked is refused, and nothing is forwarded", async () => {
    const cardId = await report({ kind: "needs_decision", title: "Rotate the staging keys?" });
    const shown = await until(() => lastWith("Rotate the staging keys?"));
    advance(2 * 24 * 60 * 60_000);
    const before = toManager().length;
    replyTo(shown.message_id, "Yes, tonight");
    const ask = await until(() => lastWith("send anyway?"));
    // Answered in PPM while the question waited on the phone.
    await app.request(`/api/assistant/cards/${cardId}/dismiss`, { method: "POST" });
    fake.pressButton(PHONE, PHONE, ask.message_id, button(ask.message_id, "Send anyway")!);
    await until(() => lastWith(CLOSED_CARD_NOT_SENT));
    await new Promise((r) => setTimeout(r, 200));
    expect(toManager().length).toBe(before);
  });

  it("to an approval card refuses that request, and the words arrive", async () => {
    await ctl().sendUserMessage(manager, "ASK-BASH now", { origin: "telegram", projectName: "tgcards", providerId: "claude" });
    const shown = await until(() => lastWith("npm publish"));
    // Read among the Assistant's answers, the card has to say the manager chat is stopped on it.
    expect(shown.text.split("\n")[0]).toMatch(/^🔐 Manager chat “.+” in tgcards is stopped, waiting for your decision$/);
    const before = toManager().length;
    replyTo(shown.message_id, "Not yet: run the tests first");
    await until(() => toManager().length > before);
    expect(decodeMessageBlocks(toManager().at(-1)!.message).content).toBe("Not yet: run the tests first");
    await until(() => fake.sent(PHONE).find((m) => m.message_id === shown.message_id)?.text.includes("No longer waiting"));
    await idle(manager);
    expect(received.some((r) => r.sessionId === manager && r.message === "ASK-BASH now")).toBe(true);
  });

  it("is refused when forwarded from someone else", async () => {
    await report({ kind: "needs_decision", title: "Forward test" });
    const shown = await until(() => lastWith("Forward test"));
    const before = toManager().length;
    replyTo(shown.message_id, "OK do it", { forward_origin: { type: "user", sender_user: { first_name: "Eve" } } });
    await until(() => lastWith("A forwarded message cannot answer a card"));
    await assistantTelegramBridge.settle();
    expect(toManager().length).toBe(before);
  });
});

describe("quiet hours", () => {
  it("hold every card but urgent ones within the cap, then send one header and the cards, skipping gone ones", async () => {
    advance(14 * 60 * 60_000); // 23:00 UTC
    const sentBefore = fake.sent(PHONE).length;
    const done = await report({ kind: "done", title: "Q done" });
    await report({ kind: "urgent", title: "Q urgent one" });
    await report({ kind: "urgent", title: "Q urgent two" });
    const third = await report({ kind: "urgent", title: "Q urgent three" });
    await ctl().sendUserMessage(manager, "ASK-BASH quiet", { origin: "telegram", projectName: "tgcards", providerId: "claude" });
    await until(() => assistantCards.list({ limit: 10 }).cards.some((c) => c.kind === "approval" && c.status === "open"));
    await until(() => lastWith("Q urgent two"));
    expect(assistantCards.get(third)).toMatchObject({ kind: "needs_decision", payload: { urgentCapped: true } });
    const approval = assistantCards.list({ limit: 10 }).cards.find((c) => c.kind === "approval")!;
    ctl().answerApproval(manager, approval.payload.requestId!, { approved: false }, "ws");
    await idle(manager);
    await assistantTelegramBridge.settle();
    const during = fake.sent(PHONE).slice(sentBefore).map((m) => m.text);
    expect(during.some((t) => t.includes("Q urgent one"))).toBe(true);
    expect(during.some((t) => t.includes("Q done") || t.includes("Q urgent three") || t.includes("npm publish"))).toBe(false);

    advance(8 * 60 * 60_000); // 07:00
    await until(() => lastWith("Q urgent three"));
    await assistantTelegramBridge.settle();
    const after = fake.sent(PHONE).slice(sentBefore).map((m) => m.text);
    const header = after.findIndex((t) => t === "While you were away: 2 items");
    expect(header).toBeGreaterThan(-1);
    expect(after.slice(header + 1).map((t) => t.split("\n")[0])).toEqual(["✅ Done · tgcards", "🔔 Needs your decision · tgcards"]);
    expect(after.some((t) => t.includes("npm publish"))).toBe(false);
    expect(assistantCards.get(done)!.status).toBe("open");
  });
});

describe("a card with design pictures", () => {
  it("sends the pictures as one album just before the card, numbered, with no link", async () => {
    const one = "1".repeat(32), two = "2".repeat(32);
    keepShot(one, "index.html", "Light");
    keepShot(two, "variant-2.html", "Dark");
    const before = fake.sent(PHONE).length;
    await report({ kind: "needs_decision", title: "Pick the Kho task look", body: "Reply 1 or 2.", images: [one, two] });
    const card = await until(() => lastWith("Pick the Kho task look"));
    const fresh = fake.sent(PHONE).slice(before);
    const photos = fresh.filter((m) => m.photo);
    expect(photos).toHaveLength(2);
    expect(photos[0]!.photo!.album).toBe(photos[1]!.photo!.album);
    expect(photos[0]!.text).toContain("1. Kho task — index.html · Light");
    expect(photos[1]!.text).toContain("2. Kho task — variant-2.html · Dark");
    expect(photos.every((p) => !/https?:\/\//.test(p.text))).toBe(true);
    // Pictures first, then the card that is answered.
    expect(fresh.indexOf(photos[1]!)).toBeLessThan(fresh.indexOf(card));
    expect(card.text).toContain("2 pictures above");
  });

  it("logs the album's calls", () => {
    // The album above, kept as evidence beside the other scenarios: two photos in one sendMediaGroup.
    const at = fake.calls.findLastIndex((c) => c.method === "sendMediaGroup" && String(c.body.media).includes("\"photo\""));
    expect(at).toBeGreaterThan(-1);
    logCalls("design-album", at);
  });

  it("sends a full-page screenshot as a document, so its text stays readable", async () => {
    const tall = "3".repeat(32);
    keepShot(tall, "evisa.html", "Full page", pngOf(1280, 4000));
    const callsBefore = fake.calls.length;
    const before = fake.sent(PHONE).length;
    await report({ kind: "done", title: "eVisa form filled", body: "Check the page.", images: [tall] });
    const card = await until(() => lastWith("eVisa form filled"));
    await assistantTelegramBridge.settle();
    const fresh = fake.sent(PHONE).slice(before);
    expect(fresh.some((m) => m.photo)).toBe(false);
    const doc = fresh.find((m) => m.file)!;
    expect(doc.file).toMatchObject({ method: "sendDocument", filename: "1-evisa.html.png" });
    expect(doc.file!.bytes).toBe(pngOf(1280, 4000).byteLength);
    expect(doc.text).toContain("1. Kho task — evisa.html · Full page");
    expect(fresh.indexOf(doc)).toBeLessThan(fresh.indexOf(card));
    logCalls("tall-screenshot", callsBefore);
  });

  it("refuses an id that is not a screenshot of this project", async () => {
    await expect(report({ kind: "done", title: "x", images: ["9".repeat(32)] })).rejects.toThrow("not a screenshot");
  });
});

describe("a card with files", () => {
  const M4A_HEAD = [0, 0, 0, 0x18, ...new TextEncoder().encode("ftypM4A "), 0, 0, 2, 0, ...new TextEncoder().encode("M4A isom")];
  // The test project sits inside the PPM folder, which no card may take files from; these files
  // live in a folder the user allowed instead (Settings → PPM Assistant → Files on cards).
  const outside = mkdtempSync(join(tmpdir(), "tg-card-files-"));
  let settingsBefore: unknown;
  beforeAll(() => {
    const saved = configService.get("assistant");
    settingsBefore = structuredClone(saved);
    configService.set("assistant", { ...(saved as object ?? {}), report_file_dirs: [outside] } as never);
  });
  afterAll(() => {
    configService.set("assistant", settingsBefore as never);
    rmSync(outside, { recursive: true, force: true });
  });
  const write = (name: string, bytes: Uint8Array): string => {
    writeFileSync(join(outside, name), bytes);
    return join(outside, name);
  };
  const audio = (i: number) => new Uint8Array([...M4A_HEAD, ...new TextEncoder().encode(`take ${i} `.repeat(40))]);

  it("sends six audio files as one audio group under the card, and the card's text and buttons in a message of their own", async () => {
    const names = ["01-declare-food.m4a", "02-customs.m4a", "03-baggage.m4a", "04-taxi.m4a", "05-hotel.m4a", "06-thanks.m4a"];
    const paths = names.map((n, i) => write(n, audio(i)));
    const callsBefore = fake.calls.length;
    const before = fake.sent(PHONE).length;
    await report({ kind: "needs_decision", title: "Airport phrases recorded", body: "Six clips.", files: paths });
    const card = await until(() => lastWith("Airport phrases recorded"));
    await until(() => fake.sent(PHONE).slice(before).filter((m) => m.file).length === 6);
    await assistantTelegramBridge.settle();
    const fresh = fake.sent(PHONE).slice(before);
    const files = fresh.filter((m) => m.file);
    expect(files.map((m) => m.file!.method)).toEqual(Array(6).fill("sendAudio"));
    expect(files.map((m) => m.file!.filename)).toEqual(names);
    expect(new Set(files.map((m) => m.file!.album)).size).toBe(1);
    expect(files.every((m) => m.reply_to === card.message_id && m.silent)).toBe(true);
    expect(files.map((m) => m.text.split(" · ")[0])).toEqual(names.map((n, i) => `📎 ${i + 1}/6. ${n}`));
    expect(files.some((m) => /Open in PPM|https?:\/\//.test(m.text))).toBe(false);
    // One text message for the card and its buttons; no message per file.
    expect(fresh.filter((m) => !m.file && !m.photo && names.some((n) => m.text.includes(n)))).toEqual([card]);
    expect(fake.buttons(PHONE, card.message_id).flat().length).toBeGreaterThan(0);
    expect(fake.calls.slice(callsBefore).filter((c) => c.method === "sendMediaGroup")).toHaveLength(1);
    logCalls("six-audio-files", callsBefore);
  });

  it("sends a picture, a PDF and audio as one document group and one audio group", async () => {
    const paths = [
      write("form.png", pngOf(1280, 4000)),
      write("brief.pdf", new TextEncoder().encode("%PDF-1.7 the brief")),
      write("note-1.m4a", audio(1)),
      write("note-2.m4a", audio(2)),
    ];
    const callsBefore = fake.calls.length;
    const before = fake.sent(PHONE).length;
    await report({ kind: "done", title: "Visa pack ready", body: "Form, brief and two notes.", files: paths });
    const card = await until(() => lastWith("Visa pack ready"));
    await until(() => fake.sent(PHONE).slice(before).filter((m) => m.file).length === 4);
    await assistantTelegramBridge.settle();
    const files = fake.sent(PHONE).slice(before).filter((m) => m.file);
    const docs = files.filter((m) => m.file!.method === "sendDocument");
    const notes = files.filter((m) => m.file!.method === "sendAudio");
    expect(docs.map((m) => m.file!.filename)).toEqual(["form.png", "brief.pdf"]);
    expect(notes.map((m) => m.file!.filename)).toEqual(["note-1.m4a", "note-2.m4a"]);
    expect(docs[0]!.file!.album).toBe(docs[1]!.file!.album!);
    expect(notes[0]!.file!.album).toBe(notes[1]!.file!.album!);
    expect(docs[0]!.file!.album).not.toBe(notes[0]!.file!.album);
    // The picture arrives as it was, byte for byte.
    expect(docs[0]!.file!.bytes).toBe(pngOf(1280, 4000).byteLength);
    expect(files.every((m) => m.reply_to === card.message_id)).toBe(true);
    expect(fake.sent(PHONE).slice(before).some((m) => m.photo)).toBe(false);
    expect(fake.calls.slice(callsBefore).filter((c) => c.method === "sendMediaGroup")).toHaveLength(2);
    logCalls("mixed-picture-pdf-audio", callsBefore);
  });
});

describe("a card its manager replaced or withdrew (card withdrawal on)", () => {
  let aiBefore: unknown;
  beforeAll(() => {
    const ai = configService.get("ai") as { ppm_tools?: Record<string, boolean> } | undefined;
    aiBefore = ai === undefined ? undefined : structuredClone(ai);
    configService.set("ai", { ...(ai ?? {}), ppm_tools: { ...(ai?.ppm_tools ?? {}), report_withdraw: true } } as never);
  });
  afterAll(() => { configService.set("ai", (aiBefore ?? {}) as never); });

  it("rewrites the old copy with no buttons, sends the new card under it, and a reply to the old one is asked about, not lost", async () => {
    const oldId = await report({ kind: "needs_decision", title: "Pay the deposit?", body: "Invoice 12." });
    const oldShown = await until(() => lastWith("Pay the deposit?"));
    expect(button(oldShown.message_id, "OK")).toBeDefined();
    await report({ kind: "needs_decision", title: "Pay the deposit today?", body: "Due today.", supersedes: [oldId] });
    const next = await until(() => lastWith("Pay the deposit today?"));
    expect(next.reply_to).toBe(oldShown.message_id);
    await until(() => fake.sent(PHONE).find((m) => m.message_id === oldShown.message_id)?.text.includes("Replaced by: Pay the deposit today?"));
    expect(fake.buttons(PHONE, oldShown.message_id).flat()).toEqual([]);

    const before = toManager().length;
    const seen = Math.max(...fake.sent(PHONE).map((m) => m.message_id));
    replyTo(oldShown.message_id, "I already paid half of it");
    const ask = await until(() => fake.sent(PHONE).find((m) => m.message_id > seen && m.text.includes("replaced by")));
    expect(ask.text).toContain("send to its manager anyway?");
    fake.pressButton(PHONE, PHONE, ask.message_id, button(ask.message_id, "Send anyway")!);
    await until(() => toManager().length > before);
    expect(decodeMessageBlocks(toManager().at(-1)!.message).content).toBe("I already paid half of it");
    await idle(manager);
  });

  it("Restore in PPM sends the card to the phone again with its buttons", async () => {
    const id = await report({ kind: "needs_decision", title: "Book the venue?" });
    const first = await until(() => lastWith("Book the venue?"));
    const token = sessionCollabMcpTokens.mint({ sessionId: manager });
    await app.request("/mcp", {
      method: "POST", headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "report_withdraw", arguments: { cards: [id], reason: "You booked it yourself" } } }),
    });
    await until(() => fake.sent(PHONE).find((m) => m.message_id === first.message_id)?.text.includes("Withdrawn by the manager: You booked it yourself"));
    const res = await app.request(`/api/assistant/cards/${id}/restore`, { method: "POST" });
    expect(res.status).toBe(200);
    const again = await until(() => fake.sent(PHONE).find((m) => m.message_id > first.message_id && m.text.includes("Book the venue?") && fake.buttons(PHONE, m.message_id).flat().length > 0));
    expect(button(again.message_id, "OK")).toBeDefined();
    expect(assistantCards.get(id)!.status).toBe("open");
  });
});

// Last in the file: the user is "at PPM" from here on, so cards go out without a sound.
describe("the reminder for cards nobody answered", () => {
  const withdraw = async (id: string) => {
    const token = sessionCollabMcpTokens.mint({ sessionId: manager });
    await app.request("/mcp", {
      method: "POST", headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "report_withdraw", arguments: { cards: [id], reason: "Not needed" } } }),
    });
  };
  const reminders = (from: number) => fake.sent(PHONE).filter((m) => m.message_id > from && m.text.startsWith("⏰"));

  it("sends one message for five cards due together, leaving out the one withdrawn, and never again", async () => {
    presenceTracker.noteUserInput();
    const from = fake.sent(PHONE).at(-1)?.message_id ?? 0;
    const ids: string[] = [];
    for (let i = 1; i <= 5; i++) {
      ids.push(await report({ kind: "needs_decision", title: `Reminder decision ${i}` }));
      await until(() => lastWith(`Reminder decision ${i}`));
      advance(5_000);
    }
    const cards = fake.sent(PHONE).filter((m) => m.message_id > from && m.text.includes("Reminder decision"));
    expect(cards).toHaveLength(5);
    expect(cards.every((m) => m.silent)).toBe(true);
    await withdraw(ids[2]!);
    await until(() => fake.sent(PHONE).some((m) => m.text.includes("Withdrawn by the manager: Not needed")));

    advance(5 * 60_000);
    const sent = await until(() => reminders(from)[0]);
    await Bun.sleep(200);
    expect(reminders(from)).toHaveLength(1);
    expect(sent.silent).toBe(false);
    expect(sent.text.split("\n")[0]).toBe("⏰ Still waiting for you: 4 cards");
    for (const i of [1, 2, 4, 5]) expect(sent.text).toContain(`• tgcards · Reminder decision ${i}`);
    expect(sent.text).not.toContain("Reminder decision 3");

    advance(3 * 60 * 60_000);
    await Bun.sleep(200);
    expect(reminders(from)).toHaveLength(1);
  });

  it("holds the reminder through quiet hours and sends it once they end", async () => {
    presenceTracker.noteUserInput();
    // 21:57, three minutes before quiet hours (22:00–07:00 UTC).
    advance(12 * 60 * 60_000 + 57 * 60_000);
    const from = fake.sent(PHONE).at(-1)?.message_id ?? 0;
    await report({ kind: "needs_decision", title: "Night decision A" });
    await until(() => lastWith("Night decision A"));
    await report({ kind: "needs_decision", title: "Night decision B" });
    await until(() => lastWith("Night decision B"));
    advance(30 * 60_000);
    await Bun.sleep(200);
    expect(reminders(from)).toHaveLength(0);
    // 07:00 next morning.
    advance(8 * 60 * 60_000 + 33 * 60_000);
    const sent = await until(() => reminders(from)[0]);
    await Bun.sleep(200);
    expect(reminders(from)).toHaveLength(1);
    expect(sent.text).toContain("2 cards");
  });

  it("sends nothing with card reminders turned off", async () => {
    presenceTracker.noteUserInput();
    configService.set("clawbot", { ...(configService.get("clawbot") as object), card_reminders: false } as never);
    try {
      const from = fake.sent(PHONE).at(-1)?.message_id ?? 0;
      await report({ kind: "needs_decision", title: "Switched off decision" });
      const card = await until(() => lastWith("Switched off decision"));
      expect(card.silent).toBe(true);
      advance(60 * 60_000);
      await Bun.sleep(200);
      expect(reminders(from)).toHaveLength(0);
    } finally {
      configService.set("clawbot", { ...(configService.get("clawbot") as object), card_reminders: true } as never);
    }
  });
});
