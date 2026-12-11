import { createLogger } from "../logger.ts";
import type { TurnStop } from "../../shared/turn-stop.ts";
import type { TraceOrigin } from "../../shared/session-trace.ts";
import type { ChatMessageOrigin, LiveApprovalCard, ServerOrigin } from "./chat-control.ts";

/**
 * Everything that happens in a chat session, for listeners inside the server — a Telegram
 * bridge, a watch waiting for a chat to finish — that have no browser socket to hear it on.
 *
 * Emitted by `ws/chat.ts`, whether or not any browser is connected: a turn started from Telegram
 * has no client at all, and its events would otherwise be dropped where the socket layer drops
 * them.
 *
 * `emit` is synchronous and runs on the chat's hot path (every streamed chunk is a `stream`
 * event), so a listener must only record or enqueue and return; batching and network work happen
 * elsewhere. A listener that throws never reaches the chat: the error is logged and the turn goes
 * on.
 */
export interface ChatLifecycleEvents {
  /** Every event the chat sends its browsers, in order, as they receive it. */
  stream: { sessionId: string; event: unknown };
  /** A message entered the chat, after its slash/skill rewrites — what actually runs. */
  user_message: {
    sessionId: string;
    text: string;
    origin: ChatMessageOrigin;
    imageCount: number;
    projectName: string;
    providerId: string;
    /**
     * Set when an in-process caller of the chat socket posted it (`scheduler` for a script
     * schedule): `origin` then names the socket, but no person wrote the message.
     */
    traceOrigin?: TraceOrigin;
  };
  /** A card is now on the chat's screen (a queued one only once it reaches the front). */
  approval_shown: { sessionId: string; card: LiveApprovalCard; projectName: string; providerId: string; projectPath?: string };
  /**
   * A card waits behind another card of the same chat: it cannot be answered until it reaches the
   * front (`approval_shown` with the same request id then follows), but the chat waits on it too.
   */
  approval_queued: { sessionId: string; card: LiveApprovalCard; projectName: string; providerId: string; projectPath?: string };
  /**
   * A card has stood unanswered on the chat's screen for `APPROVAL_OVERDUE_MS`, so the chat has been
   * stopped since `shownAt`. Said once per card. `scheduled`: the turn waiting on it was started by
   * a schedule (no person is at the chat, and the schedule cannot run again until it is answered).
   */
  approval_overdue: {
    /** `round`: 0 the first time, then 1, 2… for the later reminders (`APPROVAL_OVERDUE_REPEATS_MS`). */
    sessionId: string; requestId: string; shownAt: number; scheduled: boolean; round?: number;
    projectName: string; providerId: string; projectPath?: string;
  };
  /**
   * The chat called a tool of these MCP servers and was refused for want of a sign-in: the server
   * reported `needs-auth`, or the call came back unauthorized. A server that is only configured,
   * and never called, is not told: it is the chat's sign-in bar's to show. Told once per server per
   * chat while PPM runs.
   */
  mcp_sign_in_needed: { sessionId: string; servers: string[]; projectName: string; providerId: string; projectPath?: string };
  /**
   * A card only PPM's screen can answer is now on the chat's screen: a `db_execute` change or a
   * vault unlock, both taking a password typed into PPM, or a deferred card (`review_in_ppm`: a
   * script schedule, read whole and allowed only in PPM; the chat does not wait on it). Its content
   * is not given: a listener may only say that it waits (`approval_resolved` says when it no longer
   * does). `title` is the server's own headline for a deferred card, never the request itself.
   */
  ppm_only_card_shown: {
    sessionId: string; requestId: string; kind: "db_execute" | "vault" | "review_in_ppm"; title?: string;
    projectName: string; providerId: string; projectPath?: string;
  };
  /**
   * A card left, answered or not. `by` names who answered; absent when it went for another
   * reason (`reason`: the turn ended, a message superseded it, the turn was stopped). May name a
   * card that was queued and never shown — a listener that never saw it ignores it.
   */
  approval_resolved: {
    sessionId: string;
    requestId: string;
    approved: boolean;
    answers?: unknown;
    reason: string;
    by?: ChatMessageOrigin;
  };
  /**
   * The turn is over and the chat is idle. `stopped`: an error or a limit ended it (`stop` says
   * which), or it ended without saying how (the turn was stopped). `failed`: the provider threw.
   */
  turn_ended: {
    sessionId: string;
    outcome: "done" | "stopped" | "failed";
    /** The opening of the turn's final answer, as a notification would quote it. */
    finalText?: string;
    stop?: TurnStop;
    error?: string;
    /** The turn was stopped on request (Stop, `/stop`), by whoever asked — not cut off by an error. */
    cancelledBy?: ChatMessageOrigin;
    /**
     * A PPM builtin (`/skills`, `/version`) answered a message typed into a running turn: that
     * message is answered, but the running turn goes on and the chat is not idle. A listener
     * tracking a turn must wait for the real end.
     */
    turnStillRunning?: true;
    projectName: string;
    providerId: string;
  };
  /**
   * The chat was handed news it should answer with a turn, with nobody at it: the memory guard's
   * wake reached it (`memory`), or a background task it started ended (`background`; the task's
   * notification goes to the CLI, which opens a turn for it). `detail` says which, in a few words.
   * `queued`: the news waits behind a running turn, so that turn's end does not answer it.
   * `sentAt`: when the message was handed to the chat; a turn that ended after it, before this
   * event, was the one it queued behind.
   */
  woken: {
    sessionId: string; kind: "memory" | "background"; detail: string; queued?: true; sentAt?: number;
    projectName: string; providerId: string;
  };
  /** The provider renamed the session; every later event uses `newSessionId`. */
  migrated: { oldSessionId: string; newSessionId: string };
}

export type ChatLifecycleEventName = keyof ChatLifecycleEvents;
export type ChatLifecycleListener<K extends ChatLifecycleEventName> = (payload: ChatLifecycleEvents[K]) => void;

/** Re-exported so listeners need one import for the origins they compare against. */
export type { ChatMessageOrigin, ServerOrigin };

const log = createLogger("chat-lifecycle");

export function createChatLifecycle() {
  const listeners = new Map<ChatLifecycleEventName, Set<(payload: never) => void>>();
  /** Event names whose listener failure has been said at WARN; later ones go to DEBUG. */
  const warned = new Set<ChatLifecycleEventName>();

  /** Subscribes; the returned function unsubscribes. */
  function on<K extends ChatLifecycleEventName>(name: K, listener: ChatLifecycleListener<K>): () => void {
    let set = listeners.get(name);
    if (!set) listeners.set(name, set = new Set());
    set.add(listener as (payload: never) => void);
    return () => { set!.delete(listener as (payload: never) => void); };
  }

  function emit<K extends ChatLifecycleEventName>(name: K, payload: ChatLifecycleEvents[K]): void {
    const set = listeners.get(name);
    if (!set || set.size === 0) return;
    for (const listener of [...set]) {
      try {
        (listener as ChatLifecycleListener<K>)(payload);
      } catch (e) {
        const ids = payload as { sessionId?: string; oldSessionId?: string };
        const line = `listener for "${name}" failed (session=${ids.sessionId ?? ids.oldSessionId ?? "?"}): ${(e as Error)?.message ?? e}`;
        // Said loudly once per event name: a broken listener fails on every chunk of every turn.
        if (warned.has(name)) log.debug(line);
        else { warned.add(name); log.warn(line); }
      }
    }
  }

  /** Whether anything listens for `name`; lets an emitter skip building a payload nobody reads. */
  function has(name: ChatLifecycleEventName): boolean {
    return (listeners.get(name)?.size ?? 0) > 0;
  }

  return { on, emit, has };
}

export type ChatLifecycle = ReturnType<typeof createChatLifecycle>;

/** The process-wide bus `ws/chat.ts` emits on. */
export const chatLifecycle: ChatLifecycle = createChatLifecycle();
