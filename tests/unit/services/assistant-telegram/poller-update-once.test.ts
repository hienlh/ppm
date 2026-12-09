import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import "../../../test-setup.ts";
import { mkdtempSync, rmSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { AssistantTelegramPoller } from "../../../../src/services/assistant-telegram/assistant-telegram-poller.ts";
import { telegramLeasePath, telegramReadLease } from "../../../../src/services/assistant-telegram/assistant-telegram-read-lease.ts";
import {
  BRIDGE_STATE_ROW, BridgeStateStore, MAX_HANDLED_MESSAGES, MAX_HANDLED_UPDATES, readBridgeState,
} from "../../../../src/services/assistant-telegram/assistant-telegram-state.ts";
import { setConfigValue } from "../../../../src/services/db.service.ts";
import { TELEGRAM_API_BASE_ENV } from "../../../../src/services/telegram/telegram-api-base.ts";
import { TelegramBotClient } from "../../../../src/services/telegram/telegram-bot-client.ts";
import type { TelegramUpdate } from "../../../../src/services/telegram/telegram-types.ts";
import { startFakeTelegram, type FakeTelegram } from "../../../helpers/fake-telegram-bot-api.ts";
import { killHard, startDriver } from "../../../helpers/instance-lock-processes.ts";

/**
 * Each Telegram message reaches the Assistant once. On 09/12/2026 two PPMs read one bot after a
 * reboot; Telegram hands an unconfirmed update to every reader, so both ran "Cho ticket 6920 lên
 * prod sớm nha" and the manager chat got two different orders. These pollers talk HTTP to the
 * fake Bot API, which keeps Telegram's offset and one-reader rules.
 */
describe("a Telegram update is handled once", () => {
  let fake: FakeTelegram;
  const dir = mkdtempSync(join(tmpdir(), "tg-once-"));
  const running: AssistantTelegramPoller[] = [];
  /** Waits shortened so a conflict or a wait for delivery costs milliseconds. */
  const quick = (ms: number, signal: AbortSignal) => new Promise<void>((resolve) => {
    const t = setTimeout(resolve, Math.min(ms, 50));
    signal.addEventListener("abort", () => { clearTimeout(t); resolve(); }, { once: true });
  });

  // A fresh bot per case: nothing one case left unconfirmed reaches the next.
  beforeEach(() => {
    fake = startFakeTelegram();
    process.env[TELEGRAM_API_BASE_ENV] = fake.url;
  });
  afterEach(async () => {
    await Promise.all(running.splice(0).map((p) => p.stop()));
    fake.stop();
    setConfigValue(BRIDGE_STATE_ROW, "");
  });
  afterAll(() => {
    delete process.env[TELEGRAM_API_BASE_ENV];
    rmSync(dir, { recursive: true, force: true });
  });

  /**
   * A reader as the bridge runs one: each update is handed on `handOffMs` later (the bridge's
   * debounce), and only then confirmed. Returns the texts it dispatched.
   */
  function reader(opts: { lease?: boolean; handOffMs?: number; leaseDir?: string } = {}) {
    const got: string[] = [];
    let poller: AssistantTelegramPoller;
    const dispatch = (u: TelegramUpdate) => {
      got.push(u.message?.text ?? `#${u.update_id}`);
      setTimeout(() => poller.delivered(u.update_id), opts.handOffMs ?? 300);
    };
    const client = new TelegramBotClient(fake.token);
    poller = new AssistantTelegramPoller(
      client, new BridgeStateStore(readBridgeState(client.botId)), dispatch, quick,
      opts.lease ? telegramReadLease(client.botId, opts.leaseDir ?? dir) : null,
    );
    running.push(poller);
    return { poller, got };
  }
  const until = async (ok: () => boolean, ms = 4000) => {
    for (const end = Date.now() + ms; !ok() && Date.now() < end;) await Bun.sleep(20);
  };

  it("reproduces the bug: two readers without the lease both run the same message", async () => {
    // The message waits unconfirmed when both readers come up, as it did after the reboot.
    fake.pushText(42, 7, "Cho ticket 6920 lên prod sớm nha");
    const a = reader(); const b = reader();
    a.poller.start(1); b.poller.start(1);
    await until(() => a.got.length + b.got.length >= 2);
    expect(a.got.length + b.got.length).toBe(2);
  });

  it("with the lease, only one of two readers reads the bot, and the message runs once", async () => {
    fake.pushText(42, 7, "Cho ticket 6920 lên prod sớm nha");
    const a = reader({ lease: true }); const b = reader({ lease: true });
    a.poller.start(1); b.poller.start(1);
    await until(() => a.got.length + b.got.length >= 1);
    await Bun.sleep(800);
    expect([...a.got, ...b.got]).toEqual(["Cho ticket 6920 lên prod sớm nha"]);
    expect([a.poller.lastError, b.poller.lastError]).toContain("Another PPM on this machine is reading this bot's messages.");
  });

  it("a reader waiting for the lease takes over once the other process dies", async () => {
    const leaseDir = mkdtempSync(join(dir, "takeover-"));
    const other = startDriver(["hold", telegramLeasePath(new TelegramBotClient(fake.token).botId, leaseDir)], leaseDir);
    expect((await other.line).status).toBe("held");
    const r = reader({ lease: true, leaseDir });
    r.poller.start(1);
    fake.pushText(42, 7, "first");
    await Bun.sleep(400);
    expect(r.got).toEqual([]);
    await killHard(other.proc);
    await until(() => r.got.length >= 1);
    expect(r.got).toEqual(["first"]);
  });

  it("after a restart, an update handed on past one still waiting is not run again", async () => {
    // Update 1 waits (its hand-off never comes); update 2 is handed on. The offset cannot pass 1,
    // so Telegram returns both to the next reader.
    const got: number[] = [];
    let first: AssistantTelegramPoller;
    const client = new TelegramBotClient(fake.token);
    first = new AssistantTelegramPoller(client, new BridgeStateStore(readBridgeState(client.botId)), (u) => {
      got.push(u.update_id);
      if (u.message?.text === "handed on") first.delivered(u.update_id);
    }, quick);
    running.push(first);
    const waiting = fake.pushText(42, 7, "still waiting");
    const handed = fake.pushText(42, 7, "handed on");
    first.start(1);
    await until(() => got.length >= 2);
    await first.stop();

    const after: number[] = [];
    const restarted = new AssistantTelegramPoller(client, new BridgeStateStore(readBridgeState(client.botId)), (u) => {
      after.push(u.update_id);
      restarted.delivered(u.update_id);
    }, quick);
    running.push(restarted);
    restarted.start(1);
    // Both confirmed to Telegram at last, the waiting one run once and the handed-on one not again.
    await until(() => readBridgeState(client.botId).offset === handed.update_id + 1);
    await Bun.sleep(300);
    expect(after).toEqual([waiting.update_id]);
    expect(readBridgeState(client.botId).offset).toBe(handed.update_id + 1);
    expect(readBridgeState(client.botId).handled ?? []).toEqual([]);
  });

  it("skips a message already handed on that arrives under another update id", () => {
    const store = new BridgeStateStore({ offset: 10, chats: {} });
    store.markHandled(12, "42:7");
    const again = { update_id: 30, message: { message_id: 7, chat: { id: 42, type: "private" }, date: 0, text: "x" } } as TelegramUpdate;
    expect(store.wasHandled(again)).toBe(true);
    expect(store.wasHandled({ ...again, message: { ...again.message!, message_id: 8 } })).toBe(false);
    // An edit carries the same message id and is not a repeat of the message.
    expect(store.wasHandled({ update_id: 31, edited_message: again.message })).toBe(false);
  });

  it("keeps both lists bounded, and drops handled ids once the offset passes them", () => {
    const store = new BridgeStateStore({ offset: 0, chats: {} });
    for (let i = 0; i < 1200; i++) store.markHandled(i, `42:${i}`);
    let saved = readBridgeState();
    expect(saved.handled!.length).toBe(MAX_HANDLED_UPDATES);
    expect(saved.handled![0]).toBe(1200 - MAX_HANDLED_UPDATES);
    expect(saved.messages!.length).toBe(MAX_HANDLED_MESSAGES);
    expect(saved.messages!.at(-1)).toBe("42:1199");
    store.setOffset(1190);
    saved = readBridgeState();
    expect(saved.handled).toEqual(Array.from({ length: 10 }, (_, i) => 1190 + i));
    // A row written by hand (or corrupted) is cleaned on read.
    setConfigValue(BRIDGE_STATE_ROW, JSON.stringify({ offset: 5, chats: {}, handled: [1, 9, 9, "x", 7], messages: ["42:1", "bad", 3] }));
    expect(readBridgeState()).toMatchObject({ offset: 5, handled: [7, 9], messages: ["42:1"] });
  });
});
