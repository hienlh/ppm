/**
 * The AI settings subset a sessionless chat tab needs to resolve its provider and permission.
 *
 * Deliberately narrower than the full `AIConfig`/`AISettings` shape: no `api_key`,
 * `api_key_env`, `system_prompt`, or any other field a client should never see. Both the
 * server's `/chat/prepare` response and the browser's own preparation cache build this same
 * subset from their respective full settings objects, so it has to live where neither of them
 * owns it — `src/shared` is imported by both without pulling web-only or server-only types
 * along with it.
 */
export interface ChatPreparationProviderSettings {
  permission_mode?: string;
  /** The model and effort a new chat runs at until one is picked, shown on its chip before the session exists. */
  model?: string;
  effort?: string;
}

export interface ChatPreparationSettings {
  default_provider: string;
  new_chat_provider_mode?: "default" | "follow-focus";
  providers: Record<string, ChatPreparationProviderSettings>;
  /**
   * The mode the project starts its new chats in, when it sets one; it wins over every provider's
   * `permission_mode` for a new chat of that project (`newChatPermissionMode`). Only `/chat/prepare`
   * sends it; the browser's own cache is shared by every project and never keeps it.
   */
  project_permission_mode?: string;
}

/** The mode a new chat of the prepared project starts in on `providerId`. */
export function newChatPermissionMode(settings: ChatPreparationSettings, providerId: string): string | undefined {
  return settings.project_permission_mode ?? settings.providers[providerId]?.permission_mode;
}
