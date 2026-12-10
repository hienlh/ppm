/**
 * The PPM Assistant gets the manager chats' language rule: it is compacted like any chat and its
 * turns carry English the user did not write (manager reports, watches, restart news), so it could
 * drift into English the same way the managers did. One sentence for both, never two copies.
 */
import { describe, expect, it } from "bun:test";
import { ASSISTANT_LANGUAGE_RULE, buildAssistantInstructions } from "../../../src/services/assistant/assistant-instructions.ts";
import { MANAGER_LANGUAGE_RULE } from "../../../src/services/assistant-managers/manager-context-entry.ts";
import { replyLanguageRule } from "../../../src/services/assistant/reply-language-rule.ts";

describe("the language the PPM Assistant writes in", () => {
  it("is in the base rules of every Assistant turn, before the persona and the user's own instructions", () => {
    const bare = buildAssistantInstructions();
    expect(bare).toContain(`## Language\n- ${ASSISTANT_LANGUAGE_RULE}`);
    const full = buildAssistantInstructions({
      sections: ["## A tool section\nText."], fullMode: true, userInstructions: "Be brief.",
      persona: { name: "Mai", address_forms: [], soul: "" },
    });
    expect(full.split(ASSISTANT_LANGUAGE_RULE)).toHaveLength(2);
    expect(full.indexOf(ASSISTANT_LANGUAGE_RULE)).toBeLessThan(full.indexOf("## A tool section"));
    expect(full.indexOf(ASSISTANT_LANGUAGE_RULE)).toBeLessThan(full.indexOf("Be brief."));
    // Read from the user's own messages, never from the English around them.
    expect(ASSISTANT_LANGUAGE_RULE).toContain("in the language of the user's own words (their own messages to you, here or on Telegram, an answer on a card)");
    expect(ASSISTANT_LANGUAGE_RULE).toContain("also in a turn another chat or PPM started");
  });

  it("is the managers' sentence, with only where the user's words come from told apart", () => {
    const shared = (rule: string) => rule.replace(/\(([^)]*)\)/, "()");
    expect(shared(ASSISTANT_LANGUAGE_RULE)).toBe(shared(MANAGER_LANGUAGE_RULE));
    expect(ASSISTANT_LANGUAGE_RULE).toBe(replyLanguageRule("their own messages to you, here or on Telegram, an answer on a card"));
    expect(ASSISTANT_LANGUAGE_RULE).not.toContain("ppm-user-words-v1");
    for (const source of ["PPM's notices", "a message from another chat or AI", "tool output", "a summary of this chat", "these rules"]) {
      expect(ASSISTANT_LANGUAGE_RULE).toContain(source);
    }
  });
});
