import { resolve } from "node:path";
import { Hono } from "hono";
import { ok, err } from "../../types/api.ts";
import { chatService } from "../../services/chat.service.ts";
import {
  getSessionProjectPath, getSessionProvider, resolveMigratedSession, sessionIdAliases,
} from "../../services/db.service.ts";
import { collabApprovalBroker } from "../../services/session-collab/collab-approval-broker.ts";
import { collabWaits } from "../../services/session-collab/collab-waits.ts";
import { childrenOf, linkedSessions } from "../../services/session-collab/session-links.service.ts";
import { SESSION_ID_RE } from "../../shared/session-turn-ids.ts";
import { ppmApprovals } from "../ws/chat-ppm-approvals.ts";
import { withdrawnCardNote } from "../ws/chat-ppm-card-withdrawal.ts";
import { recordCollabCardAnswer } from "../ws/chat.ts";
import { deferredApprovals } from "../../services/deferred-approvals/deferred-approvals-live.ts";
import { isDeferredApprovalId } from "../../shared/deferred-approvals.ts";
import { collabLiveState } from "../ws/chat.ts";

type Env = { Variables: { projectPath: string; projectName: string } };

/**
 * POST /api/sessions-collab/approvals/:requestId — body `{ answer: "allow_once" | "allow_session" | "deny" }`.
 * The user's answer to a session tool's card (create, pair limit, escalation). Behind PPM's auth;
 * the chat socket never answers these. 404 once the card is no longer waiting, 400 for an answer
 * the card does not offer.
 */
export const sessionCollabRoutes = new Hono();

sessionCollabRoutes.post("/approvals/:requestId", async (c) => {
  const body = await c.req.json<unknown>().catch(() => null);
  const requestId = c.req.param("requestId");
  // A deferred card (a script schedule): nothing waits on it, so it is answered here and carried
  // out now; the asking chat hears the outcome as a message from PPM.
  if (isDeferredApprovalId(requestId)) {
    const raw = body && typeof body === "object" ? (body as { answer?: unknown }).answer : undefined;
    if (raw !== "allow_once" && raw !== "deny") return c.json(err("answer must be one of: allow_once, deny"), 400);
    const done = await deferredApprovals.answer(requestId, raw === "allow_once");
    if (!done.ok) return c.json(err(done.error), done.status);
    return c.json(ok({ answer: raw, status: done.status, message: done.message }));
  }
  const card = collabApprovalBroker.waitingCard(requestId);
  const answered = collabApprovalBroker.answer(requestId, body);
  if (!answered.ok) {
    // A late press on a card withdrawn when a message reached its chat: nothing is done, and the
    // card asking the same thing now, if any, is named.
    const withdrawn = answered.status === 404 ? withdrawnCardNote(requestId) : null;
    if (withdrawn) return c.json({ ...err(withdrawn.message), ...(withdrawn.replacedBy ? { replacedBy: withdrawn.replacedBy } : {}) }, 409);
    return c.json(err(answered.error), answered.status);
  }
  // The user pressed in PPM's chat: an approval counts towards "remember this?", and
  // `remember: true` makes the rule (`remembered-approvals/`).
  const remember = !!body && typeof body === "object" && (body as { remember?: unknown }).remember === true;
  if (card) recordCollabCardAnswer(card.sessionId, card.event.input, answered.answer !== "deny", remember);
  return c.json(ok({ answer: answered.answer }));
});

/**
 * GET /api/sessions-collab/deferred?session=<id> — the deferred cards waiting in one chat, oldest
 * first, for the bar above its composer. Behind PPM's auth.
 */
sessionCollabRoutes.get("/deferred", (c) => {
  const session = c.req.query("session") ?? "";
  if (!SESSION_ID_RE.test(session)) return c.json(err("session must be a session id"), 400);
  return c.json(ok({ cards: deferredApprovals.listForSession(session) }));
});

const samePath = (a: string, b: string): boolean => {
  const x = resolve(a), y = resolve(b);
  return process.platform === "win32" ? x.toLowerCase() === y.toLowerCase() : x === y;
};

/**
 * POST /chat/sessions/:id/stop-children — stops every running session the given one's AI created
 * (direct children only), through the same abort a Stop press uses. Mounted under one project's
 * `/chat`; a child recorded under another project is left alone. Answers which were stopped.
 */
export const chatSessionCollabRoutes = new Hono<Env>();

/**
 * Whether PPM records the session as this project's: the registry first, then the database under
 * every id the session had (a Codex chat's thread id may have no project of its own yet).
 */
function inProject(sessionId: string, projectPath: string): boolean {
  const path = collabLiveState(sessionId)?.projectPath
    ?? sessionIdAliases(sessionId).map(getSessionProjectPath).find((p): p is string => !!p);
  return !!path && samePath(path, projectPath);
}

/**
 * GET /chat/sessions/:id/links — `SessionLink[]`: the session's creator, the sessions it created,
 * and those it exchanged messages with, each once with every relation that applies, by canonical
 * id. Read from PPM's database and the pair sidecar, so links from before a restart are there too.
 * Only sessions this project owns are listed.
 */
chatSessionCollabRoutes.get("/sessions/:id/links", (c) => {
  const raw = c.req.param("id");
  if (!SESSION_ID_RE.test(raw)) return c.json(err("Invalid session id"), 400);
  const projectPath = c.get("projectPath");
  if (!inProject(raw, projectPath)) return c.json(ok([]));
  const links = linkedSessions(raw).filter((link) => inProject(link.sessionId, projectPath));
  return c.json(ok(links));
});

/**
 * POST /chat/sessions/:id/stop-waiting — body `{ target?: sessionId }`. The Stop waiting button of
 * a session tool's card: the session's `wait: true` call on `target` (every wait of the session
 * when none is named, as for a create whose new session the card cannot name yet) returns now,
 * marked interrupted by the user, and the turn goes on. Nothing is stopped: the other session keeps
 * working and its reply arrives later as a message. Answers how many waits ended (0 when the wait
 * was already over).
 */
chatSessionCollabRoutes.post("/sessions/:id/stop-waiting", async (c) => {
  const raw = c.req.param("id");
  if (!SESSION_ID_RE.test(raw)) return c.json(err("Invalid session id"), 400);
  const body = await c.req.json<unknown>().catch(() => null);
  const target = body && typeof body === "object" ? (body as { target?: unknown }).target : undefined;
  if (target !== undefined && (typeof target !== "string" || !SESSION_ID_RE.test(target))) return c.json(err("Invalid target session id"), 400);
  if (!inProject(raw, c.get("projectPath"))) return c.json(err("Session not found in this project"), 404);
  const stopped = collabWaits.interruptWaiter(raw, { kind: "user", stopped: true }, target);
  return c.json(ok({ stopped }));
});

chatSessionCollabRoutes.post("/sessions/:id/stop-children", (c) => {
  const raw = c.req.param("id");
  if (!SESSION_ID_RE.test(raw)) return c.json(err("Invalid session id"), 400);
  const projectPath = c.get("projectPath");
  const stopped: string[] = [];
  for (const child of childrenOf(resolveMigratedSession(raw))) {
    if (!inProject(child, projectPath)) continue;
    const live = collabLiveState(child);
    const running = (live && live.phase !== "idle") || chatService.turnActivity(child).running;
    if (!running) continue;
    const providerId = live?.providerId ?? getSessionProvider(child);
    if (!providerId) continue;
    ppmApprovals.cancelSession(child, "The user stopped the session before answering, so nothing was done.");
    collabWaits.cancelWaiter(child);
    chatService.abortQuery(providerId, child, "stop_children", "ws");
    stopped.push(child);
  }
  return c.json(ok({ stopped }));
});
