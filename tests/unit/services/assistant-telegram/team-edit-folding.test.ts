/**
 * A burst of `/team` presses edits one message: edits queue under one key per chat, so those still
 * waiting fold into the newest, and what ends up on screen is the last thing drawn.
 */
import { describe, expect, it } from "bun:test";
import { AssistantTelegramSendQueue } from "../../../../src/services/assistant-telegram/assistant-telegram-send-queue.ts";
import { editTeamMessage } from "../../../../src/services/assistant-telegram/assistant-telegram-team.ts";
import type { TelegramBotClient } from "../../../../src/services/telegram/telegram-bot-client.ts";

describe("editing the team message through the send queue", () => {
  it("folds edits that wait behind a running call into the newest", async () => {
    const edits: string[] = [];
    let release!: () => void;
    const gate = new Promise<void>((r) => { release = r; });
    const client = {
      editMessageText: async (_chat: string, _id: number, html: string) => { edits.push(html); return { ok: true }; },
    } as unknown as TelegramBotClient;
    const queue = new AssistantTelegramSendQueue(client, { canSend: () => true });
    // Something ahead in the lane keeps the edits waiting, as a slow send does in production.
    queue.enqueue("c1", { final: true, label: "blocker", run: async () => { await gate; return { kind: "done" }; } });
    editTeamMessage(queue, "c1", 7, "first", []);
    editTeamMessage(queue, "c1", 7, "second", []);
    editTeamMessage(queue, "c1", 7, "third", [[{ text: "x", callback_data: "y" }]]);
    release();
    await queue.whenIdle();
    expect(edits).toEqual(["third"]);
  });

  it("does not fold edits of two chats together", async () => {
    const edits: string[] = [];
    const client = {
      editMessageText: async (chat: string, _id: number, html: string) => { edits.push(`${chat}:${html}`); return { ok: true }; },
    } as unknown as TelegramBotClient;
    const queue = new AssistantTelegramSendQueue(client, { canSend: () => true });
    editTeamMessage(queue, "c1", 7, "a", []);
    editTeamMessage(queue, "c2", 9, "b", []);
    await queue.whenIdle();
    expect(edits.sort()).toEqual(["c1:a", "c2:b"]);
  });
});
