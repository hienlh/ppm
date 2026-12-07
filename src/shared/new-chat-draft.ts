/**
 * Where a chat tab with no session yet keeps its draft in `chat_drafts`.
 *
 * Each tab has a draft of its own, `__new__:<tabId>`: two new chat tabs of one project used
 * to share the single `__new__` row, so text typed in one appeared in the other. The tab id
 * is in the saved layout, so a reload finds the same draft; closing the tab deletes it.
 * Plain `__new__` is left only for a caller with no tab id, and as rows written before this
 * change, which `deleteOrphaned` removes.
 */
export const NEW_CHAT_DRAFT_ID = "__new__";
export const NEW_CHAT_DRAFT_PREFIX = "__new__:";

export function newChatDraftId(tabId?: string | null): string {
  return tabId ? `${NEW_CHAT_DRAFT_PREFIX}${tabId}` : NEW_CHAT_DRAFT_ID;
}

/** True for the draft of a tab that has no session yet, whichever form. */
export function isNewChatDraftId(id: string): boolean {
  return id === NEW_CHAT_DRAFT_ID || id.startsWith(NEW_CHAT_DRAFT_PREFIX);
}
