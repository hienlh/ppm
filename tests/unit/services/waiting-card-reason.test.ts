/**
 * What the sender of a message is told when the receiving chat stands on a card only the user
 * answers: which kind of card, since when, where it can be answered — and never the request itself.
 */
import { describe, expect, it } from "bun:test";
import { waitingCardReason } from "../../../src/services/chat-control/waiting-card-reason.ts";

describe("waitingCardReason", () => {
  it("names the tool and says the user can answer from Telegram when the whole request fits there", () => {
    const text = waitingCardReason({ requestId: "r1", tool: "Bash", input: { command: "rm -rf build" }, isQuestion: false }, Date.UTC(2026, 11, 3, 8, 0, 0));
    expect(text).toContain("an approval for Bash");
    expect(text).toContain("since 2026-12-03T08:00:00.000Z");
    expect(text).toContain("from Telegram");
    expect(text).toContain("Do not send the message again");
    // The command itself is the other chat's: never repeated to the sender.
    expect(text).not.toContain("rm -rf");
  });

  it("says a card only PPM can take must be answered there", () => {
    // Too long to review on a phone: Telegram offers only Deny.
    const text = waitingCardReason({ requestId: "r2", tool: "Bash", input: { command: `echo ${"x".repeat(10_000)}` }, isQuestion: false });
    expect(text).toContain("only in PPM");
  });

  it("calls a question a question", () => {
    expect(waitingCardReason({ requestId: "r3", tool: "AskUserQuestion", input: { questions: [] }, isQuestion: true })).toContain("a question");
  });
});
