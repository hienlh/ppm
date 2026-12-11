/**
 * Next-message suggestions: after a turn the person typed, PPM offers the message it expects them
 * to send next — ghost text in the composer (Tab or → to take it), a chip on a phone, a button on
 * Telegram. One path for every provider: a one-shot call (`completeOnce`) on a cheap model, so
 * the rules below (who started the turn, the daily cap) decide what is spent, not just what is
 * shown.
 *
 * Claude's own suggestions (`promptSuggestions` in the Agent SDK) are an opt-in alternative for
 * Claude chats only. They are read once when the CLI starts and cannot be switched off for a turn
 * (`apply_flag_settings { promptSuggestionEnabled: false }` is acknowledged and ignored — measured
 * against CLI 2.1.322), so every turn of such a chat pays for one, automated turns included, and
 * the daily cap cannot stop them.
 */

export interface NextMessageSuggestionSettings {
  enabled: boolean;
  /** The provider the one-shot runs on; "claude" unless changed. */
  provider: string;
  /** The model that provider answers on. */
  model: string;
  /** Claude chats use Claude's own suggestion instead of the one-shot (see the module note). */
  claude_native: boolean;
  /** Exchanges (one person message + one answer) given to the model, newest last. */
  context_turns: number;
  /** Characters of conversation given to the model, all exchanges together. */
  context_chars: number;
  /** List-price US dollars the one-shot may spend per local day; 0 means no suggestions. */
  daily_budget_usd: number;
  /** A button under the Assistant's answer on Telegram. */
  telegram: boolean;
}

export const DEFAULT_SUGGESTION_MODEL = "claude-haiku-5-5";

export const DEFAULT_NEXT_MESSAGE_SUGGESTIONS: NextMessageSuggestionSettings = {
  enabled: false,
  provider: "claude",
  model: DEFAULT_SUGGESTION_MODEL,
  claude_native: false,
  context_turns: 3,
  context_chars: 6000,
  daily_budget_usd: 0.5,
  telegram: true,
};

export const SUGGESTION_LIMITS = {
  context_turns: { min: 1, max: 6 },
  context_chars: { min: 1000, max: 20000 },
  daily_budget_usd: { min: 0, max: 20 },
  /** The longest suggestion shown; a longer answer is not a message someone was about to type. */
  maxChars: 160,
} as const;

function clamp(n: unknown, lo: number, hi: number, fallback: number): number {
  return typeof n === "number" && Number.isFinite(n) ? Math.min(hi, Math.max(lo, n)) : fallback;
}

function nonEmpty(s: unknown, fallback: string): string {
  return typeof s === "string" && s.trim() ? s.trim() : fallback;
}

/** Stored settings (any shape) → a complete, clamped settings object. */
export function resolveSuggestionSettings(raw: unknown): NextMessageSuggestionSettings {
  const r = (raw && typeof raw === "object" ? raw : {}) as Partial<Record<keyof NextMessageSuggestionSettings, unknown>>;
  const d = DEFAULT_NEXT_MESSAGE_SUGGESTIONS;
  return {
    enabled: r.enabled === true,
    provider: nonEmpty(r.provider, d.provider),
    model: nonEmpty(r.model, d.model),
    claude_native: r.claude_native === true,
    context_turns: Math.round(clamp(r.context_turns, SUGGESTION_LIMITS.context_turns.min, SUGGESTION_LIMITS.context_turns.max, d.context_turns)),
    context_chars: Math.round(clamp(r.context_chars, SUGGESTION_LIMITS.context_chars.min, SUGGESTION_LIMITS.context_chars.max, d.context_chars)),
    daily_budget_usd: clamp(r.daily_budget_usd, SUGGESTION_LIMITS.daily_budget_usd.min, SUGGESTION_LIMITS.daily_budget_usd.max, d.daily_budget_usd),
    telegram: r.telegram !== false,
  };
}

/** What a PUT may change, checked field by field; an unknown field or a wrong type is an error. */
export function validateSuggestionSettingsPatch(body: unknown): { ok: true; patch: Partial<NextMessageSuggestionSettings> } | { ok: false; error: string } {
  if (!body || typeof body !== "object" || Array.isArray(body)) return { ok: false, error: "Expected an object" };
  const patch: Partial<NextMessageSuggestionSettings> = {};
  const kinds: Record<keyof NextMessageSuggestionSettings, "boolean" | "string" | "number"> = {
    enabled: "boolean", provider: "string", model: "string", claude_native: "boolean",
    context_turns: "number", context_chars: "number", daily_budget_usd: "number", telegram: "boolean",
  };
  for (const [key, value] of Object.entries(body)) {
    const kind = kinds[key as keyof NextMessageSuggestionSettings];
    if (!kind) return { ok: false, error: `Unknown setting: ${key}` };
    if (typeof value !== kind || (kind === "number" && !Number.isFinite(value as number))) return { ok: false, error: `${key} must be a ${kind}` };
    if (kind === "string" && !(value as string).trim()) return { ok: false, error: `${key} must not be empty` };
    (patch as Record<string, unknown>)[key] = kind === "string" ? (value as string).trim() : value;
  }
  return { ok: true, patch };
}

/** Server → browser: the suggestion for the turn that just ended. */
export interface NextMessageSuggestionEvent {
  type: "next_message_suggestion";
  sessionId: string;
  /** Matches the suggestion to what the browser shows; feedback names it. */
  id: string;
  /** The turn it follows; a browser that has seen a newer turn drops it. */
  turnId?: string;
  text: string;
}

/** Server → browser: the suggestion on screen no longer applies (a new message, a new turn). */
export interface NextMessageSuggestionClearedEvent {
  type: "next_message_suggestion_cleared";
  sessionId: string;
  id: string;
}

/** Browser → server: what became of a suggestion, for the back-off. */
export interface SuggestionFeedbackMessage {
  type: "suggestion_feedback";
  id: string;
  action: "used" | "dismissed";
}

/** Server-side reasons a turn got no suggestion, for the trace and the tests. */
export type SuggestionSkipReason =
  | "disabled" | "not-done" | "cancelled" | "still-running" | "card" | "background-work"
  | "not-a-person" | "plan-mode" | "design" | "vault" | "budget" | "backoff" | "memory"
  | "no-context" | "no-provider" | "native" | "superseded" | "empty" | "filtered" | "error";
