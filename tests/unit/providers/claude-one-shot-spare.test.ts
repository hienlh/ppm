import { expect, it } from "bun:test";
import "../../test-setup.ts";
import { spareKey, startOneShotSpare } from "../../../src/providers/claude-one-shot-spare.ts";

/** A stand-in CLI run: waits for the one user message, then answers with what it was asked. */
function fakeRun(seen: string[]) {
  return ({ prompt }: { prompt: AsyncIterable<{ message: { content: string } }> }) => (async function* () {
    yield { type: "system", subtype: "init" };
    for await (const m of prompt) {
      seen.push(m.message.content);
      yield { type: "result", subtype: "success", is_error: false, result: `answer to ${m.message.content}`, usage: { input_tokens: 3, output_tokens: 2 }, total_cost_usd: 0 };
    }
  })();
}

const template = { model: "claude-haiku-4-5", systemPrompt: "judge", noThinking: true };

it("starts before it is needed, answers the one prompt it is handed, and cannot be taken twice", async () => {
  const seen: string[] = [];
  const spare = await startOneShotSpare(template, { buildEnv: () => ({}), useNode: false, runQuery: fakeRun(seen) as never });
  expect(spare.key).toBe(spareKey(template));
  expect(spare.usable()).toBe(true);
  const answer = await spare.take("may it run?", 5_000);
  expect(answer.text).toBe("answer to may it run?");
  expect(seen).toEqual(["may it run?"]);
  expect(spare.usable()).toBe(false);
  await expect(spare.take("again", 5_000)).rejects.toThrow();
});

it("is not usable once stopped, and a different system prompt is a different spare", async () => {
  const spare = await startOneShotSpare(template, { buildEnv: () => ({}), useNode: false, runQuery: fakeRun([]) as never });
  spare.dispose();
  expect(spare.usable()).toBe(false);
  expect(spareKey({ model: "claude-haiku-4-5", systemPrompt: "other" })).not.toBe(spare.key);
});
