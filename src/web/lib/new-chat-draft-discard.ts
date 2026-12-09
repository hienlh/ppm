import { api, projectUrl } from "./api-client";
import { newChatDraftId } from "../../shared/new-chat-draft";

/** Tab types whose body is a chat composer (`ChatTab`), and so may hold a new-chat draft. */
const CHAT_HOSTING_TABS = new Set(["chat", "design", "assistant"]);

interface ClosedTab {
  id: string;
  type: string;
  metadata?: Record<string, unknown>;
}

/** The browser tab's own copy of a chat draft (`use-draft.ts`), kept across a recovery reload. */
export function chatDraftStorageKey(projectName: string, tabId: string | null, sessionId: string | null): string {
  return `ppm-chat-draft:${JSON.stringify([projectName, tabId, sessionId ?? "__new__"])}`;
}

/**
 * Closing a chat tab ends the draft it kept before it had a session (`__new__:<tabId>`):
 * nothing can open that tab id again. A conversation's own draft is left alone, since
 * Reopen Closed Chat or the history list brings the conversation back.
 */
export function discardNewChatDraft(tab: ClosedTab | undefined): void {
  if (!tab || !CHAT_HOSTING_TABS.has(tab.type)) return;
  const projectName = typeof tab.metadata?.projectName === "string" ? tab.metadata.projectName : "";
  if (!projectName) return;
  try { sessionStorage.removeItem(chatDraftStorageKey(projectName, tab.id, null)); } catch { /* Storage unavailable. */ }
  api.del(`${projectUrl(projectName)}/chat/drafts/${encodeURIComponent(newChatDraftId(tab.id))}`).catch(() => {});
}
