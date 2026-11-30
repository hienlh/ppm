import { Hono } from "hono";
import { getSessionProjectPath, getSessionProvider, getSessionTitle } from "../../services/db.service.ts";
import { isAssistantSession } from "../../services/assistant/assistant-session.ts";
import { changeChatMode, describeModeChange } from "../../services/chat-mode/chat-mode-change.ts";
import { boundWithToolPolicy, liveChatModeChangeEnv } from "../../services/chat-mode/chat-mode-change-live.ts";
import { CHAT_PERMISSION_MODES, parseChatPermissionMode } from "../../shared/chat-permission-mode.ts";
import type { ChatModeChangeResponse } from "../../shared/chat-mode-change-api.ts";
import { ok, err } from "../../types/api.ts";
import { samePath } from "./chat-session-delete.ts";

type Env = { Variables: { projectPath: string; projectName: string } };

const REASON_MAX = 500;

/**
 * `POST /chat/sessions/:id/permission-mode` `{ mode, reason? }` — `ppm chat mode`. Lowering a
 * chat's mode is applied at once. Raising it shows a card in that very chat, which only the user
 * answers (in PPM, or on Telegram where the chat's cards go), and the request waits for the answer
 * — up to the card's own hour — so the command can say what happened. A command run where nobody
 * can be asked gets the refusal, never the change.
 *
 * A chat PPM recorded under another project is answered 404, like every chat route reached through
 * a project's name. PPM Assistant chats and chats an extension bound with a tool policy are
 * refused (409): their mode is their policy's.
 */
export const chatPermissionModeRoutes = new Hono<Env>();

chatPermissionModeRoutes.post("/sessions/:id/permission-mode", async (c) => {
  const sessionId = c.req.param("id");
  const projectPath = c.get("projectPath");
  const projectName = c.get("projectName");
  const recorded = getSessionProjectPath(sessionId);
  if (!recorded || !samePath(recorded, projectPath)) return c.json(err(`No chat ${sessionId} in project ${projectName}`), 404);
  const body = await c.req.json().catch(() => null) as { mode?: unknown; reason?: unknown } | null;
  const mode = parseChatPermissionMode(body?.mode);
  if (!mode) return c.json(err(`mode must be one of: ${CHAT_PERMISSION_MODES.join(", ")}`), 400);
  const reason = typeof body?.reason === "string" ? body.reason.slice(0, REASON_MAX) : undefined;
  const providerId = getSessionProvider(sessionId) ?? "claude";
  const title = getSessionTitle(sessionId) || sessionId;

  const chat = await import("../ws/chat.ts");
  const live = await liveChatModeChangeEnv();
  // A raise can wait an hour for the user; Bun's 10 s idle timeout would cut it.
  (c.env as { timeout?: (req: Request, seconds: number) => void } | undefined)?.timeout?.(c.req.raw, 0);
  const result = await changeChatMode({
    ...live,
    // The card sits in the chat's entry, which no tab may have open; a lower never needs one.
    approve: (askIn, input, signal) => (chat.ensureCardEntry(askIn, projectName, providerId)
      ? live.approve(askIn, input, signal)
      : Promise.resolve({ allowed: false, reason: "no-chat", message: `Project "${projectName}" is not registered any more.` })),
  }, {
    target: {
      sessionId, providerId, title, projectName, projectPath,
      assistant: isAssistantSession(sessionId), boundByExtension: await boundWithToolPolicy(sessionId),
    },
    mode, askedBy: "cli", askIn: sessionId, reason, signal: c.req.raw.signal,
  });
  const message = describeModeChange(result, title);
  if (!result.ok) {
    return c.json(err(message), result.refusal === "not_allowed" ? 403 : 409);
  }
  const data: ChatModeChangeResponse = result.changed
    ? { sessionId: result.sessionId, title, changed: true, from: result.from, to: result.to, raised: result.raised, allowedBy: result.allowedBy, restart: result.restart, message }
    : { sessionId: result.sessionId, title, changed: false, from: result.mode, to: result.mode, raised: false, allowedBy: "none", restart: "none", message };
  return c.json(ok(data));
});
