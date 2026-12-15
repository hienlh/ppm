/**
 * The next-step box under the last answer (ppm/155, `src/shared/next-step.ts`): what the browser keeps of it, read from
 * the server's `next_step` event or the greeting's `nextStep`, and the rules that decide when it shows.
 */
import { NEXT_STEP_LIMITS } from "../../shared/next-step";
import { isSuggestionStale } from "./next-message-suggestion";

export interface NextStepBox {
  id: string;
  turnId?: string;
  /** Two or three sentences on what is now true; empty when the fallback filled the box. */
  recap: string;
  ask: string;
  /** One to three labels; the first is the AI's recommendation. */
  replies: string[];
  source: "tool" | "fallback";
}

const line = (v: unknown, max: number): string | null => {
  if (typeof v !== "string") return null;
  const t = v.trim();
  return t && !t.includes("\n") && t.length <= max ? t : null;
};

/** The wire's box, checked: anything that is not a box with a question and at least one reply is none. */
export function nextStepFromWire(raw: unknown): NextStepBox | null {
  if (!raw || typeof raw !== "object") return null;
  const r = raw as Record<string, unknown>;
  if (typeof r.id !== "string" || !r.id) return null;
  const ask = line(r.ask, NEXT_STEP_LIMITS.ask);
  if (!ask || !Array.isArray(r.replies)) return null;
  const replies = r.replies
    .map((x) => line(x, NEXT_STEP_LIMITS.reply))
    .filter((x): x is string => x !== null)
    .slice(0, NEXT_STEP_LIMITS.replies);
  if (replies.length === 0) return null;
  const recap = typeof r.recap === "string" ? r.recap.trim().slice(0, NEXT_STEP_LIMITS.recap) : "";
  return {
    id: r.id,
    ...(typeof r.turnId === "string" && { turnId: r.turnId }),
    recap,
    ask,
    replies,
    source: r.source === "fallback" ? "fallback" : "tool",
  };
}

/** A box for a turn this socket already saw superseded is out of date (the suggestions' rule). */
export function nextStepFromEvent(raw: unknown, seenTurnIds: readonly string[]): NextStepBox | null {
  const box = nextStepFromWire(raw);
  return box && !isSuggestionStale(box.turnId, seenTurnIds) ? box : null;
}

/** The box to draw: only while the chat is idle and nothing else (a draft being sent, an override) holds the composer. */
export function nextStepToShow(o: { box: NextStepBox | null; idle: boolean; disabled: boolean }): NextStepBox | null {
  return o.box && o.idle && !o.disabled ? o.box : null;
}

/**
 * Whether a key press in the composer presses the box's first reply: Ctrl+Enter (⌘+Enter on a Mac) with nothing typed.
 * With a draft, the keys keep whatever they did before.
 */
export function pressesFirstReply(e: { key: string; ctrlKey: boolean; metaKey: boolean; shiftKey: boolean; altKey: boolean; isComposing?: boolean }, composerText: string): boolean {
  if (e.key !== "Enter" || e.shiftKey || e.altKey || e.isComposing) return false;
  if (!(e.ctrlKey || e.metaKey)) return false;
  return composerText.trim() === "";
}
