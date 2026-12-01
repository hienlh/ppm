// Runs `forwardUserWords` (b22b8718 at ~/Projects/ppm) against a fake environment and prints, per case, what it answered and
// everything it asked of the environment: the words handed to the chat, the images written or discarded, the pair-count reset,
// the trace entry, the note to the main session and the message to the Assistant.
// Usage: PPM_HOME=$(mktemp -d) bun forward-trace.ts forward-traces/forward.json > forward-traces/forward.golden.json
// The Rust forward (ppm-server/src/assistant/card_forward.rs, `the_forward_matches_the_pinned_one`) replays the same cases.
// A string written as {"$repeat": ["ab ", 3]} stands for "ab ab ab ".
import { readFileSync } from "node:fs";

const REF = "/home/thawngho/Projects/ppm";
await import(`${REF}/tests/test-setup.ts`);
const { forwardUserWords } = await import(`${REF}/src/services/assistant-cards/forward-verbatim.ts`);

const cases = JSON.parse(readFileSync(process.argv[2]!, "utf8"), (_key, value) =>
  value && typeof value === "object" && Array.isArray(value.$repeat) ? String(value.$repeat[0]).repeat(value.$repeat[1]) : value) as any[];

const out: any[] = [];
for (const c of cases) {
  const calls: any[] = [];
  const e = c.env ?? {};
  const env: any = {
    now: () => c.now ?? 1796119200000,
    managerTarget: (card: any) => { calls.push({ managerTarget: card.id }); return e.target === undefined ? { sessionId: "mgr-1", providerId: "claude", projectName: "ppm", projectPath: "/work/ppm" } : e.target; },
    deliverUserWords: async (input: any) => {
      calls.push({ deliver: { ...input, images: input.images?.map((i: any) => ({ path: i.path, mediaType: i.mediaType })) } });
      if (e.deliverThrows) throw new Error(e.deliverThrows);
      return e.deliver ?? { ok: true, content: "x", sessionId: "mgr-1", delivered: "inserted", clientMessageId: input.clientMessageId };
    },
    sendToAssistant: async (text: string, card: any, images: any) => {
      calls.push({ assistant: { text, card: card?.id ?? null, images: images?.map((i: any) => i.mediaType) ?? null } });
      return e.assistant ?? { ok: true };
    },
    userWrote: (s: string) => calls.push({ userWrote: s }),
    mainSession: () => (e.main === undefined ? "main-1" : e.main),
    note: (s: string, line: string) => calls.push({ note: { session: s, line } }),
    trace: (s: string, p: string, payload: any) => calls.push({ trace: { session: s, provider: p, payload } }),
    writeImages: (images: any[]) => {
      if (e.writeFails) throw new Error(e.writeFails);
      return images.map((i, n) => ({ data: i.data, mediaType: i.mediaType, path: `/up/card-${n}.png` }));
    },
    discardImages: (paths: string[]) => calls.push({ discard: paths }),
  };
  const how = { supersede: false, ...c.how, images: c.how?.images?.map((i: any) => ({ ...i, bytes: Buffer.from(i.data, "base64") })) };
  let result: any;
  try {
    result = await forwardUserWords(c.card, c.text, how, env);
  } catch (err) {
    result = { threw: (err as Error).message };
  }
  // The client id is chosen at random; the trace shows only that it is a card id and that the same one came back.
  const text = JSON.stringify({ name: c.name, result, calls });
  out.push(JSON.parse(text.replace(/card-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, "card-<id>")));
}
process.stdout.write(`${JSON.stringify(out, null, 1)}\n`, () => process.exit(0));
