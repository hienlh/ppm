/**
 * List prices for charging a suggestion against the daily cap when the provider does not report
 * what a call cost (Codex reports tokens only). Claude's one-shot reports `costUsd` and is charged
 * that instead. An unknown model is priced high on purpose: overcounting stops suggestions early,
 * undercounting would let them spend past the cap.
 */

/** US dollars per million tokens: [input, output]. */
const PRICES: Record<string, readonly [number, number]> = {
  "claude-haiku-5-5": [0.1, 0.5],
  "claude-haiku-4-5": [1, 5],
  "claude-sonnet-5-5": [2, 10],
  "claude-sonnet-5": [2, 10],
  "claude-opus-5-5": [4, 20],
  "claude-opus-5": [5, 25],
};
const UNKNOWN: readonly [number, number] = [2.5, 15];

export function estimateUsd(model: string, inputTokens: number, outputTokens: number): number {
  const [inPrice, outPrice] = PRICES[model] ?? UNKNOWN;
  return (Math.max(0, inputTokens) * inPrice + Math.max(0, outputTokens) * outPrice) / 1_000_000;
}

/**
 * The cheapest-looking model of a provider's list, for the fallback when no Claude account can
 * answer: names that say "nano", then "mini", then "lite/flash/small/spark", else the provider's
 * own default. Null when the list is empty.
 */
export function cheapModelOf(models: ReadonlyArray<{ value: string; isDefault?: boolean }>): string | null {
  if (!models.length) return null;
  for (const re of [/nano/i, /mini/i, /lite|flash|small|spark|haiku/i]) {
    const hit = models.find((m) => re.test(m.value));
    if (hit) return hit.value;
  }
  return (models.find((m) => m.isDefault) ?? models[0]!).value;
}
