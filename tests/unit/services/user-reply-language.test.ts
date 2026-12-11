/**
 * Which language a manager chat is told to write in, learned from the user's own words. After a
 * compaction a manager answered turns another chat started in English: the rule named no language,
 * and the user's last words in view were a bare "OK" or a Slack draft they corrected in English.
 */
import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { encodeMessageBlocks } from "../../../src/shared/chat-message-blocks.ts";
import type { ReplyReference } from "../../../src/shared/chat-reply.ts";
import type { FromSessionReference } from "../../../src/shared/chat-from-session.ts";
import type { UserWordsReference } from "../../../src/shared/user-words-block.ts";
import {
  detectReplyLanguage, languageReminderEntry, needsLanguageReminder, userTextOf, userWordsLanguage,
} from "../../../src/services/assistant/user-reply-language-detect.ts";
import { encodeVoicePart } from "../../../src/shared/voice-message.ts";
import { withSentFiles } from "../../../src/shared/sent-file-message.ts";
import { UserReplyLanguage } from "../../../src/services/assistant/user-reply-language.ts";
import { MANAGER_LANGUAGE_RULE, managerContextEntry, managerLanguageRule } from "../../../src/services/assistant-managers/manager-context-entry.ts";

const CARD = "a02f69bf-65f3-4e7a-9650-84e7bb2e10fc";
const words = (extra: Partial<UserWordsReference> = {}): UserWordsReference => ({ cardId: CARD, channel: "ppm", at: "2026-12-11T15:40:00.000Z", ...extra });
const child: FromSessionReference = {
  version: 1, sessionId: "6e714757-eefd-4f45-bcc8-d60682159cc8", providerId: "claude", projectName: "Nxsys",
  title: "Setup UK server", sentAt: "2026-12-11T14:35:00.000Z",
};
const assistant: FromSessionReference = { ...child, title: "PPM Assistant", kind: "assistant" };
const reply: ReplyReference = {
  version: 1, sessionId: "s", providerId: "claude", messageId: "m", role: "assistant",
  timestamp: "2026-12-11T00:00:00Z", quote: "quoted", truncated: false,
};

const VI = "Chưa gửi tin cho Andy nhé, em kiểm lại thread trước đã";
const EN_DRAFT = "Hi Andy, thanks for checking this. The fix is in next sprint and we will let you know when it is on staging.";

describe("the language of one piece of the user's text", () => {
  it("reads Vietnamese from its own letters", () => {
    expect(detectReplyLanguage(VI, { englishAllowed: true })).toBe("Vietnamese");
    expect(detectReplyLanguage("Đúng rồi", { englishAllowed: true })).toBe("Vietnamese");
    // Telegram can send letters decomposed: the same word, written another way.
    expect(detectReplyLanguage("Đúng rồi anh".normalize("NFD"), { englishAllowed: true })).toBe("Vietnamese");
  });

  it("says nothing for a bare OK, a single word or unaccented Vietnamese", () => {
    for (const text of ["OK", "ok", "  oke  ", "Được", "A dang di tap gym chua ve", "ok em", "👍"]) {
      expect(detectReplyLanguage(text, { englishAllowed: true })).toBeNull();
    }
  });

  it("does not read English text naming Vietnamese people as Vietnamese, nor guess at the mix", () => {
    expect(detectReplyLanguage("Thăng, please check NX-7088 on staging before Friday and tell Tuyết when it is done", { englishAllowed: true }))
      .toBeNull();
  });

  it("reads English only where it is allowed, without quotes, from enough real words", () => {
    const plain = "Please check the release and tell me what is still open for this week";
    expect(detectReplyLanguage(plain, { englishAllowed: true })).toBe("English");
    expect(detectReplyLanguage(plain, { englishAllowed: false })).toBeNull();
    expect(detectReplyLanguage(`Send this: "${plain}"`, { englishAllowed: true })).toBeNull();
    expect(detectReplyLanguage("> " + plain, { englishAllowed: true })).toBeNull();
    expect(detectReplyLanguage("check the release now", { englishAllowed: true })).toBeNull();
    expect(detectReplyLanguage("NX-6297 PR #11616 3e99d02f merge deploy staging prod rollback", { englishAllowed: true })).toBeNull();
  });

  it("is never fooled by French or Spanish accents, yet reads Vietnamese that only has the shared ones", () => {
    expect(detectReplyLanguage("Le café est très bon à côté de la gare", { englishAllowed: false })).toBeNull();
    expect(detectReplyLanguage("¿Qué día es mañana? Está aquí", { englishAllowed: false })).toBeNull();
    expect(detectReplyLanguage("Xem file này giúp anh", { englishAllowed: false })).toBe("Vietnamese");
  });
});

describe("the language of a message to a chat that works for the user", () => {
  it("learns from what the user typed, and from their words forwarded from a card", () => {
    expect(userWordsLanguage("ws", VI)).toBe("Vietnamese");
    expect(userWordsLanguage("telegram", VI)).toBe("Vietnamese");
    expect(userWordsLanguage("session", encodeMessageBlocks(VI, { userWords: words() }))).toBe("Vietnamese");
  });

  it("reads a voice message's transcript, never the English marker and note PPM writes around it", () => {
    const voice = (transcript: string) => `${encodeVoicePart({ path: "voice/a.webm", durationSec: 4, transcript })}`;
    for (const t of ["Không", "ok thôi", "OK em"]) expect(userWordsLanguage("ws", voice(t))).toBeNull();
    expect(userWordsLanguage("ws", voice("Chạy lại test đi em"))).toBe("Vietnamese");
    expect(userWordsLanguage("telegram", `Gửi anh nhé\n\n${voice("Chạy lại test đi em")}`)).toBe("Vietnamese");
  });

  it("reads none of PPM's file markers and notes, nor the line a forwarded reply opens with", () => {
    const files = [{ path: "C:/x/a.pdf", name: "a.pdf", label: "PDF", bytes: 2048 }];
    expect(userWordsLanguage("telegram", withSentFiles("OK", files))).toBeNull();
    expect(userWordsLanguage("telegram", withSentFiles("Xem file này giúp anh", files))).toBe("Vietnamese");
    expect(userWordsLanguage("telegram", "(My reply to the needs_decision card in project Nxsys.)\n\nOK")).toBeNull();
    expect(userTextOf("[Attached files:\nC:/a\nC:/b\n]\n\nđược")).toBe("được");
  });

  it("learns nothing from a press of OK or of a choice: those words are the card's", () => {
    expect(userWordsLanguage("session", encodeMessageBlocks("OK", { userWords: words({ ok: true }) }))).toBeNull();
    expect(userWordsLanguage("session", encodeMessageBlocks("I choose: Chuyển 3 ticket đã xong sang Done", {
      userWords: words({ choice: { id: "done-3", label: "Chuyển 3 ticket đã xong sang Done" } }),
    }))).toBeNull();
  });

  it("never learns English from a draft the user corrected for someone else", () => {
    // Forwarded from a card: the corrected draft itself.
    expect(userWordsLanguage("session", encodeMessageBlocks(EN_DRAFT, { userWords: words() }))).toBeNull();
    // A reply to a card on Telegram, or to a line in the chat.
    expect(userWordsLanguage("telegram", encodeMessageBlocks(EN_DRAFT, { replyTo: reply }))).toBeNull();
  });

  it("learns nothing from another chat, the Assistant, a schedule or PPM", () => {
    expect(userWordsLanguage("session", encodeMessageBlocks(VI, { fromSession: child }))).toBeNull();
    expect(userWordsLanguage("session", encodeMessageBlocks(VI, { fromSession: assistant }))).toBeNull();
    for (const origin of ["schedule", "ppm_ui", "scheduler", "watch", undefined]) expect(userWordsLanguage(origin, VI)).toBeNull();
    // PPM's own instruction to stop a background shell goes in as `ws`; it quotes its ids.
    expect(userWordsLanguage("ws", 'Call the KillShell tool with task_id "b1" to stop that background command, then reply with just "Stopped.".'))
      .toBeNull();
  });
});

describe("the language reminder in a manager chat", () => {
  it("rides on messages from another chat, a schedule or PPM", () => {
    expect(needsLanguageReminder("session", encodeMessageBlocks("The audit chat finished.", { fromSession: child }))).toBe(true);
    for (const origin of ["schedule", "scheduler", "ppm_ui", "provider"]) expect(needsLanguageReminder(origin, "PPM Tasks — handed-off work needs you")).toBe(true);
  });

  it("never rides on the user's words or the Assistant's messages", () => {
    expect(needsLanguageReminder("ws", VI)).toBe(false);
    expect(needsLanguageReminder("telegram", VI)).toBe(false);
    expect(needsLanguageReminder("session", encodeMessageBlocks("OK", { userWords: words({ ok: true }) }))).toBe(false);
    expect(needsLanguageReminder("session", encodeMessageBlocks("Miu hỏi tiến độ", { fromSession: assistant }))).toBe(false);
    expect(needsLanguageReminder(undefined, VI)).toBe(false);
  });

  it("names the language in a short English line", () => {
    const line = languageReminderEntry("Vietnamese");
    expect(line.startsWith("Reply to the user in Vietnamese.")).toBe(true);
    expect(line).toContain("drafts for other people keep their own language");
    expect(line.length).toBeLessThan(220);
  });
});

describe("the manager's language rule", () => {
  it("names the language once it is known, and is the old rule otherwise", () => {
    expect(managerLanguageRule(null)).toBe(MANAGER_LANGUAGE_RULE);
    const named = managerLanguageRule("Vietnamese");
    expect(named).toContain("The user writes in Vietnamese. Write every reply, card and end-of-turn summary in Vietnamese,");
    expect(named).toContain("also in a turn another chat or PPM started");
    expect(named).toContain("tool output");
    const entry = managerContextEntry("Nxsys", "- rule", "- rule", { language: "Vietnamese" });
    expect(entry).toContain(named);
    expect(entry).not.toContain(MANAGER_LANGUAGE_RULE);
    // A different language is a different entry, which PPM then sends again.
    expect(managerContextEntry("Nxsys", "- rule", "- rule", { language: "English" })).not.toBe(entry);
  });
});

describe("the language PPM keeps", () => {
  let dir: string;
  beforeEach(() => { dir = mkdtempSync(join(tmpdir(), "ppm-reply-language-")); });
  afterEach(() => rmSync(dir, { recursive: true, force: true }));

  it("starts unknown, learns from the user's words, and a bare OK or a draft does not move it", () => {
    const store = new UserReplyLanguage(() => dir);
    expect(store.current()).toBeNull();
    expect(store.observe("ws", VI)).toBe("Vietnamese");
    expect(store.observe("session", encodeMessageBlocks("OK", { userWords: words({ ok: true }) }))).toBe("Vietnamese");
    expect(store.observe("session", encodeMessageBlocks(EN_DRAFT, { userWords: words() }))).toBe("Vietnamese");
    expect(store.observe("session", encodeMessageBlocks(EN_DRAFT, { fromSession: child }))).toBe("Vietnamese");
    // One English message (a pasted log, a pressed suggestion) does not change it; two in a row do.
    const english = "Please check the release and tell me what is still open for this week";
    expect(store.observe("ws", english)).toBe("Vietnamese");
    expect(store.observe("ws", VI)).toBe("Vietnamese");
    expect(store.observe("ws", english)).toBe("Vietnamese");
    // A message that says nothing does not break the run.
    expect(store.observe("ws", "OK")).toBe("Vietnamese");
    expect(store.observe("ws", english)).toBe("English");
  });

  it("survives a restart, and an unreadable or unknown file is unknown", () => {
    new UserReplyLanguage(() => dir).observe("ws", VI);
    expect(JSON.parse(readFileSync(join(dir, "user-reply-language.json"), "utf8")).language).toBe("Vietnamese");
    expect(new UserReplyLanguage(() => dir).current()).toBe("Vietnamese");
    writeFileSync(join(dir, "user-reply-language.json"), "{not json");
    expect(new UserReplyLanguage(() => dir).current()).toBeNull();
    writeFileSync(join(dir, "user-reply-language.json"), JSON.stringify({ language: "Klingon" }));
    expect(new UserReplyLanguage(() => dir).current()).toBeNull();
  });
});
