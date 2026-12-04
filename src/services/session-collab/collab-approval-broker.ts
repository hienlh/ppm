import { randomUUID } from "node:crypto";
import {
  SESSION_COLLAB_APPROVAL, isSessionCollabAnswer, sessionCollabAnswersFor,
  type SessionCollabAnswer, type SessionCollabApprovalInput, type SessionCollabApprovalRequest,
} from "../../shared/session-collab.ts";
import { isUnattendedTurn, UNATTENDED_TURN_REFUSAL } from "../chat-control/chat-control.ts";
import { COLLAB_APPROVAL_WAIT_MS } from "./session-collab-tool.ts";
import { ppmCardEnd, type PpmCardEnd } from "../../shared/ppm-card-end.ts";

/**
 * The cards a session tool waits on before it acts: creating a session, messaging past the pair
 * limit, and messaging a session with more permissions than the sender's. The call waits here
 * while the asking session's chat shows the card in its one approval slot (`ws/chat.ts`, which
 * queues it behind a provider's own approval rather than replacing it), and the user answers over
 * HTTP (`POST /api/sessions-collab/approvals/:requestId`, behind PPM's auth) — never over the chat
 * socket. Nobody answering in time, the user writing instead, or the turn being stopped all settle
 * it as not allowed. One card per session at a time; sessions are known by their canonical id.
 */

export interface CollabApprovalChat {
  /** Show the card in the session's chat; false when this server has no chat for the session. */
  announce(sessionId: string, event: SessionCollabApprovalRequest): boolean;
  /**
   * The card was answered, or given up on: take it off the session's devices. `end` says which,
   * so the surfaces relaying it can tell an expired card from one the user answered.
   */
  resolved(sessionId: string, requestId: string, answer: SessionCollabAnswer | null, end?: PpmCardEnd): void;
}

export type CollabApprovalOutcome =
  | { allowed: true; answer: "allow_once" | "allow_session" }
  | { allowed: false; reason: "denied" | "timeout" | "cancelled" | "no-chat" | "busy" | "unattended"; message: string };

export type CollabApprovalAnswerResult =
  | { ok: true; answer: SessionCollabAnswer }
  | { ok: false; status: 400 | 404; error: string };

interface Pending {
  sessionId: string;
  event: SessionCollabApprovalRequest;
  /** When the card gives up if nobody answers (ms since the epoch). */
  expiresAt: number;
  settle: (outcome: CollabApprovalOutcome) => void;
}

export function createCollabApprovalBroker(opts: {
  chat: () => CollabApprovalChat | null;
  canonical?: (sessionId: string) => string;
  /**
   * Whether the session's turn is unattended (PPM started it, nobody has written in it since):
   * such a turn asks nobody. The session tools refuse first; this keeps any other way of asking shut.
   */
  unattended?: (sessionId: string) => boolean;
  /**
   * Whether a rule the user made approves this card without asking (`remembered-approvals/`):
   * the request is then allowed once with no card at all. Never consulted when left out.
   */
  autoApprove?: (sessionId: string, input: SessionCollabApprovalInput) => boolean;
}) {
  const canonical = opts.canonical ?? ((sessionId: string) => sessionId);
  const pending = new Map<string, Pending>();

  function pendingOf(sessionId: string): [string, Pending] | null {
    const id = canonical(sessionId);
    for (const entry of pending) if (canonical(entry[1].sessionId) === id) return entry;
    return null;
  }

  /** Shows `input` as a card in `asked`'s chat and waits for the user's answer. */
  function request(asked: string, input: SessionCollabApprovalInput, signal?: AbortSignal, waitMs = COLLAB_APPROVAL_WAIT_MS): Promise<CollabApprovalOutcome> {
    const sessionId = canonical(asked);
    if (signal?.aborted) return Promise.resolve({ allowed: false, reason: "cancelled", message: "The call was cancelled before the user was asked." });
    if (opts.unattended?.(sessionId)) return Promise.resolve({ allowed: false, reason: "unattended", message: UNATTENDED_TURN_REFUSAL });
    if (pendingOf(sessionId)) {
      return Promise.resolve({ allowed: false, reason: "busy", message: "Another request is already waiting for the user's answer in this chat; wait for it, then call again." });
    }
    let remembered = false;
    try { remembered = opts.autoApprove?.(sessionId, input) ?? false; } catch (e) {
      console.warn(`[session-collab] remembered approvals unreadable, asking: ${(e as Error).message}`);
    }
    if (remembered) return Promise.resolve({ allowed: true, answer: "allow_once" });
    const requestId = randomUUID();
    const event: SessionCollabApprovalRequest = { type: "approval_request", requestId, tool: SESSION_COLLAB_APPROVAL, input };
    return new Promise<CollabApprovalOutcome>((done) => {
      let timer: ReturnType<typeof setTimeout> | undefined;
      const onAbort = () => settle({ allowed: false, reason: "cancelled", message: "The call was cancelled before the user answered." });
      const settle = (outcome: CollabApprovalOutcome): void => {
        const entry = pending.get(requestId);
        if (!entry) return;
        pending.delete(requestId);
        if (timer) clearTimeout(timer);
        signal?.removeEventListener("abort", onAbort);
        try {
          const answer = outcome.allowed ? outcome.answer : outcome.reason === "denied" ? "deny" : null;
          const end = ppmCardEnd(outcome.allowed || outcome.reason === "denied", outcome.allowed ? undefined : outcome.reason);
          opts.chat()?.resolved(canonical(entry.sessionId), requestId, answer, end);
        } catch (e) {
          console.warn(`[session-collab] clearing approval ${requestId} failed: ${(e as Error).message}`);
        }
        done(outcome);
      };
      pending.set(requestId, { sessionId, event, expiresAt: Date.now() + waitMs, settle });
      signal?.addEventListener("abort", onAbort, { once: true });
      let shown = false;
      try {
        shown = opts.chat()?.announce(sessionId, event) ?? false;
      } catch (e) {
        console.warn(`[session-collab] announcing approval failed for session=${sessionId}: ${(e as Error).message}`);
      }
      if (!shown) {
        settle({ allowed: false, reason: "no-chat", message: "This chat is not open in PPM, so the user cannot be asked. Nothing was done." });
        return;
      }
      timer = setTimeout(() => settle({
        allowed: false, reason: "timeout", message: `The user did not answer within ${Math.round(waitMs / 60_000)} minutes, so nothing was done.`,
      }), waitMs);
    });
  }

  /** The user's answer from the card. An answer the card does not offer is refused. */
  function answer(requestId: string, body: unknown): CollabApprovalAnswerResult {
    const entry = pending.get(requestId);
    if (!entry) return { ok: false, status: 404, error: "This request is no longer waiting: it was answered, cancelled or timed out." };
    const raw = body && typeof body === "object" ? (body as { answer?: unknown }).answer : undefined;
    const offered = sessionCollabAnswersFor(entry.event.input);
    if (!isSessionCollabAnswer(raw) || !offered.includes(raw)) {
      return { ok: false, status: 400, error: `answer must be one of: ${offered.join(", ")}` };
    }
    if (raw === "deny") entry.settle({ allowed: false, reason: "denied", message: "The user said no, so nothing was done. Do not ask again in this turn." });
    else entry.settle({ allowed: true, answer: raw });
    return { ok: true, answer: raw };
  }

  /** Settles the session's pending card as not allowed, if it has one; true when it had. */
  function cancelSession(sessionId: string, message: string): boolean {
    const found = pendingOf(sessionId);
    if (!found) return false;
    found[1].settle({ allowed: false, reason: "cancelled", message });
    return true;
  }

  return {
    request,
    answer,
    cancelSession,
    has: (requestId: string) => pending.has(requestId),
    /** The chat a waiting card is in, and what it asks; null once it no longer waits. */
    waitingCard: (requestId: string): { sessionId: string; event: SessionCollabApprovalRequest } | null => {
      const entry = pending.get(requestId);
      return entry ? { sessionId: canonical(entry.sessionId), event: entry.event } : null;
    },
    pendingEvent: (sessionId: string): SessionCollabApprovalRequest | null => pendingOf(sessionId)?.[1].event ?? null,
    /** When a waiting card gives up if nobody answers; null once it no longer waits. */
    expiresAt: (requestId: string): number | null => pending.get(requestId)?.expiresAt ?? null,
    pendingCount: () => pending.size,
  };
}

let chat: CollabApprovalChat | null = null;
let resolveSession: (sessionId: string) => string = (sessionId) => sessionId;

/** `ws/chat.ts` owns the chats; it registers how to show a card and how to follow a renamed session. */
export function setCollabApprovalChat(fn: CollabApprovalChat | null, canonical?: (sessionId: string) => string): void {
  chat = fn;
  resolveSession = canonical ?? ((sessionId) => sessionId);
}

/** What is registered now, so a test that swaps it can put it back for the files after it. */
export function currentCollabApprovalChat(): { chat: CollabApprovalChat | null; canonical: (sessionId: string) => string } {
  return { chat, canonical: resolveSession };
}

let autoApprove: ((sessionId: string, input: SessionCollabApprovalInput) => boolean) | null = null;

/** `ws/chat.ts` registers how a remembered approval is found for a chat's card (`remembered-approvals/`). */
export function setCollabAutoApprove(fn: ((sessionId: string, input: SessionCollabApprovalInput) => boolean) | null): void {
  autoApprove = fn;
}

export const collabApprovalBroker = createCollabApprovalBroker({
  chat: () => chat,
  canonical: (sessionId) => resolveSession(sessionId),
  unattended: isUnattendedTurn,
  autoApprove: (sessionId, input) => autoApprove?.(sessionId, input) ?? false,
});
