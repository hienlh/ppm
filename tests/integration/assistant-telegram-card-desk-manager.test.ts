/**
 * A manager's card on the pinned card desk, against the fake Bot API: listed once Telegram has its
 * message, still there after a restart (with fresh buttons, its old codes having died with the old
 * process), and gone when it is answered. A "done" report never goes on the desk.
 */
import { afterAll, describe, expect, it } from "bun:test";
import "../test-setup.ts";
import { TelegramBotClient } from "../../src/services/telegram/telegram-bot-client.ts";
import { TELEGRAM_API_BASE_ENV } from "../../src/services/telegram/telegram-api-base.ts";
import { AssistantTelegramSendQueue } from "../../src/services/assistant-telegram/assistant-telegram-send-queue.ts";
import { ButtonCodes } from "../../src/services/assistant-telegram/assistant-telegram-button-codes.ts";
import type { BridgeAction } from "../../src/services/assistant-telegram/assistant-telegram-actions.ts";
import { AssistantTelegramCardsDesk } from "../../src/services/assistant-telegram/assistant-telegram-cards-desk.ts";
import { memoryCardDeskStore, type CardDeskStore } from "../../src/services/assistant-telegram/assistant-telegram-cards-desk-store.ts";
import { AssistantTelegramManagerCards } from "../../src/services/assistant-telegram/assistant-telegram-manager-cards.ts";
import { casCardStatus, getCardRow, insertCardRow } from "../../src/services/assistant-cards/assistant-cards-db.ts";
import { assistantCards } from "../../src/services/assistant-cards/assistant-cards.service.ts";
import { upsertApprovedPairing } from "../../src/services/db.service.ts";
import { startFakeTelegram } from "../helpers/fake-telegram-bot-api.ts";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { cardFileOf, storeCardFile } from "../../src/services/assistant-cards/card-files-store.ts";
import { findCardByTelegramRef } from "../../src/services/assistant-cards/assistant-cards-outbound-db.ts";
import type { CardFile } from "../../src/shared/card-files.ts";
import type { CardImage } from "../../src/shared/assistant-cards.ts";
import { mkdirSync } from "node:fs";
import { dirname } from "node:path";
import { shotPngPath } from "../../src/services/design/shots/design-shots.service.ts";

/** The head of a PNG of `w`x`h`: enough for PPM to read its size and send it as a picture. */
function pngHead(w: number, h: number): Uint8Array {
  const out = new Uint8Array(64);
  out.set([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 0x49, 0x48, 0x44, 0x52]);
  const view = new DataView(out.buffer);
  view.setUint32(16, w);
  view.setUint32(20, h);
  return out;
}
import type { AssistantCard, AssistantCardKind } from "../../src/shared/assistant-cards.ts";

const fake = startFakeTelegram();
process.env[TELEGRAM_API_BASE_ENV] = fake.url;
afterAll(() => {
  fake.stop();
  delete process.env[TELEGRAM_API_BASE_ENV];
});

let nextChat = 9_200_000;

function rig(chat: number, store: CardDeskStore) {
  const chatId = String(chat);
  // Only a connected chat is ever sent a card.
  upsertApprovedPairing(chatId, chatId, "Phone");
  const client = new TelegramBotClient(fake.token, { editIntervalMs: 0, sleep: async () => {} });
  const codes = new ButtonCodes<BridgeAction>();
  const queue = new AssistantTelegramSendQueue(client, { canSend: () => true, scaleDelay: (ms) => ms / 1000 });
  let cards: AssistantTelegramManagerCards | null = null;
  const desk = new AssistantTelegramCardsDesk({
    queue, codes, store, enabled: () => true, restore: (c) => cards!.restoreDesk(c),
    timing: { debounceMs: 0, maxWaitMs: 0, removeDelayMs: 0, minGapMs: 0 },
  });
  cards = new AssistantTelegramManagerCards({
    queue, codes, desk,
    chatLink: async () => "http://localhost/chat", sessionLink: async () => "http://localhost/session",
    relayCard: () => {}, isShowing: () => false, recipients: () => [chatId], detailOf: () => "full",
  });
  return { chatId, desk, cards, codes, idle: () => queue.whenIdle() };
}

function newCard(kind: AssistantCardKind, title: string): AssistantCard {
  const row = insertCardRow({
    kind, projectKey: null, sessionId: null, title, body: "Pick the Telegram list style before Friday.",
    payload: {} as never, status: kind === "done" ? "info" : "open", wake: "none", at: Date.now(),
  });
  return assistantCards.toCard(row);
}

const pinnedText = (chat: number) => fake.sent(chat).find((m) => m.message_id === fake.pins(chat).at(-1))?.text ?? "";

describe("a manager's card on the desk", () => {
  it("is listed once sent, comes back after a restart, and leaves when answered", async () => {
    const chat = nextChat++;
    const store = memoryCardDeskStore();
    const first = rig(chat, store);
    const decision = newCard("needs_decision", "Which Telegram list style?");
    const report = newCard("done", "Release 0.26.40 shipped");
    first.cards.send([decision, report]);
    await fake.waitFor(() => pinnedText(chat).includes("Waiting for you (1)"));
    expect(pinnedText(chat)).toContain("🔔 Which Telegram list style?");
    expect(pinnedText(chat)).not.toContain("Release 0.26.40 shipped");
    const cardMessage = getCardRow(decision.id)!.telegramRefs.find((r) => r.chatId === String(chat))!.messageId;
    const desk = store.get(String(chat))!;
    expect(first.desk.replyFor(String(chat), desk, { sentAt: Date.now() + 1_000, text: "the first one" })).toMatchObject({ to: cardMessage });
    first.desk.stop();

    // A restart: the same desk message is edited, the card back on it from the database.
    const second = rig(chat, store);
    await second.desk.start([String(chat)]);
    await second.idle();
    expect(store.get(String(chat))).toBe(desk);
    expect(fake.pins(chat)).toEqual([desk]);
    expect(pinnedText(chat)).toContain("Which Telegram list style?");
    // After the restart the list is drawn again, and a reply is matched against that version.
    expect(second.desk.replyFor(String(chat), desk, { sentAt: Date.now() + 1_000, text: "the first one" })).toMatchObject({ to: cardMessage });

    // Answered in PPM: the card ends, and the desk with it.
    expect(casCardStatus(decision.id, "open", "answered", { ok: true } as never, Date.now())).toBe(true);
    second.cards.changed(assistantCards.toCard(getCardRow(decision.id)!));
    await second.idle();
    expect(pinnedText(chat)).toStartWith("✅ Nothing is waiting for you.");
    second.desk.stop();
  });

  it("moves to the bottom with its pictures and files, and its refs follow: a reply to the old message still finds it", async () => {
    const chat = nextChat++;
    const r = rig(chat, memoryCardDeskStore());
    const { decision, dir } = await cardWithMedia("Which spec?");
    r.cards.send([decision]);
    await fake.waitFor(() => pinnedText(chat).includes("Which spec?"));
    await r.idle();
    const refs = () => getCardRow(decision.id)!.telegramRefs.filter((x) => x.chatId === String(chat));
    const old = refs().find((x) => !x.followUp)!.messageId;
    const media = () => fake.sent(chat).filter((m) => m.file || m.photo).map((m) => m.message_id);
    const oldMedia = media();
    expect(oldMedia.length).toBe(4);

    const deskId = fake.pins(chat).at(-1)!;
    const data = fake.buttons(chat, deskId).flat().find((b) => b.text === "⬇️ Bring the card down here")!.callback_data;
    const found = r.codes.peek(data, String(chat));
    if (!found.ok || found.action.kind !== "desk") throw new Error("no desk button");
    // Telegram will not delete the old card message (too old): it says the card moved down instead.
    fake.failNext("deleteMessage", { code: 400, description: "Bad Request: message can't be deleted for everyone" });
    expect(await r.desk.press(String(chat), found.action, found.group)).toBe("Đã chuyển thẻ xuống cuối chat");
    await r.idle();

    const now = refs().find((x) => !x.followUp)!.messageId;
    expect(now).toBeGreaterThan(deskId);
    expect(fake.sent(chat).find((m) => m.message_id === now)!.text).toContain("Which spec?");
    // The old message stays as a follow-up: a reply to it reaches the card, across a restart too.
    expect(refs().find((x) => x.messageId === old)).toEqual({ chatId: String(chat), messageId: old, followUp: true, movedFrom: true });
    expect(findCardByTelegramRef(String(chat), old)?.id).toBe(decision.id);
    expect(fake.sent(chat).find((m) => m.message_id === old)!.text).toBe("⬇️ Thẻ đã chuyển xuống dưới.");
    // Every group (the pictures and the files) was copied under the moved card, and the old ones deleted.
    const moved = media();
    expect(moved.length).toBe(4);
    expect(moved.every((id) => id > now)).toBe(true);
    expect(fake.sent(chat).filter((m) => m.photo).length).toBe(2);
    expect(oldMedia.some((id) => fake.sent(chat).some((m) => m.message_id === id))).toBe(false);

    // Answered: the moved copy is the one rewritten, the old one keeps its line.
    expect(casCardStatus(decision.id, "open", "answered", { ok: true } as never, Date.now())).toBe(true);
    r.cards.changed(assistantCards.toCard(getCardRow(decision.id)!));
    await r.idle();
    expect(fake.buttons(chat, now)).toEqual([]);
    expect(fake.sent(chat).find((m) => m.message_id === old)!.text).toBe("⬇️ Thẻ đã chuyển xuống dưới.");
    r.desk.stop();
    try { rmSync(dir, { recursive: true, force: true }); } catch { /* a handle lingers on Windows */ }
  });

  it("after a restart, a card moved down still takes its pictures and files along", async () => {
    const chat = nextChat++;
    const store = memoryCardDeskStore();
    const first = rig(chat, store);
    const { decision, dir } = await cardWithMedia("Which layout?");
    first.cards.send([decision]);
    await fake.waitFor(() => pinnedText(chat).includes("Which layout?"));
    await first.idle();
    const media = () => fake.sent(chat).filter((m) => m.file || m.photo).map((m) => m.message_id);
    const oldMedia = media();
    expect(oldMedia.length).toBe(4);
    const mediaRefs = () => getCardRow(decision.id)!.telegramRefs.filter((x) => x.chatId === String(chat) && x.media).map((x) => x.messageId);
    // Kept with the card, not only in the process that sent them.
    expect(mediaRefs().sort((a, b) => a - b)).toEqual(oldMedia);
    first.desk.stop();

    // A restart: nothing of the first process is left but the database and the desk's message id.
    const second = rig(chat, store);
    await second.desk.start([String(chat)]);
    await second.idle();
    const deskId = store.get(String(chat))!;
    const data = fake.buttons(chat, deskId).flat().find((b) => b.text === "⬇️ Bring the card down here")!.callback_data;
    const found = second.codes.peek(data, String(chat));
    if (!found.ok || found.action.kind !== "desk") throw new Error("no desk button");
    expect(await second.desk.press(String(chat), found.action, found.group)).toBe("Đã chuyển thẻ xuống cuối chat");
    await second.idle();

    const now = getCardRow(decision.id)!.telegramRefs.find((x) => x.chatId === String(chat) && !x.followUp)!.messageId;
    const moved = media();
    expect(moved.length).toBe(4);
    expect(moved.every((id) => id > now)).toBe(true);
    expect(oldMedia.some((id) => fake.sent(chat).some((m) => m.message_id === id))).toBe(false);
    // The copies are the card's pictures and files now, ready for the next move.
    expect(mediaRefs().sort((a, b) => a - b)).toEqual(moved);
    second.desk.stop();
    try { rmSync(dir, { recursive: true, force: true }); } catch { /* a handle lingers on Windows */ }
  });
});

/** A decision card with two design pictures (an album before the card) and two files (after it). */
async function cardWithMedia(title: string): Promise<{ decision: AssistantCard; dir: string }> {
  const dir = mkdtempSync(join(tmpdir(), "ppm-desk-move-"));
  const files: CardFile[] = [];
  for (const name of ["spec.txt", "notes.txt"]) {
    const src = join(dir, name);
    writeFileSync(src, `contents of ${name}`);
    files.push(cardFileOf(await storeCardFile(src, name, dir)));
  }
  const images: CardImage[] = [];
  for (const n of ["3", "4"]) {
    const id = n.repeat(32);
    mkdirSync(dirname(shotPngPath(id)), { recursive: true });
    writeFileSync(shotPngPath(id), pngHead(1280, 900));
    images.push({ id, designTitle: "Spec", file: `draft-${n}.html`, label: "Light" });
  }
  const row = insertCardRow({
    kind: "needs_decision", projectKey: null, sessionId: null, title, body: "Two drafts attached.",
    payload: { files, images } as never, status: "open", wake: "none", at: Date.now(),
  });
  return { decision: assistantCards.toCard(row), dir };
}
