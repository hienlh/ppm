/**
 * The session tool that changes one chat's permission mode (`session_set_mode` on `ppm-sessions`).
 * Kept in a file of its own with no imports, because both the tool lists (`session-collab.ts`,
 * `ppm-tools.ts`) and the mode rules (`chat-permission-mode.ts`) name it.
 *
 * Only the PPM Assistant (any registered project) and a project's manager chat (its own project)
 * may call it; every other chat is refused. Lowering a chat's mode needs no card; raising it shows
 * the user a card first, which no AI can answer (`session-collab/collab-set-mode.ts`).
 */
export const SESSION_SET_MODE_TOOL = "session_set_mode";

/** The Settings → Tools switches of chat mode changes (one, for the whole feature). */
export const CHAT_MODE_TOOLS = [SESSION_SET_MODE_TOOL] as const;

/**
 * The session tool that changes one chat's model and effort (`session_set_model` on `ppm-sessions`), the same
 * change the chat footer's model chip makes. The PPM Assistant and a project's manager chat may call it; it applies
 * at once and the user is told afterwards on a card. On unless the user switches it off in Settings → Tools.
 */
export const SESSION_SET_MODEL_TOOL = "session_set_model";
export const CHAT_MODEL_TOOLS = [SESSION_SET_MODEL_TOOL] as const;
