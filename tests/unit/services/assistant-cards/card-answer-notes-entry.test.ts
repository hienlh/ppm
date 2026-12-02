/**
 * Whether the Assistant's answer can reach the phone, the rule both the answered-cards entry and
 * `card_lookup` keep a title-only project's details out by: a Telegram (or PPM-started) turn, or a
 * session linked to a Telegram chat — the bridge mirrors every turn of a linked session, typed in
 * PPM or not.
 */
import { beforeEach, describe, expect, it } from "bun:test";
import "../../../test-setup.ts";
import { getDb } from "../../../../src/services/db.service.ts";
import { deleteTelegramBinding, setTelegramBinding } from "../../../../src/services/assistant-hub/assistant-hub-db.ts";
import { answersReachPhone } from "../../../../src/services/assistant-cards/card-answer-notes-entry.ts";

beforeEach(() => {
  getDb().query("DELETE FROM assistant_telegram_bindings").run();
});

describe("answersReachPhone", () => {
  it("is true for a turn from Telegram, linked or not", () => {
    expect(answersReachPhone("assistant-a", true)).toBe(true);
  });

  it("is false for a turn typed in PPM in a session no Telegram chat is linked to", () => {
    expect(answersReachPhone("assistant-a", false)).toBe(false);
  });

  it("is true for a turn typed in PPM once the session is linked to a Telegram chat, and false again after unlinking", () => {
    setTelegramBinding("1001", "assistant-a", "claude");
    expect(answersReachPhone("assistant-a", false)).toBe(true);
    expect(answersReachPhone("assistant-b", false)).toBe(false);
    deleteTelegramBinding("1001");
    expect(answersReachPhone("assistant-a", false)).toBe(false);
  });
});
