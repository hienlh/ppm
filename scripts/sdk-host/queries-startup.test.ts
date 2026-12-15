import { expect, test } from "bun:test";
import { Callbacks } from "./callbacks.ts";
import { Queries } from "./queries.ts";

test("a missing SDK spawn callback cannot hold query.open forever", async () => {
  let ended!: () => void;
  const exit = new Promise<void>((resolve) => { ended = resolve; });
  let closed = false;
  const callbacks = new Callbacks(1, () => {}, () => {});
  // The SDK accepts query(), but neither reports a process nor ends its stream.
  const queries = new Queries(() => {}, callbacks, () => {}, ".", async () => ({
    query: () => ({
      async *[Symbol.asyncIterator]() { await exit; },
      close() { closed = true; ended(); },
    }),
  }), 20);
  const opening = queries.openQuery({ q: "replacement", options: {} });
  const result = await Promise.race([
    opening.then(() => "opened", (e: Error) => e.message),
    Bun.sleep(200).then(() => "still initializing"),
  ]);
  await queries.closeQuery({ q: "replacement", groupGraceMs: 0 });
  expect(result).toContain("Claude did not report a process start");
  expect(closed).toBe(true);
  expect(queries.size).toBe(0);
});
