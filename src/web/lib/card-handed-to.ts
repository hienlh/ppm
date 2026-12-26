/**
 * Where a manager's report card went, as the card's payload says (`payload.handedTo`, written by
 * the server when it filed the card): to the PPM Assistant (maybe for a project), straight to a
 * project's manager chat, or nowhere. Read defensively: the payload is stored JSON, so an odd or
 * missing value gives no chip instead of a broken card.
 *
 * Also says whether a budget card is a pause between two AI chats (`payload.aiPair`), so its label
 * is not the Assistant's own messaging pause.
 */
import { isObj, oneLine, str } from "./ppm-tool-summary-types";

/** The chip's text for a card payload, or null when the card says nothing about it. */
export function handedToLabel(payload: unknown, assistantName = "the Assistant"): string | null {
  const h = isObj(payload) && isObj(payload.handedTo) ? payload.handedTo : null;
  if (!h) return null;
  if (h.state === "not_handed") {
    const reason = str(h.reason);
    return reason ? `Not handed: ${oneLine(reason, 80)}` : "Not handed";
  }
  if (h.state !== "handed") return null;
  const project = str(h.project);
  if (h.kind === "manager") return project ? `Handed to ${oneLine(project, 40)}'s manager` : "Handed to a manager";
  if (h.kind === "assistant") return project ? `Handed to ${assistantName} for ${oneLine(project, 40)}` : `Handed to ${assistantName}`;
  return null;
}

/** Whether a budget card is a pause between two AI chats. */
export function isAiPairPause(payload: unknown): boolean {
  return isObj(payload) && isObj(payload.aiPair);
}

/** One message PPM refused while two AI chats were paused, as the pause card keeps it. */
export interface AiPairHeld { title: string; text: string }

/** The messages held on a pause card (at most what the server kept) and how many more were left off. */
export function aiPairHeld(payload: unknown): { held: AiPairHeld[]; more: number } {
  const pair = isObj(payload) && isObj(payload.aiPair) ? payload.aiPair : null;
  if (!pair) return { held: [], more: 0 };
  const held = (Array.isArray(pair.held) ? pair.held : [])
    .filter(isObj)
    .map((h) => ({ title: oneLine(str(h.title) ?? "AI chat", 60), text: str(h.text) ?? "" }))
    .filter((h) => h.text !== "");
  const more = typeof pair.heldMore === "number" && pair.heldMore > 0 ? Math.floor(pair.heldMore) : 0;
  return { held, more };
}
