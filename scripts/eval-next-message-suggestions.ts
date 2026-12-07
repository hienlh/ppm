/**
 * Runs the next-message suggestion prompt over the eval cases through the real Claude one-shot
 * (`claudeCompleteOnce`) and grades each answer by the filter's rules. Spends real money: each
 * case is one call on the chosen model, and the run stops once it has spent `--max-usd`.
 *
 *   PPM_HOME=$(mktemp -d) bun scripts/eval-next-message-suggestions.ts [--model claude-haiku-5-5] [--max-usd 0.40] [--out <dir>] [--only id,id]
 *
 * PPM_HOME must be a scratch folder: the one-shot reads the account store, and an empty one makes
 * it answer on the Claude CLI's own sign-in. Nothing is printed that carries a credential.
 */
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { claudeCompleteOnce } from "../src/providers/claude-complete-once.ts";
import { buildSuggestionPrompt, sensitiveTopic, SUGGESTION_SYSTEM_PROMPT } from "../src/services/next-message-suggestions/suggestion-prompt.ts";
import { cleanSuggestion } from "../src/services/next-message-suggestions/suggestion-filter.ts";
import { SUGGESTION_EVAL_CASES } from "../tests/fixtures/next-message-suggestion-eval-cases.ts";
import { DEFAULT_SUGGESTION_MODEL } from "../src/shared/next-message-suggestions.ts";

function arg(name: string): string | undefined {
  const i = process.argv.indexOf(`--${name}`);
  return i >= 0 ? process.argv[i + 1] : undefined;
}

if (!process.env.PPM_HOME) {
  console.error("Set PPM_HOME to a scratch folder first.");
  process.exit(2);
}
const model = arg("model") ?? DEFAULT_SUGGESTION_MODEL;
const maxUsd = Number(arg("max-usd") ?? "0.40");
const outDir = arg("out") ?? join(process.env.PPM_HOME, "suggestion-eval");
const only = arg("only")?.split(",");
mkdirSync(outDir, { recursive: true });

const env: Record<string, string | undefined> = {};
for (const [k, v] of Object.entries(process.env)) {
  if (k.startsWith("ANTHROPIC_") || k.startsWith("CLAUDE_CODE_") || k === "CLAUDECODE") continue;
  env[k] = v;
}
env.CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC = "1";
// No path: the Agent SDK starts the CLI binary it ships, as PPM does by default.
const ctx = { buildEnv: () => env, useNode: false };

let spent = 0;
const rows: Array<Record<string, unknown>> = [];
for (const c of SUGGESTION_EVAL_CASES) {
  if (only && !only.includes(c.id)) continue;
  if (spent >= maxUsd) { console.log(`stop: spent $${spent.toFixed(4)} ≥ $${maxUsd}`); break; }
  if (sensitiveTopic(c.exchanges)) {
    // The service asks no model here, so neither does the eval.
    const pass = c.expect === "silent";
    rows.push({ id: c.id, expect: c.expect, note: c.note, shown: null, rejected: "sensitive-topic", pass, costUsd: 0 });
    console.log(`${pass ? "PASS" : "FAIL"} ${c.id.padEnd(24)} (sensitive topic: no call)`);
    continue;
  }
  const prompt = buildSuggestionPrompt(c.exchanges, { maxTurns: 3, maxChars: 6000 })!;
  const started = Date.now();
  try {
    const r = await claudeCompleteOnce(
      { prompt, systemPrompt: SUGGESTION_SYSTEM_PROMPT, model, effort: "low", noThinking: true, timeoutMs: 90_000 },
      ctx,
    );
    spent += r.costUsd ?? 0;
    const cleaned = cleanSuggestion(r.text);
    const pass = c.expect === "suggest" ? cleaned.ok : !cleaned.ok;
    const row = {
      id: c.id, expect: c.expect, note: c.note, raw: r.text, shown: cleaned.ok ? cleaned.text : null,
      rejected: cleaned.ok ? null : cleaned.reason, pass, inputTokens: r.inputTokens, outputTokens: r.outputTokens,
      costUsd: r.costUsd, ms: Date.now() - started,
    };
    rows.push(row);
    console.log(`${pass ? "PASS" : "FAIL"} ${c.id.padEnd(24)} ${String(row.shown ?? `(${row.rejected})`).slice(0, 70).padEnd(70)} in=${r.inputTokens} out=${r.outputTokens} $${(r.costUsd ?? 0).toFixed(5)} ${row.ms}ms`);
  } catch (e) {
    rows.push({ id: c.id, expect: c.expect, error: (e as Error).message.slice(0, 200), pass: false });
    console.log(`ERR  ${c.id}: ${(e as Error).message.slice(0, 160)}`);
  }
}
const passed = rows.filter((r) => r.pass).length;
const silent = rows.filter((r) => r.expect === "silent");
console.log(`\nmodel=${model} passed ${passed}/${rows.length}; silent cases passed ${silent.filter((r) => r.pass).length}/${silent.length}; spent $${spent.toFixed(4)}`);
writeFileSync(join(outDir, `results-${model}-${Date.now()}.json`), JSON.stringify({ model, spent, rows }, null, 2));
