// Runs the wake-context corpus through the pinned TypeScript renderer (b22b8718 at ~/Projects/ppm: `wakeContextEntry` in
// wake-news-text.ts with watch-event-text.ts, restart-news-text.ts and reveal-hidden-characters.ts) and prints each case's entry.
// The Rust port (ppm-server/src/assistant/wake_context.rs, replayed by wake_context_golden.rs) renders the same cases and must
// print the same text, character for character.
// Usage: PPM_HOME=$(mktemp -d) bun wake-context-trace.ts wake-context-traces/<name>.json > wake-context-traces/<name>.golden.json
// Two shorthands keep the long cases readable, both expanded here and in the Rust replay:
//   {"$repeat": ["ab ", 3]}            stands for "ab ab ab "
//   {"$each": [3, {"id": "c{i}"}]}     stands for three copies of the template, "{i}" in a string replaced by 0, 1, 2 and the
//                                      string "$i" alone by the number
import { readFileSync } from "node:fs";

const REF = "/home/thawngho/Projects/ppm";
const { wakeContextEntry } = await import(`${REF}/src/services/assistant-wake/wake-news-text.ts`);

function fill(template: unknown, i: number): unknown {
  if (typeof template === "string") return template === "$i" ? i : template.replaceAll("{i}", String(i));
  if (Array.isArray(template)) return template.map((t) => fill(t, i));
  if (template && typeof template === "object") return Object.fromEntries(Object.entries(template).map(([k, v]) => [k, fill(v, i)]));
  return template;
}

const scenario = JSON.parse(readFileSync(process.argv[2]!, "utf8"), (_key, value) => {
  if (value && typeof value === "object" && Array.isArray(value.$repeat)) return String(value.$repeat[0]).repeat(value.$repeat[1]);
  if (value && typeof value === "object" && Array.isArray(value.$each)) return Array.from({ length: value.$each[0] }, (_, i) => fill(value.$each[1], i));
  return value;
});

const cases = (scenario.cases as Array<{ name: string; watch?: unknown[]; news?: unknown[] }>).map((c) => ({
  name: c.name,
  entry: wakeContextEntry(c.watch as never, c.news as never) ?? null,
}));
console.log(JSON.stringify({ cases }, null, 1));
