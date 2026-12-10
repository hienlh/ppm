/**
 * A chat's title as the user sees it: the one they set (`session_titles`), else the one the chat
 * was created with or its provider gave it, else null. The same order the cards' own lookups use.
 */
import { getSessionTitle } from "./db.service.ts";
import { chatService } from "./chat.service.ts";

export function sessionDisplayTitle(sessionId: string): string | null {
  return getSessionTitle(sessionId)?.trim() || chatService.getSession(sessionId)?.title?.trim() || null;
}
