// Runs the forwarded-words blocks through the pinned TypeScript encoders (b22b8718 at ~/Projects/ppm) and prints, per case, the
// text they write or the error they throw.
// Usage: PPM_HOME=$(mktemp -d) bun forward-blocks-trace.ts forward-block-traces/blocks.json > forward-block-traces/blocks.golden.json
// The Rust encoders (ppm-server/src/assistant/forward_blocks.rs, `the_blocks_match_the_pinned_encoders`) replay the same cases.
// A string written as {"$repeat": ["ab ", 3]} stands for "ab ab ab ".
import { readFileSync } from "node:fs";

const REF = "/home/thawngho/Projects/ppm";
await import(`${REF}/tests/test-setup.ts`);
const { encodeUserWords } = await import(`${REF}/src/shared/user-words-block.ts`);
const { cardContextFrom, encodeCardContext } = await import(`${REF}/src/shared/chat-card-context.ts`);

const cases = JSON.parse(readFileSync(process.argv[2]!, "utf8"), (_key, value) =>
  value && typeof value === "object" && Array.isArray(value.$repeat) ? String(value.$repeat[0]).repeat(value.$repeat[1]) : value) as any[];

const out = cases.map((c) => {
  try {
    const w = c.words;
    const ref = w ? {
      ...(w.cardId !== undefined ? { cardId: w.cardId } : {}), channel: w.channel, at: new Date(w.atMs).toISOString(),
      ...(w.draftSha256 !== undefined ? { draftSha256: w.draftSha256 } : {}), ...(w.draftTo !== undefined ? { draftTo: w.draftTo } : {}),
      ...(w.ok ? { ok: true as const } : {}), ...(w.choice ? { choice: w.choice } : {}),
    } : null;
    const x = c.context;
    const context = x ? cardContextFrom({ id: x.id, kind: x.kind, title: x.title, body: x.body, tasks: x.tasks }) : null;
    const content = c.content ?? "hello";
    if (ref) {
      if (context && ref.cardId?.toLowerCase() !== context.cardId.toLowerCase()) throw new Error("A card's block rides only with the user's words on that card");
      return { ok: true, text: encodeCardContext(encodeUserWords(content, ref), context) };
    }
    return { ok: true, text: encodeCardContext(content, context) };
  } catch (e) {
    return { ok: false, error: (e as Error).message };
  }
});
process.stdout.write(`${JSON.stringify(out, null, 1)}\n`, () => process.exit(0));
