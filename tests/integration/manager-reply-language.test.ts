/**
 * A manager chat learns the user's language from their own words and is reminded of it on the
 * turns another chat, a schedule or PPM starts, in the PPM block of that very message. After a
 * compaction a manager answered such turns in English: its rules named no language and sat
 * hundreds of thousands of tokens behind the turn.
 */
import { afterAll, beforeAll, beforeEach, describe, expect, it } from "bun:test";
import "../test-setup.ts";
import { chatService } from "../../src/services/chat.service.ts";
import { encodeMessageBlocks } from "../../src/shared/chat-message-blocks.ts";
import type { FromSessionReference } from "../../src/shared/chat-from-session.ts";
import { languageReminderEntry } from "../../src/services/assistant/user-reply-language-detect.ts";
import { createManagerRulesFixture, RESTRICTS_ALL } from "../helpers/manager-rules-fixture.ts";
import { userReplyLanguage } from "../../src/services/assistant/user-reply-language.ts";

const fx = createManagerRulesFixture("mgr-reply-language");
beforeAll(() => { fx.setup(); userReplyLanguage._resetForTests(); });
afterAll(() => { userReplyLanguage._resetForTests(); fx.teardown(); });
beforeEach(() => { fx.state.check = async () => RESTRICTS_ALL(1); });

const REMINDER = languageReminderEntry("Vietnamese");
const NAMED_RULE = "The user writes in Vietnamese. Write every reply, card and end-of-turn summary in Vietnamese,";

const child = (projectName: string): FromSessionReference => ({
  version: 1, sessionId: "6e714757-eefd-4f45-bcc8-d60682159cc8", providerId: "claude", projectName,
  title: "Setup UK server", sentAt: "2026-12-11T14:35:00.000Z",
});

async function drain(events: AsyncIterable<unknown>): Promise<void> {
  for await (const _ of events) { /* drain */ }
}

describe("the language a manager chat writes to the user in", () => {
  it("is learned from the user's words and reminded only on turns the user did not start", async () => {
    const { sessionId, project } = await fx.managed();
    const projectName = project.name;
    const fromChild = encodeMessageBlocks("The audit chat finished: 3 checks passed.", { fromSession: child(projectName) });
    const fromAssistant = encodeMessageBlocks("Miu hỏi tiến độ release", { fromSession: { ...child(projectName), title: "PPM Assistant", kind: "assistant" } });

    // Nothing learned yet: no reminder, and the rule names no language.
    await drain(chatService.sendMessage("claude", sessionId, fromChild, { origin: "session" }));
    expect(fx.sends.at(-1)?.sharedContext ?? "").not.toContain(REMINDER);
    expect(fx.sends.at(-1)?.sharedContext ?? "").not.toContain(NAMED_RULE);

    // A bare OK says nothing.
    expect(await chatService.pushMessage("claude", sessionId, "OK", { origin: "ws" })).toBe(true);
    expect(fx.pushes.at(-1)?.sharedContext ?? "").not.toContain(NAMED_RULE);

    // The user writes in Vietnamese: this very turn's rules name it, and the user's turn gets no reminder.
    expect(await chatService.pushMessage("claude", sessionId, "Chưa gửi tin cho Andy nhé, em kiểm lại thread trước đã", { origin: "ws" })).toBe(true);
    expect(fx.pushes.at(-1)?.sharedContext).toContain(NAMED_RULE);
    expect(fx.pushes.at(-1)?.sharedContext ?? "").not.toContain(REMINDER);

    // Another chat's report: reminded, in the same message, with the rules unchanged and not sent again.
    expect(await chatService.pushMessage("claude", sessionId, fromChild, { origin: "session" })).toBe(true);
    const ctx = fx.pushes.at(-1)?.sharedContext ?? "";
    expect(ctx).toContain(REMINDER);
    expect(ctx).not.toContain(NAMED_RULE);
    // Last in PPM's block, nearest the message.
    expect(ctx.endsWith(REMINDER)).toBe(true);

    // A schedule's prompt and PPM's own notice: reminded too.
    for (const origin of ["schedule", "ppm_ui"] as const) {
      expect(await chatService.pushMessage("claude", sessionId, "PPM Tasks — handed-off work needs you", { origin })).toBe(true);
      expect(fx.pushes.at(-1)?.sharedContext ?? "").toContain(REMINDER);
    }

    // A compaction: the next report from a child carries the rules again, naming the language, and
    // the reminder after them. The learned language outlives the process (a restart), on disk.
    chatService.invalidateSharedContext("claude", sessionId);
    expect(await chatService.pushMessage("claude", sessionId, fromChild, { origin: "session" })).toBe(true);
    const afterCompact = fx.pushes.at(-1)?.sharedContext ?? "";
    expect(afterCompact).toContain(NAMED_RULE);
    expect(afterCompact.endsWith(REMINDER)).toBe(true);
    const { UserReplyLanguage } = await import("../../src/services/assistant/user-reply-language.ts");
    expect(new UserReplyLanguage().current()).toBe("Vietnamese");

    // The Assistant's message: no reminder (it passes the answer on itself).
    expect(await chatService.pushMessage("claude", sessionId, fromAssistant, { origin: "session" })).toBe(true);
    expect(fx.pushes.at(-1)?.sharedContext ?? "").not.toContain(REMINDER);

    // A chat that is not a manager never gets one.
    const ordinary = fx.chat(fx.project());
    expect((await chatService.prepareSendOptions("claude", ordinary, fromChild)).sharedContext ?? "").not.toContain(REMINDER);
  });
});
