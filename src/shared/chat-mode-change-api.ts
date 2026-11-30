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
  /** The change gave the chat more rights and the user allowed it on a card. */
  raised: boolean;
  restart: "none" | "now" | "after-turn";
  message: string;
}
