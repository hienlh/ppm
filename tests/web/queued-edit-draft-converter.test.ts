/**
 * The server stores every draft through `scripts/converters/draft.ts`, which re-encodes the draft's blocks. The line
 * saying which queued message the draft edits must come through as it is: otherwise a draft opened on another device or
 * a new tab would lose the edit.
 */
import { expect, it } from "bun:test";
import { join } from "node:path";
import { splitQueuedEditLink, withQueuedEditLink } from "../../src/web/lib/queued-edit-draft";

const converter = join(import.meta.dir, "../../scripts/converters/draft.ts");

async function convert(content: string): Promise<string> {
  const child = Bun.spawn([process.execPath, "--no-install", converter], { stdin: "pipe", stdout: "pipe", stderr: "inherit" });
  child.stdin.write(JSON.stringify({ content, attachments: "[]" }));
  child.stdin.end();
  const out = await new Response(child.stdout).json();
  expect(await child.exited).toBe(0);
  return out.content;
}

it("keeps the queued-edit link of a stored draft as it is", async () => {
  const stored = withQueuedEditLink("And the tablet one, in landscape.", { id: "q-1", since: 1766500000000 });
  const back = await convert(stored);
  expect(splitQueuedEditLink(back)).toEqual({ content: "And the tablet one, in landscape.", link: { id: "q-1", since: 1766500000000 } });
});
