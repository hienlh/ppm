/**
 * Turns a model's answer into a suggestion worth showing, or nothing. Every rejection has a reason
 * so the eval and the trace can say why a turn got no suggestion.
 *
 * The rules mirror the prompt's: one line a person would type, not code, not a question, not the
 * assistant talking, not praise. A suggestion that contains a held vault value or anything shaped
 * like a secret is dropped whole — the scrubber's `[vault:name]` replacement is no message to offer.
 */
import { SECRET_RULES } from "../../shared/log-redact.ts";
import { SUGGESTION_LIMITS } from "../../shared/next-message-suggestions.ts";

export type SuggestionRejection =
  | "empty" | "code" | "multi-line" | "question" | "assistant-voice" | "evaluative"
  | "placeholder" | "too-long" | "secret" | "markup";

export type CleanResult = { ok: true; text: string } | { ok: false; reason: SuggestionRejection };

// `\b` only knows ASCII letters, so the Vietnamese phrases end at a space, punctuation or the end.
const VI_END = String.raw`(?=[\s,.!:;]|$)`;
const AI_VOICE = new RegExp(String.raw`^(?:i(?:'ll| will| can| would|'m going to| have| 've)\b|let me\b|here(?:'s| is| are)\b|sure\b|certainly\b|of course\b|okay,? i\b|great,? i\b|(?:tôi sẽ|để tôi|dưới đây|đây là|mình sẽ|em sẽ|vâng|dạ)${VI_END})`, "i");
const EVALUATIVE = new RegExp(String.raw`^(?:thanks?\b|thank you\b|thx\b|looks? good\b|lgtm\b|great\b|perfect\b|nice\b|awesome\b|good job\b|well done\b|(?:cảm ơn|cám ơn|tốt lắm|hay quá|tuyệt|ok cảm ơn)${VI_END})`, "i");
const PLACEHOLDER = /^(?:none|nothing|n\/a|null|no suggestion|no message|\(.*\)|_\(.*\)_|-+|\.\.\.|…)$/i;

/** The text inside <next>…</next> when present; otherwise the answer as given. */
function unwrap(raw: string): { text: string; tagged: boolean } {
  const m = raw.match(/<next>([\s\S]*?)<\/next>/i);
  if (m) return { text: m[1]!, tagged: true };
  return { text: raw, tagged: false };
}

function countWords(s: string): number {
  return s.split(/\s+/).filter(Boolean).length;
}

export function cleanSuggestion(raw: string, opts: { containsHeldSecret?: (text: string) => boolean } = {}): CleanResult {
  const { text: inner } = unwrap(raw ?? "");
  if (/```/.test(inner)) return { ok: false, reason: "code" };
  let text = inner.trim();
  if (!text) return { ok: false, reason: "empty" };
  if (/\n/.test(text)) return { ok: false, reason: "multi-line" };
  // Quotes the model put around the whole message are not part of it; a backtick is (`ppm pull`).
  const quoted = text.match(/^(["'“‘])([\s\S]*)(["'”’])$/);
  if (quoted && (quoted[1] === quoted[3] || (quoted[1] === "“" && quoted[3] === "”") || (quoted[1] === "‘" && quoted[3] === "’"))) {
    text = quoted[2]!.trim();
  }
  if (!text) return { ok: false, reason: "empty" };
  if (PLACEHOLDER.test(text)) return { ok: false, reason: "placeholder" };
  if (/<\/?[a-z][\w-]*[^>]*>/i.test(text)) return { ok: false, reason: "markup" };
  if (/[?？]\s*$/.test(text)) return { ok: false, reason: "question" };
  if (AI_VOICE.test(text)) return { ok: false, reason: "assistant-voice" };
  if (EVALUATIVE.test(text) && countWords(text) <= 4) return { ok: false, reason: "evaluative" };
  // A line that reads as code rather than words: an assignment, a call ending the line, braces.
  if (/[{};]\s*$|^\s*(?:const|let|var|import|export|function|def|class|return)\b|=>/.test(text)) return { ok: false, reason: "code" };
  if (text.length > SUGGESTION_LIMITS.maxChars || countWords(text) > 25) return { ok: false, reason: "too-long" };
  for (const re of [...SECRET_RULES.shaped, ...SECRET_RULES.named]) {
    re.lastIndex = 0;
    if (re.test(text)) { re.lastIndex = 0; return { ok: false, reason: "secret" }; }
  }
  if (/\[vault:[^\]]*\]/i.test(text) || opts.containsHeldSecret?.(text)) return { ok: false, reason: "secret" };
  return { ok: true, text };
}
