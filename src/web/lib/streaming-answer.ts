/**
 * The answer a chat's live stream is writing into.
 *
 * Only the answer the stream itself drew (or a reconnect replay rebuilt) carries the `streaming-` id, and only that one
 * may take the stream's next text, its end, a Stop or an error. Every other assistant message is an answer of an earlier
 * turn: one the stream finished (`final-…`) or one read back from the transcript (its own id). A turn the CLI opens by
 * itself, to answer a background task's end, has no user message in front of it, so the last message on screen can be
 * the previous turn's answer, and the phase cannot tell them apart: such a turn may stream thinking or a tool before the
 * server says the chat is working.
 */
import type { ChatMessage } from "../../types/chat";

export const STREAMING_ANSWER_PREFIX = "streaming-";

export function isStreamingAnswer(message: Pick<ChatMessage, "id" | "role"> | undefined): boolean {
  return message?.role === "assistant" && message.id.startsWith(STREAMING_ANSWER_PREFIX);
}
