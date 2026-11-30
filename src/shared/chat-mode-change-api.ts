/**
 * `POST /api/project/:name/chat/sessions/:id/permission-mode` — what `ppm chat mode` sends and gets.
 * `restart`: `none` — the next message starts in the new mode; `now` — the chat's idle session was
 * restarted for it; `after-turn` — a running turn finishes in the old mode, the next one starts in the new.
 */
export interface ChatModeChangeRequestBody {
  mode: string;
  reason?: string;
}

export interface ChatModeChangeResponse {
  sessionId: string;
  title: string;
  changed: boolean;
  from: string;
  to: string;
  /** The change gave the chat more rights. */
  raised: boolean;
  /** Who allowed it: nobody needed to, the user on its card, or the project's earlier Bypass approval. */
  allowedBy: "none" | "card" | "project";
  restart: "none" | "now" | "after-turn";
  message: string;
}
