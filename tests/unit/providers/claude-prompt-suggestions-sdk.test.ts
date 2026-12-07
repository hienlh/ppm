/**
 * Claude's own next-message suggestions rest on two names in the Agent SDK: the `promptSuggestions`
 * option and the `prompt_suggestion` message. An SDK upgrade that renames either would leave the
 * opt-in silently showing nothing, so the declarations are pinned here.
 */
import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";

// The package's entry resolves to sdk.mjs; the declarations sit beside it.
const dts = readFileSync(join(dirname(require.resolve("@anthropic-ai/claude-agent-sdk")), "sdk.d.ts"), "utf8");

describe("Agent SDK prompt suggestions", () => {
  test("the option and the message are still declared", () => {
    expect(dts).toMatch(/promptSuggestions\?: boolean;/);
    expect(dts).toMatch(/type: 'prompt_suggestion';\s*suggestion: string;/);
  });
});
