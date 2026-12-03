// Runs the card formatter corpus through the pinned TypeScript service (76b70b9d1 at ~/Projects/ppm) and prints what it says:
// `cardOkOffered`, the Telegram copy of a card at both detail levels (`formatManagerCard`), the line under a finished card,
// and the pure helpers the Rust port must agree with (secret hiding with its count, hidden characters, file sizes).
// Usage: PPM_HOME=$(mktemp -d) bun card-format-trace.ts card-format-traces/<name>.json > card-format-traces/<name>.golden.json
// The Rust formatter (ppm-server/src/assistant/telegram/card_format.rs) replays the same scenario and must print the same.
// A string written as {"$repeat": ["ab ", 3]} stands for "ab ab ab ", so the long cases stay readable.
import { readFileSync } from "node:fs";

const REF = "/home/thawngho/Projects/ppm";
await import(`${REF}/tests/test-setup.ts`);
const { cardOkOffered } = await import(`${REF}/src/services/assistant-cards/card-ok-rule.ts`);
const { formatManagerCard, cardEndLine } = await import(`${REF}/src/services/assistant-telegram/assistant-telegram-card-kinds.ts`);
const { redactSecretsForTelegram } = await import(`${REF}/src/services/telegram/telegram-html-format.ts`);
const { escapeHiddenCharacters } = await import(`${REF}/src/shared/reveal-hidden-characters.ts`);
const { formatFileSize } = await import(`${REF}/src/shared/card-files.ts`);

const scenario = JSON.parse(readFileSync(process.argv[2]!, "utf8"), (_key, value) =>
  value && typeof value === "object" && Array.isArray(value.$repeat) ? String(value.$repeat[0]).repeat(value.$repeat[1]) : value);

const out: Record<string, unknown[]> = { cards: [], texts: [], sizes: [], ends: [] };
for (const [i, input] of (scenario.cards ?? []).entries()) {
  const { fileLinkBase, ...card } = input;
  const candidate = { projectName: null, provenance: null, status: "open", answer: null, ...card };
  const okOffered = cardOkOffered(candidate);
  const shown = { ...candidate, okOffered, ...(fileLinkBase ? { fileLinkBase } : {}) };
  out.cards!.push({ i, name: input.name ?? null, okOffered, full: formatManagerCard(shown, "full"), title: formatManagerCard(shown, "title") });
}
for (const text of scenario.texts ?? []) out.texts!.push({ text, redacted: redactSecretsForTelegram(text), revealed: escapeHiddenCharacters(text) });
for (const bytes of scenario.sizes ?? []) out.sizes!.push({ bytes, text: formatFileSize(bytes) });
for (const card of scenario.ends ?? []) out.ends!.push(cardEndLine({ answer: null, ...card }));
console.log(JSON.stringify(out, null, 1));
process.exit(0);
