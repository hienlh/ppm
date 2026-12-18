/**
 * The block PPM appends to the PPM Assistant's wake message when manager chats' AIs wrote to it
 * (`ppm-server/src/ai_messages`): a header line the Assistant reads, then one JSON line
 * `{"version":1,"messages":[…]}`, between `<ppm-ai-messages-v1>` tags at the very end.
 *
 * The browser only reads it, to draw one compact row per message instead of the raw block. A block
 * that is not at the end, or whose JSON is not what the server writes, is not decoded and the
 * caller shows the text as it came: this never throws.
 */
import { isObj } from "./ppm-tool-summary-types";

export const AI_MESSAGES_BLOCK_START = "\n\n<ppm-ai-messages-v1>\n";
export const AI_MESSAGES_BLOCK_END = "\n</ppm-ai-messages-v1>";
const MAX_MESSAGES = 50;

export interface AiMessageRow {
  id: string;
  fromProject: string;
  fromTitle: string;
  fromSession?: string;
  /** Epoch ms the message was written. */
  at?: number;
  urgent: boolean;
  about: { card?: string; task?: string; chat?: string } | null;
  /** `blocked_card`: written as the `needs` of a blocked card, not by the tool. */
  via: "tool" | "blocked_card";
  text: string;
}

const optStr = (v: unknown): string | undefined => (typeof v === "string" && v ? v : undefined);

function rowOf(v: unknown): AiMessageRow | null {
  if (!isObj(v) || typeof v.text !== "string" || typeof v.fromTitle !== "string") return null;
  const about = isObj(v.about)
    ? { card: optStr(v.about.card), task: optStr(v.about.task), chat: optStr(v.about.chat) }
    : null;
  return {
    id: optStr(v.id) ?? "",
    fromProject: optStr(v.fromProject) ?? "",
    fromTitle: v.fromTitle,
    fromSession: optStr(v.fromSession),
    at: typeof v.at === "number" && Number.isFinite(v.at) ? v.at : undefined,
    urgent: v.urgent === true,
    about,
    via: v.via === "blocked_card" ? "blocked_card" : "tool",
    text: v.text,
  };
}

/**
 * Splits a trailing AI-messages block off `content`: the text before it and its rows. `rows` is null
 * (and `content` unchanged) when there is no block or it cannot be read.
 */
export function decodeAiMessagesBlock(content: string): { content: string; rows: AiMessageRow[] | null } {
  if (!content.endsWith(AI_MESSAGES_BLOCK_END)) return { content, rows: null };
  const start = content.lastIndexOf(AI_MESSAGES_BLOCK_START);
  if (start < 0) return { content, rows: null };
  const inner = content.slice(start + AI_MESSAGES_BLOCK_START.length, content.length - AI_MESSAGES_BLOCK_END.length);
  const jsonAt = inner.lastIndexOf("\n{");
  const json = jsonAt >= 0 ? inner.slice(jsonAt + 1) : inner.startsWith("{") ? inner : "";
  try {
    const parsed: unknown = JSON.parse(json);
    if (!isObj(parsed) || parsed.version !== 1 || !Array.isArray(parsed.messages)) return { content, rows: null };
    const rows = parsed.messages.slice(0, MAX_MESSAGES).map(rowOf).filter((r): r is AiMessageRow => r !== null);
    return rows.length ? { content: content.slice(0, start), rows } : { content, rows: null };
  } catch {
    return { content, rows: null };
  }
}

/** The first non-blank line of a message, at most `max` characters. */
export function firstMessageLine(text: string, max = 100): string {
  const line = text.split("\n").find((l) => l.trim())?.trim() ?? "";
  return line.length > max ? `${line.slice(0, max - 1)}…` : line;
}
