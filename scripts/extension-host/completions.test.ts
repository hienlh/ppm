// bun test scripts/extension-host/ (from a scratch copy: Bun runs only in scratch folders on the shared PC).
import { expect, test } from "bun:test";

import { Completions } from "./completions.ts";

const schema = { type: "object", properties: { marker: { type: "string" } }, required: ["marker"] };
const giveUp = { ok: false, error: { code: "BAD_JSON", message: "Claude gave no answer that fits the schema" } };
const fits = { ok: true, result: { text: '{"marker":"ok"}', inputTokens: 1, outputTokens: 1 } };

/** A shim whose Rust side answers the nth call with `answers[n]`; what it sent and replied is kept. */
function shim(answers: any[]) {
  const sent: any[] = [];
  const replies: any[] = [];
  const completions: Completions = new Completions(
    (frame) => {
      const answer = answers[sent.length];
      sent.push(frame);
      queueMicrotask(() => completions.receive({ type: "response", id: frame.id, result: answer }));
    },
    (frame) => replies.push(frame),
  );
  const call = (request: Record<string, unknown>) =>
    completions.complete({
      type: "request", id: 7, method: "ai:complete",
      params: [{ extensionId: "pub.ext", callId: crypto.randomUUID(), request: { provider: "claude", model: "haiku", system: "", prompt: "q", ...request } }],
    });
  return { sent, replies, call };
}

// TS `runWithSchema` catches the provider's own BAD_JSON and asks once more with its message as the problem.
test("a provider BAD_JSON is retried once with its message as the problem", async () => {
  const { sent, replies, call } = shim([giveUp, fits]);
  await call({ jsonSchema: schema });
  expect(sent).toHaveLength(2);
  expect(sent[1].params[0].request.prompt).toBe(
    "q\n\nYour previous answer did not fit the required JSON Schema: Claude gave no answer that fits the schema. Answer again with only the corrected JSON.",
  );
  expect(replies).toHaveLength(1);
  expect(replies[0].result).toMatchObject({ ok: true, result: { json: { marker: "ok" } } });
});

test("a second provider BAD_JSON ends the call as TS does, with an empty raw answer", async () => {
  const { sent, replies, call } = shim([giveUp, giveUp]);
  await call({ jsonSchema: schema });
  expect(sent).toHaveLength(2);
  expect(replies[0].result).toEqual({
    ok: false, error: { code: "BAD_JSON", message: "The answer did not fit the JSON Schema after one retry", raw: "" },
  });
});

test("any other failure, or a BAD_JSON without a schema, is passed on untouched", async () => {
  for (const [answer, request] of [
    [{ ok: false, error: { code: "PROVIDER_ERROR", message: "boom" } }, { jsonSchema: schema }],
    [giveUp, {}],
  ] as const) {
    const { sent, replies, call } = shim([answer]);
    await call(request);
    expect(sent).toHaveLength(1);
    expect(replies[0].result).toEqual(answer);
  }
});
