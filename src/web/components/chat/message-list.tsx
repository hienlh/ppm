import type { ReplyReference } from "../../../shared/chat-reply";
import { createReplyReference, resolveReplyMessage } from "./message-reply-reference";
import { SelectionQuoteToolbar } from "./selection-quote-toolbar";
import { ChatFindBar } from "./chat-find-bar";
import { excerptReply } from "@/lib/selection-quote";
import { useEffect, useRef, useState, useMemo, useCallback, useLayoutEffect, startTransition } from "react";
import { userMessageOrdinals } from "@/lib/message-ordinals";
import { useStickToBottom } from "use-stick-to-bottom";
import type { ChatMessage } from "../../../types/chat";
import type { SessionPhase } from "../../../types/api";
import type { BashPartialEntry } from "../../hooks/use-chat";
import { jumpToEdit } from "./jump-to-edit";
import { sessionTurns, type SessionTurn } from "@/lib/session-turns";
import { useSessionTurnsStore } from "@/stores/session-turns-store";
import {
  aggregateTurnFileChanges,
  collectTurnMessages,
  type TurnFileChange,
} from "@/lib/aggregate-turn-file-changes";
import { TaskTracker } from "./task-tracker";
import { extractJsonlPath } from "./pre-compact-button";
import { ThinkingIndicator } from "./message-events";
import { IdleCacheNotice } from "./idle-cache-notice";
import type { PromptCacheState } from "../../../shared/prompt-cache-idle";
import { AlertCircle, Bot, Loader2, XCircle } from "@/lib/icons";
import { ChatWelcome } from "./chat-welcome";
import { ChatScrollNav } from "./chat-scroll-nav";
import type { VersionGroup } from "../../../types/api";
import type { ApprovalRequest } from "@/lib/approval-request";
import type { AnswersById } from "../../../shared/approval-questions";
import { GALLERY_ROOT_ATTR } from "@/lib/image-gallery";
import { cn } from "@/lib/utils";
import { MessageRows } from "./message-rows";
import { PendingApprovalCard } from "./message-approval-cards";
import { READER_EXPANDS_EVENT } from "./approval-card-long-content";
import { READER_HELD_EVENT } from "@/components/shared/code-block-keep-line";
import { HistoryWindowPendingPrompts } from "./history-window-pending-prompts";
import { lastLocalSendId, pendingAsyncQuestion } from "@/lib/history-window-live-signals";
import { ChatHistoryWindow, type HistoryWindowHandle, type MergeAnchor } from "./chat-history-window";
import { attrSelector, restoreRow, takePlace } from "./scroll-row-anchor";
import { useHistoryWindow } from "@/hooks/use-history-window";
import { useScrollAnchorPin, type AnchorPinHandle } from "@/hooks/use-scroll-anchor-pin";
import { useKeepPlaceAcrossLooks } from "@/hooks/use-keep-place-across-looks";
import { rowKind, watchScrollJumps, type ScrollJumpContext } from "@/lib/scroll-jump-log";
import { useChatTurnJump } from "@/hooks/use-chat-turn-jump";
import { canMergeToLive } from "@/lib/history-window-model";
import { placeTimelineItems } from "@/lib/assistant-timeline-merge";
import { LOAD_EARLIER_LABEL, type ChatTimelineExtension, type ChatTimelineItem } from "./chat-timeline-extension";
import { followBottomBeforePaint } from "./follow-bottom-before-paint";

/** How long after the container grows its clamp's scroll event is taken for the clamp. */
const RELOCK_WINDOW_MS = 150;
/** After use-stick-to-bottom's own deferred look at a scroll event (it waits 1 ms). */
const RELOCK_AFTER_SCROLL_MS = 2;

interface MessageListProps {
  onReply?: (reply: ReplyReference) => void;
  /** Ask on the side about text selected in a message (a `/btw` with the quote). */
  onAskSide?: (text: string) => void;
  /** Bumped by the chat's ··· → Find in chat. */
  findSignal?: number;
  messages: ChatMessage[];
  messagesLoading?: boolean;
  /** Keep the current (stale) transcript on screen while loading instead of the
   * full-screen loading state — used for same-tree version swaps where the
   * prefix is identical, so only the divergent tail visibly changes. */
  keepStaleWhileLoading?: boolean;
  pendingApproval: ApprovalRequest | null;
  /** `answersById` answers a question card, by question id. */
  onApprovalResponse: (requestId: string, approved: boolean, answersById?: AnswersById, choice?: { scope?: "chat" | "project"; message?: string }, remember?: boolean) => void;
  isStreaming: boolean;
  phase?: SessionPhase;
  connectingElapsed?: number;
  statusMessage?: string | null;
  compactStatus?: "compacting" | null;
  /** Prompt-cache clock for the idle re-cache notice; null when PPM cannot measure it. */
  promptCache?: PromptCacheState | null;
  projectName?: string;
  /** Called when user clicks Fork/Rewind — opens new forked chat tab */
  onFork?: (userMessage: string, messageId?: string) => void;
  /** Called when user clicks Edit — prefills input, forks + continues in the SAME tab on send.
   * `messageId` = fork anchor (prev message), `ownMsgId` = the edited message's own id. */
  onEdit?: (userMessage: string, messageId?: string, ownMsgId?: string) => void;
  /** Own id of the message currently armed for edit — highlighted in the list. */
  editingMsgId?: string;
  /** Current session id — used by the version switcher to resolve sibling edits */
  sessionId?: string;
  /** Provider id for version-switcher lookups */
  providerId?: string;
  /** Swap the tab to another version's session (used by the version switcher) */
  onNavigateVersion?: (sessionId: string) => void;
  /** Edited-version groups keyed by user-message ordinal, from the /messages
   *  response. A missing ordinal means that message has no alternate versions. */
  versionMap?: Record<number, VersionGroup>;
  /** Called when user selects a recent session from the welcome screen */
  onSelectSession?: (session: import("../../../types/chat").SessionInfo) => void;
  /** Dismiss a single message (removes from local view only — not persisted history) */
  onDismissMessage?: (messageId: string) => void;
  /** Remove all system/error bubbles from the local view */
  onClearErrors?: () => void;
  /** Partial bash output ref from useChat for real-time streaming */
  bashPartialOutput?: React.RefObject<Map<string, BashPartialEntry>>;
  /** Fetches pre-compact transcript and prepends messages. Returns loaded count. */
  onExpandCompact?: (compactMessageId: string, jsonlPath: string) => Promise<number>;
  /** Whether a given compact message has already been expanded. */
  isCompactExpanded?: (compactMessageId: string) => boolean;
  /** The server holds older messages of this segment that are not loaded yet. */
  hasOlderHistory?: boolean;
  /** Prepend the next older page. Comes before any pre-compact expansion: the
   *  compact summary that expansion hangs off is the oldest message of the segment. */
  onLoadOlderHistory?: () => Promise<void>;
  /** Visible user messages before `messages[0]`, so edit-version ordinals of a
   *  partial window match the ones the full list would give. */
  userOrdinalOffset?: number;
  /** The fork/edit anchor of `messages[0]` while older history is not loaded: the id of
   *  the message before it, which this list cannot see. */
  historyPredecessorId?: string | null;
  /** A host's items and filter over the rows; see `chat-timeline-extension.ts`. */
  timeline?: ChatTimelineExtension;
}


/**
 * Placeholder for a compaction segment being fetched.
 *
 * It sits in the flow rather than floating, so scrolling up lands on something
 * the size of the turns that are coming instead of a blank gap that then jerks
 * downward. The layout effect that preserves distance-from-bottom is what keeps
 * inserting it from moving the messages already on screen.
 */
function PreCompactSkeleton() {
  return (
    <div
      className="px-4 pt-4 space-y-4"
      aria-busy="true"
      aria-label="Loading previous conversation"
    >
      <div className="flex items-center justify-center gap-1.5 text-xs text-text-secondary">
        <Loader2 className="size-3 animate-spin" />
        Loading previous conversation…
      </div>
      {[0, 1, 2].map((i) => (
        <div key={i} className={i % 2 === 0 ? "flex justify-end" : "flex justify-start"}>
          <div
            className={`animate-pulse space-y-2 rounded-lg bg-surface p-3 ${i % 2 === 0 ? "w-1/2" : "w-3/4"}`}
          >
            <div className="h-3 rounded bg-border" />
            <div className="h-3 w-5/6 rounded bg-border" />
            {i % 2 === 1 && <div className="h-3 w-2/3 rounded bg-border" />}
          </div>
        </div>
      ))}
    </div>
  );
}

/** A row's distance from the top of the scroller's content, whatever the scroll position. */
function contentTop(scroller: HTMLElement, row: HTMLElement): number {
  return row.getBoundingClientRect().top - scroller.getBoundingClientRect().top + scroller.scrollTop;
}

/** The topmost row of the scroller and its `contentTop`, or null when no row is drawn. */
function topRowAnchor(scroller: HTMLElement): { key: string; top: number } | null {
  const row = scroller.querySelector<HTMLElement>("[data-msg-id]");
  return row?.dataset.msgId ? { key: row.dataset.msgId, top: contentTop(scroller, row) } : null;
}

/** Older history on request, for a host that turned scroll-to-load off. 44 px on a phone. */
function LoadEarlierButton({ onClick }: { onClick: () => void }) {
  return (
    <div className="flex justify-center px-4 pt-3">
      <button
        type="button"
        onClick={onClick}
        data-load-earlier=""
        className="inline-flex min-h-11 items-center rounded-full border border-border bg-surface px-4 text-xs text-text-secondary hover:bg-surface-elevated md:min-h-7"
      >
        {LOAD_EARLIER_LABEL}
      </button>
    </div>
  );
}

export function MessageList({
  messages,
  messagesLoading,
  keepStaleWhileLoading,
  pendingApproval,
  onApprovalResponse,
  isStreaming,
  phase,
  onSelectSession,
  connectingElapsed,
  statusMessage,
  compactStatus,
  promptCache,
  projectName,
  onFork,
  onEdit,
  editingMsgId,
  sessionId,
  providerId,
  onNavigateVersion,
  versionMap,
  bashPartialOutput,
  onExpandCompact,
  isCompactExpanded,
  hasOlderHistory = false,
  onLoadOlderHistory,
  userOrdinalOffset = 0,
  historyPredecessorId = null,
  onDismissMessage,
  onClearErrors,
  onReply,
  onAskSide,
  findSignal,
  timeline,
}: MessageListProps) {
  // Non-virtualized transcript: every message lives in the real DOM. Content that
  // grows BELOW the viewport (streaming) no longer shifts the user's scroll — that's
  // native browser behavior, not something we compute. use-stick-to-bottom owns the
  // only scroll write: follow-to-bottom while locked, release the lock on user
  // up-scroll, re-lock when the user returns to the bottom.
  const { scrollRef, contentRef, scrollToBottom, stopScroll, isAtBottom, state: stickState } = useStickToBottom({
    initial: "instant",
    resize: "instant",
  });

  const filtered = useMemo(() => messages.filter((msg) => {
    const hasContent = msg.content && msg.content.trim().length > 0;
    const hasEvents = msg.events && msg.events.length > 0;
    // User bubbles only render text — hide SDK tool-result user messages
    // that have no text content (their events are merged into assistant)
    if (msg.role === "user") return hasContent;
    return hasContent || hasEvents;
  }), [messages]);

  // Counted once for the whole list — see `userMessageOrdinals` for why the
  // obvious per-row form is the thing that makes a long transcript unusable.
  const userOrdinals = useMemo(() => userMessageOrdinals(filtered), [filtered]);


  // Mirror the lib's scroll-element ref into state so effects/nav re-run when the
  // scroll container mounts late (it appears only after the loading screen).
  const [scrollEl, setScrollEl] = useState<HTMLDivElement | null>(null);
  // Read by the callbacks every bubble holds: one built on the state above changes when
  // the container mounts, which drew the whole transcript twice on every open.
  const scrollElRef = useRef<HTMLDivElement | null>(null);
  const setScrollRef = useCallback((el: HTMLDivElement | null) => {
    scrollRef(el);
    scrollElRef.current = el;
    setScrollEl(el);
  }, [scrollRef]);

  // File changes per turn, keyed by the index of the turn's last assistant message.
  //
  // `filtered` is a new array on every streamed token, so this must not re-aggregate
  // the whole transcript each time — diffing every edit in a long session at token
  // rate is far too slow. Completed turns are therefore cached by their last
  // message's identity, leaving only the in-flight turn to recompute.
  const turnChangeCache = useRef(new Map<string, TurnFileChange[]>());
  const turnChanges = useMemo(() => {
    const cache = turnChangeCache.current;
    const out = new Map<number, TurnFileChange[]>();
    for (let i = 0; i < filtered.length; i++) {
      const msg = filtered[i]!;
      if (msg.role !== "assistant" || filtered[i + 1]?.role === "assistant") continue;
      const key = `${msg.id}:${msg.events?.length ?? 0}`;
      let changes = cache.get(key);
      if (!changes) {
        changes = aggregateTurnFileChanges(collectTurnMessages(filtered, i));
        cache.set(key, changes);
      }
      if (changes.length > 0) out.set(i, changes);
    }
    return out;
  }, [filtered]);

  // Jump from a change-tray row to the tool card that made the edit. The returned
  // cleanup clears the pending flash, so a second jump can't leave a stale highlight.
  const flashCleanupRef = useRef<(() => void) | null>(null);
  const handleJumpToEdit = useCallback((editRef: string) => {
    const el = scrollElRef.current;
    if (!el) return;
    flashCleanupRef.current?.();
    flashCleanupRef.current = jumpToEdit(el, editRef);
  }, []);
  useEffect(() => () => flashCleanupRef.current?.(), []);

  // The Review tab names the turn that wrote each block from what this chat shows. The list holds
  // the session from its first prompt when no older page is left and it does not open on a
  // compaction summary (the segments before one load separately).
  const fromStart = !hasOlderHistory && !messages[0]?.compaction;
  const turns = useMemo(() => sessionTurns(messages, { fromStart }), [messages, fromStart]);
  // Before paint: a prompt's Rewind button is drawn from these, and on a phone it takes a second
  // line of actions. Published after paint, an older page's rows grew under the reader a frame late.
  useLayoutEffect(() => {
    if (sessionId) useSessionTurnsStore.getState().publish(sessionId, turns, true);
  }, [sessionId, turns]);
  // The turn each change pill closes, for its "Revert turn". The same object while the turn
  // stays as it was, so a bubble is not drawn again on every streamed token.
  const turnCache = useRef(new Map<string, SessionTurn>());
  const rollupTurns = useMemo(() => {
    const byId = new Map(turns.map((t) => [t.messageId, t]));
    const out = new Map<number, SessionTurn>();
    for (const i of turnChanges.keys()) {
      let turn: SessionTurn | undefined;
      for (let j = i; j >= 0 && !turn; j--) if (filtered[j]!.role === "user") turn = byId.get(filtered[j]!.id);
      if (!turn) continue;
      const prev = turnCache.current.get(turn.messageId);
      if (prev && prev.n === turn.n && prev.unnumbered === turn.unnumbered && prev.at === turn.at && prev.prompt === turn.prompt
        && prev.calls.length === turn.calls.length && prev.calls[prev.calls.length - 1] === turn.calls[turn.calls.length - 1]) turn = prev;
      else turnCache.current.set(turn.messageId, turn);
      out.set(i, turn);
    }
    return out;
  }, [turns, turnChanges, filtered]);
  // In the same phase as the publish above, so a list mounted again for the same session releases
  // before it publishes, not after.
  useLayoutEffect(() => {
    if (!sessionId) return;
    return () => useSessionTurnsStore.getState().release(sessionId);
  }, [sessionId]);

  // Preserve the viewport when older messages are prepended (compact expand): anchor
  // the topmost row before the prepend, scroll by how far it moved after so the
  // content being read doesn't jump. Only fires for prepends — streaming appends leave the
  // ref null, so this is a no-op during normal streaming.
  // Declared above the scroll-preserving layout effect below, which reads
  // `autoLoadingCompact` to know whether the skeleton is still occupying space.
  const [autoLoadingCompact, setAutoLoadingCompact] = useState(false);
  // A failed expand used to be invisible: the fetch rejected, nothing caught it,
  // and scrolling to the top of a long chat simply did nothing forever. Holding
  // the reason both shows it and stops the loader retrying on every intersection.
  const [compactLoadError, setCompactLoadError] = useState<string | null>(null);

  // The topmost row and its distance from the top of the content (not of the viewport, so
  // scrolling does not change it). Each change above it — the skeleton going in, the page
  // landing, the skeleton going out — scrolls by however far that row moved, then the anchor
  // moves to the row now on top. Relative on purpose: restoring a distance-from-bottom captured
  // when the fetch started threw away everything the reader scrolled while it was in flight
  // (a fast scroll up snapped back by up to ~600 px a page). And always the topmost row, so a
  // row lower down settling at another height (which the live pin's reading anchor already
  // corrects) is never counted a second time here. The anchor finds the reader's row in place
  // after this and moves nothing.
  const prependAnchorRef = useRef<{ key: string; top: number } | null>(null);
  useLayoutEffect(() => {
    const el = scrollEl;
    const anchor = prependAnchorRef.current;
    if (el && anchor) {
      const row = el.querySelector<HTMLElement>(attrSelector("data-msg-id", anchor.key));
      if (row) {
        const top = contentTop(el, row);
        if (Math.abs(top - anchor.top) >= 0.5) el.scrollTop += top - anchor.top;
      }
      // Held, not cleared, while the skeleton is up: it occupies real space at
      // the top, and taking it out moves the rows again.
      prependAnchorRef.current = autoLoadingCompact ? topRowAnchor(el) : null;
    }
  }, [filtered.length, scrollEl, autoLoadingCompact]);

  // Jump to the newest message when the conversation/session swaps (initial mount is
  // handled by `initial: "instant"`). Keyed on sessionId — NOT on filtered[0].id,
  // which also changes on compact prepend and would fight the prepend-preserve above.
  // The live list's pin is made further down; the place it kept belongs to the session left.
  const livePinRef = useRef<AnchorPinHandle | null>(null);
  useLayoutEffect(() => {
    livePinRef.current?.follow();
    if (scrollEl) scrollToBottom({ animation: "instant" });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessionId, scrollEl]);

  // Tabs are reparented (TabPool), not remounted, and hidden tabs are display:none.
  // While hidden the scroll container is 0-height, which use-stick-to-bottom reads as
  // "near bottom" and silently re-locks (escapedFromLock→false). Returning to a tab
  // mid-stream then follows to the bottom, losing the spot the user was reading.
  //
  // Guard: remember the user's real follow-intent captured ONLY while the panel is
  // visible (0-height readings are ignored), then on reshow re-assert "not following"
  // so TabPool's restored scroll position sticks instead of snapping to bottom.
  const followIntentRef = useRef(true);
  useEffect(() => {
    if (scrollEl && scrollEl.clientHeight > 0) followIntentRef.current = isAtBottom;
  }, [isAtBottom, scrollEl]);
  //
  // The container itself changing height while following is not the reader either, and the lib
  // watches only the content. When the container grows (the composer shrinking after a multi-line
  // send, the queue stack or a bar going away, a phone keyboard closing), the browser clamps
  // `scrollTop` down to the new maximum, and the lib reads that scroll as the reader scrolling up:
  // it stops following while the view still sits at the bottom, and the reply grows out of sight.
  // So a grow re-locks just after the lib's own look at the clamp's scroll event (it waits 1 ms);
  // a shrink, which clamps nothing, just keeps the bottom in view. The clamp's scroll event can
  // come before the resize report (a layout forced earlier, such as the composer measuring itself,
  // clamps then) or after it, so both ends look.
  useEffect(() => {
    const el = scrollEl;
    if (!el) return;
    let lastHeight = el.clientHeight;
    /** The container's height at the last scroll event, for a clamp seen before the resize. */
    let heightAtScroll = el.clientHeight;
    let relockUntil = 0;
    // Following again on the reader's behalf: the place the pin may have taken from the clamp goes.
    const follow = () => { livePinRef.current?.follow(); scrollToBottom({ animation: "instant" }); };
    const relock = () => setTimeout(follow, RELOCK_AFTER_SCROLL_MS);
    const onScroll = () => {
      const h = el.clientHeight;
      const grewFirst = heightAtScroll > 0 && h > heightAtScroll && followIntentRef.current;
      heightAtScroll = h;
      if (!grewFirst && performance.now() > relockUntil) return;
      relockUntil = 0;
      relock();
    };
    const ro = new ResizeObserver(() => {
      const h = el.clientHeight;
      const reshown = lastHeight === 0 && h > 0;
      const resized = lastHeight > 0 && h > 0 && h !== lastHeight;
      const grew = h > lastHeight;
      lastHeight = h;
      // Cancel the lib's reshow-follow synchronously (before its rAF tick) — setting
      // isAtBottom=false makes its queued scrollToBottom abort.
      if (reshown && !followIntentRef.current) stopScroll();
      if (!resized || !followIntentRef.current) {
        heightAtScroll = h;
        return;
      }
      if (grew && heightAtScroll < h) relockUntil = performance.now() + RELOCK_WINDOW_MS;
      heightAtScroll = h;
      if (grew) relock();
      else follow();
    });
    el.addEventListener("scroll", onScroll, { passive: true });
    ro.observe(el);
    return () => {
      ro.disconnect();
      el.removeEventListener("scroll", onScroll);
    };
  }, [scrollEl, stopScroll, scrollToBottom]);

  // A long block in a card opened to be read (Show all) grows below the reader: stop following, or
  // the growth would carry the view to its last line, away from the first one they asked to read.
  useEffect(() => {
    const el = scrollEl;
    if (!el) return;
    const onExpand = () => stopScroll();
    el.addEventListener(READER_EXPANDS_EVENT, onExpand);
    return () => el.removeEventListener(READER_EXPANDS_EVENT, onExpand);
  }, [scrollEl, stopScroll]);

  // A code block re-flowed and put the reader's line back. Following the chat, and the change took
  // the view no farther from the bottom: keep following. Otherwise that line is the place to keep.
  useEffect(() => {
    const el = scrollEl;
    if (!el) return;
    const onHeld = (event: Event) => {
      if (stickState.isAtBottom && !(event as CustomEvent<boolean>).detail) return;
      stopScroll();
      livePinRef.current?.keepHere();
    };
    el.addEventListener(READER_HELD_EVENT, onHeld);
    return () => el.removeEventListener(READER_HELD_EVENT, onHeld);
  }, [scrollEl, stickState, stopScroll]);

  const handleReply = useCallback((message: ChatMessage) => {
    if (!sessionId || !providerId) return;
    const reply = createReplyReference(message, sessionId, providerId);
    if (reply) onReply?.(reply);
  }, [sessionId, providerId, onReply]);
  /** Quote: a Reply to the selected message carrying only the selected text. */
  const handleQuote = useCallback((messageId: string, text: string) => {
    if (!sessionId || !providerId) return;
    const message = filteredRef.current.find((m) => m.id === messageId);
    const reply = message ? createReplyReference(message, sessionId, providerId) : null;
    if (reply) onReply?.(excerptReply(reply, text));
  }, [sessionId, providerId, onReply]);
  const replyFlashCleanup = useRef<(() => void) | null>(null);
  useEffect(() => () => replyFlashCleanup.current?.(), []);
  /** Scroll to the message at `index` of `filtered` and flash it; false when it is not drawn. */
  const showMessageAt = useCallback((index: number) => {
    const el = scrollElRef.current;
    const target = el?.querySelector<HTMLElement>(`[data-msg-index="${index}"]`);
    if (!el || !target) return false;
    stopScroll();
    takePlace(el);
    replyFlashCleanup.current?.();
    el.scrollTo({ top: el.scrollTop + target.getBoundingClientRect().top - el.getBoundingClientRect().top - 24, behavior: "smooth" });
    target.classList.add("bg-primary/10", "ring-1", "ring-primary/40");
    const clear = () => target.classList.remove("bg-primary/10", "ring-1", "ring-primary/40");
    const timer = setTimeout(clear, 1400);
    replyFlashCleanup.current = () => { clearTimeout(timer); clear(); };
    return true;
  }, [stopScroll]);
  // Every bubble holds this callback and `filtered` is new on every streamed flush, so
  // depending on it re-rendered the whole transcript ten times a second. Only a click reads it.
  const filteredRef = useRef(filtered);
  useLayoutEffect(() => { filteredRef.current = filtered; }, [filtered]);
  const handleJumpToReply = useCallback((reply: ReplyReference) => {
    const list = filteredRef.current;
    const message = resolveReplyMessage(list, reply, sessionId, providerId);
    if (message) showMessageAt(list.indexOf(message));
  }, [sessionId, providerId, showMessageAt]);

  // "Show in chat" from the Review tab, a turn chip or a `?turn=` link: mode-aware, see
  // `use-chat-turn-jump.ts`. A turn this list has not loaded is read from the turn index into
  // the history window, a container of its own laid over this one.
  const history = useHistoryWindow({ projectName, sessionId, providerId });
  // A row pinned here is held against the follow-to-bottom as well (see the pin's `onHold`).
  // Away from the bottom, the reader's place is kept across layout changes above it: a card or a
  // folded line placed there, an answer finalised, history read again. While following, the
  // follower owns the position (`state.isAtBottom` is the follower's own, current flag).
  // Content below the reader getting shorter puts the view at the bottom, and the follower reads that
  // as the reader returning there; nobody asked to follow, so the reader keeps their place instead.
  const readingWhileAway = useCallback(() => !stickState.isAtBottom, [stickState]);
  const livePin = useScrollAnchorPin(scrollEl, undefined, stopScroll, { readingAnchor: readingWhileAway, onLayoutTookOver: stopScroll });
  livePinRef.current = livePin;
  useKeepPlaceAcrossLooks(scrollEl, () => stickState.isAtBottom, livePin.keepHere);
  /** The bottom button and its kin: following again is what the reader asked for. */
  const followBottom = useCallback((options?: Parameters<typeof scrollToBottom>[0]) => {
    livePin.follow();
    return scrollToBottom(options);
  }, [livePin, scrollToBottom]);
  const windowHandle = useRef<HistoryWindowHandle | null>(null);
  useChatTurnJump({
    sessionId, scrollEl, filtered, messagesLoading, stopScroll, handleJumpToEdit, showMessageAt, livePin, history, windowHandle,
  });
  const windowView = history.view.mode === "window" ? history.view : null;
  // While following, growth lands at the bottom before it is drawn (see `follow-bottom-before-paint.ts`).
  const windowUpRef = useRef(false);
  windowUpRef.current = !!windowView;
  useEffect(() => {
    const content = scrollEl?.firstElementChild;
    if (!scrollEl || !content) return;
    return followBottomBeforePaint(scrollEl, content, () =>
      followIntentRef.current && stickState.isAtBottom && !livePinRef.current?.pinned() && !windowUpRef.current);
  }, [scrollEl, stickState]);
  const canMerge = windowView ? canMergeToLive(windowView, filtered, isStreaming) : false;
  const { exit: exitWindow } = history;
  // Hand the reader back to this list at the place the window showed. This list stays laid out
  // under the window (hidden, not removed), so the row can be measured before it is shown again.
  const handleMerge = useCallback((anchor: MergeAnchor | null) => {
    const el = scrollElRef.current;
    const row = el && anchor ? el.querySelector<HTMLElement>(attrSelector("data-turn-start", anchor.key)) : null;
    if (!el || !anchor || !row) return false;
    stopScroll();
    if (anchor.pinned) livePin.pin(row);
    else {
      takePlace(el);
      restoreRow(el, anchor, "data-turn-start");
    }
    exitWindow();
    return true;
  }, [stopScroll, livePin, exitWindow]);
  const handleBackToLatest = useCallback(() => {
    exitWindow();
    livePin.unpin();
    followBottom({ animation: "instant" });
  }, [exitWindow, livePin, followBottom]);
  // The live list has moved on since the jump: something is streaming, or a message arrived.
  const lastLiveId = filtered[filtered.length - 1]?.id ?? null;
  const [enteredAt, setEnteredAt] = useState<string | null | undefined>(undefined);
  const inWindow = !!windowView;
  useEffect(() => {
    setEnteredAt(inWindow ? lastLiveId : undefined);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [inWindow]);
  const liveActivity = isStreaming || (enteredAt !== undefined && lastLiveId !== enteredAt);
  // A message sent from this tab while the window is up returns to the live list, at the bottom,
  // so the sender sees it go out and its answer arrive.
  const localSend = lastLocalSendId(filtered);
  const sendAtEntry = useRef<string | null>(null);
  useEffect(() => {
    if (inWindow) sendAtEntry.current = localSend;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [inWindow]);
  useEffect(() => {
    if (inWindow && localSend && localSend !== sendAtEntry.current) handleBackToLatest();
  }, [inWindow, localSend, handleBackToLatest]);
  // While the window covers the live list, what the agent is waiting on is shown over it instead.
  const pendingQuestion = useMemo(() => (inWindow ? pendingAsyncQuestion(filtered) : null), [inWindow, filtered]);
  // The approval card + "thinking…" indicator ride at the end, inside the scrolled content so
  // stick-to-bottom keeps them in view — the card only while that list is the one on screen.
  const liveApproval = inWindow ? null : pendingApproval;
  const hasTrailing = !!liveApproval || isStreaming;
  // On a phone a waiting card is pinned to the foot of the transcript, its answer buttons last, so
  // they sit in the thumb zone however short the chat is: the content is stretched to the
  // scroller's height and the trailing block pushed down. Only while a card waits, so an ordinary
  // chat keeps its "thinking…" line right under the last message.
  const dockApproval = !!liveApproval;

  // Stable fork handler — avoids new closure per message (preserves MessageBubble memo)
  const handleFork = useCallback((msgContent: string, msgId: string | undefined) => {
    onFork?.(msgContent, msgId);
  }, [onFork]);

  // Stable edit handler — same-tab edit (preserves MessageBubble memo)
  const handleEdit = useCallback((msgContent: string, msgId: string | undefined, ownMsgId?: string) => {
    onEdit?.(msgContent, msgId, ownMsgId);
  }, [onEdit]);

  // Stable dismiss handler — avoids new closure per message (preserves MessageBubble memo)
  const handleDismiss = useCallback((msgId: string) => {
    onDismissMessage?.(msgId);
  }, [onDismissMessage]);

  const errorCount = useMemo(
    () => filtered.reduce((n, m) => (m.role === "system" ? n + 1 : n), 0),
    [filtered],
  );

  // Indices of user messages — powers the up/down message navigation buttons.
  const userIndices = useMemo(
    () => filtered.reduce<number[]>((acc, m, i) => { if (m.role === "user") acc.push(i); return acc; }, []),
    [filtered],
  );

  // Find the topmost message that has an unexpanded compact JSONL path.
  const findTopUnexpandedCompact = useCallback((): { id: string; jsonlPath: string } | null => {
    if (!onExpandCompact || !isCompactExpanded) return null;
    for (const msg of filtered) {
      if (isCompactExpanded(msg.id)) continue;
      // Check user message content for JSONL path
      const path = extractJsonlPath(msg.content || "");
      if (path) return { id: msg.id, jsonlPath: path };
      // Check assistant events for JSONL path
      if (msg.events) {
        for (const ev of msg.events) {
          if (ev.type === "text") {
            const evPath = extractJsonlPath(ev.content || "");
            if (evPath) return { id: msg.id, jsonlPath: evPath };
          }
        }
      }
    }
    return null;
  }, [filtered, onExpandCompact, isCompactExpanded]);

  const topUnexpandedCompact = findTopUnexpandedCompact();
  const canLoadOlderPage = hasOlderHistory && !!onLoadOlderHistory;
  const hasMore = canLoadOlderPage || !!topUnexpandedCompact;

  // Held as two strings rather than as the object. `findTopUnexpandedCompact`
  // runs on every render and answers with a fresh literal, so depending on that
  // object made `loadMore` new every render — and the observer effect below
  // tore the IntersectionObserver down and built another one with it, which
  // during streaming is every token batch. Measured before: 1 observer at
  // mount, +1 per re-render against an unchanged message list.
  const topCompactId = topUnexpandedCompact?.id ?? null;
  const topCompactPath = topUnexpandedCompact?.jsonlPath ?? null;

  // A host's items among the rows, by time; held back above the loaded window while older rows exist.
  const extension = useMemo(() => timeline?.build(filtered) ?? null, [timeline, filtered]);
  const placed = useMemo(() => {
    if (!extension) return null;
    const { before, trailing } = placeTimelineItems(filtered, extension.items, (i) => i.at, { olderHidden: hasMore, keep: (i) => !!i.keep });
    const draw = (item: ChatTimelineItem) => <div key={item.key} className="px-4 pt-4" data-timeline-item="">{item.node}</div>;
    return { before: new Map([...before].map(([i, items]) => [i, items.map(draw)] as const)), trailing: trailing.map(draw) };
  }, [extension, filtered, hasMore]);
  const manualPaging = !!timeline?.manualPaging;

  // Temporary diagnostic (see `scroll-jump-log.ts`): records an upward move the reader did not ask for.
  const jumpContext = useRef<ScrollJumpContext | null>(null);
  jumpContext.current = {
    surface: timeline ? "assistant" : "chat",
    sessionId: sessionId ?? null,
    phase: phase ?? null,
    isStreaming,
    isAtBottom,
    rows: filtered.length,
    lastRowKind: rowKind(filtered[filtered.length - 1]?.id),
    hiddenRows: extension?.hidden?.size ?? 0,
    timelineItems: extension?.items.length ?? 0,
    pinned: !!livePin.pinned(),
    historyWindow: !!windowView,
  };
  const jumpWatch = useRef<ReturnType<typeof watchScrollJumps> | null>(null);
  useEffect(() => {
    if (!scrollEl) return;
    const watch = watchScrollJumps(scrollEl, () => jumpContext.current!);
    jumpWatch.current = watch;
    return () => { watch.stop(); if (jumpWatch.current === watch) jumpWatch.current = null; };
  }, [scrollEl]);
  useLayoutEffect(() => { jumpWatch.current?.commit(); });

  // Fetch pre-compact history from the server (prepends older messages).
  // Older pages of this segment first; only once they are all in does the top of the
  // list reach the compact summary whose pre-compact history can be expanded.
  const loadMore = useCallback(async () => {
    if (autoLoadingCompact) return;
    const load = canLoadOlderPage
      ? onLoadOlderHistory!
      : topCompactId && topCompactPath && onExpandCompact
        ? () => onExpandCompact(topCompactId, topCompactPath)
        : null;
    if (!load) return;
    // Anchor the topmost row so the layout effect above can hold the reading
    // position steady while the skeleton and the older messages go in above it.
    prependAnchorRef.current = scrollEl ? topRowAnchor(scrollEl) : null;
    setAutoLoadingCompact(true);
    setCompactLoadError(null);
    try {
      await load();
    } catch (e) {
      setCompactLoadError(e instanceof Error ? e.message : "Could not load previous conversation");
    } finally {
      // The page itself renders as a transition (`use-chat.ts`); the skeleton leaves with it.
      startTransition(() => setAutoLoadingCompact(false));
    }
  }, [canLoadOlderPage, onLoadOlderHistory, topCompactId, topCompactPath, onExpandCompact, autoLoadingCompact, scrollEl]);

  // Lazy-load older history when a sentinel at the top of the transcript comes
  // into range. This replaces a scroll listener that re-ran its check on every
  // scroll event and — the part that actually failed — could not fire at all
  // when the loaded history was shorter than the viewport, because there was
  // nothing to scroll. `loadMore` guards on `autoLoadingCompact`, so repeat
  // intersections while a fetch is in flight are free.
  const topSentinelRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    const el = scrollEl;
    const sentinel = topSentinelRef.current;
    if (!el || !sentinel || !hasMore || compactLoadError || manualPaging) return;
    // A transcript parked out of sight (its panel unmounted on a project switch) has no height,
    // so its top always reads as in range; loading then grew the chat by a page on every switch
    // back. What the observer says there is set aside and asked again once there is a height:
    // it reports changes only, so a short transcript whose top stayed in range heard nothing.
    let parked = false;
    const io = new IntersectionObserver(
      (entries) => {
        parked = el.clientHeight === 0;
        if (!parked && entries.some((e) => e.isIntersecting)) loadMore();
      },
      // Start the fetch while the top is still three screens away, so on a fast scroll the next
      // segment is there before the reader reaches the top (at 400 px a fast scroll sat at the
      // top waiting for every page). A page that lands short of filling that gap asks again:
      // `loadMore` changes when loading ends, which builds a new observer, which reports again.
      { root: el, rootMargin: "300% 0px 0px 0px" },
    );
    io.observe(sentinel);
    const ro = new ResizeObserver(() => {
      if (!parked || el.clientHeight === 0) return;
      parked = false;
      io.unobserve(sentinel);
      io.observe(sentinel);
    });
    ro.observe(el);
    return () => {
      io.disconnect();
      ro.disconnect();
    };
  }, [scrollEl, hasMore, compactLoadError, loadMore, manualPaging]);

  if (messagesLoading && (!keepStaleWhileLoading || messages.length === 0)) {
    return (
      <div className="flex flex-col items-center justify-center h-full gap-3 text-text-secondary">
        <Bot className="size-10 text-text-subtle animate-pulse" />
        <p className="text-sm">Loading messages...</p>
      </div>
    );
  }

  if (messages.length === 0 && !isStreaming && !extension?.items.length) {
    return (
      <ChatWelcome
        projectName={projectName || ""}
        onSelectSession={onSelectSession || (() => {})}
      />
    );
  }

  return (
    <div className="relative flex-1 overflow-hidden flex flex-col min-h-0" data-chat-list="">
      <TaskTracker projectName={projectName} sessionId={sessionId} messages={messages} />
      {errorCount > 1 && onClearErrors && (
        <div className="absolute top-2 left-0 right-0 z-20 flex justify-center pointer-events-none">
          <button
            type="button"
            onClick={onClearErrors}
            className="pointer-events-auto flex items-center gap-1.5 rounded-full bg-error/15 border border-error/25 px-3 py-1 text-xs text-error hover:bg-error/25 shadow-md backdrop-blur-sm"
          >
            <XCircle className="size-3.5" />
            Clear all errors ({errorCount})
          </button>
        </div>
      )}
      {!windowView && !autoLoadingCompact && compactLoadError && (
        <div className="absolute top-2 left-0 right-0 z-10 flex justify-center">
          <button
            type="button"
            onClick={() => { setCompactLoadError(null); loadMore(); }}
            className="inline-flex items-center gap-1.5 rounded-md border border-border bg-surface px-3 py-2 text-xs text-text-primary hover:bg-surface-hover min-h-[44px] md:min-h-0"
          >
            <AlertCircle className="size-3.5 text-destructive" />
            <span>Could not load previous conversation: {compactLoadError}</span>
            <span className="underline">Retry</span>
          </button>
        </div>
      )}
      {/* The live list stays mounted and laid out under the history window — hidden with
          `visibility`, not `display: none` — so its scroll position, its follow-to-bottom state
          and the hidden-tab guard above see no change while the window is up. */}
      <div className="relative flex-1 min-h-0 flex flex-col">
      <div
        ref={setScrollRef}
        {...{ [GALLERY_ROOT_ATTR]: "" }}
        // `chat-scroll-fade`: what scrolls down to the footer fades out instead of meeting its chips
        // at a hard edge. A mask, not a gradient overlay, so it works over any theme's background.
        className={cn("chat-scroll-fade flex-1 overflow-y-auto overflow-x-hidden [overflow-anchor:none]", dockApproval && "max-md:flex max-md:flex-col")}
        style={{ WebkitOverflowScrolling: "touch", overscrollBehavior: "contain", ...(windowView ? { visibility: "hidden" as const } : null) }}
        aria-hidden={windowView ? true : undefined}
        inert={windowView ? true : undefined}
      >
        <div ref={contentRef as unknown as React.Ref<HTMLDivElement>} className={cn("w-full", dockApproval && "max-md:flex max-md:flex-col max-md:grow")}>
          {/* One block for the rows, so stretching the content above never turns them into flex items. */}
          <div>
          {hasMore && <div ref={topSentinelRef} aria-hidden className="h-px" />}
          {manualPaging && (hasMore || timeline?.hasEarlier) && !autoLoadingCompact && (
            <LoadEarlierButton onClick={() => { if (hasMore) void loadMore(); timeline?.onLoadEarlier?.(); }} />
          )}
          {autoLoadingCompact && <PreCompactSkeleton />}
          <MessageRows
            rows={filtered}
            userOrdinals={userOrdinals}
            userOrdinalOffset={userOrdinalOffset}
            versionMap={versionMap}
            editingMsgId={editingMsgId}
            turnChanges={turnChanges}
            rollupTurns={rollupTurns}
            isStreaming={isStreaming}
            projectName={projectName}
            sessionId={sessionId}
            providerId={providerId}
            historyPredecessorId={historyPredecessorId}
            onReply={onReply ? handleReply : undefined}
            onJumpToReply={handleJumpToReply}
            onJumpToEdit={handleJumpToEdit}
            onFork={onFork ? handleFork : undefined}
            onEdit={onEdit ? handleEdit : undefined}
            actionsLocked={isStreaming}
            onDismiss={onDismissMessage ? handleDismiss : undefined}
            onNavigateVersion={onNavigateVersion}
            bashPartialOutput={bashPartialOutput}
            hidden={extension?.hidden}
            before={placed?.before}
          />
          {placed?.trailing}
          {/* Idle only: once a turn starts the cache question is already answered, and the
              thinking indicator below owns that space. */}
          {!isStreaming && !pendingApproval && (
            <IdleCacheNotice promptCache={promptCache ?? null} />
          )}
          </div>
          {/* The scroll puck sits in the bottom-right corner of this scroller, over whatever is last: 48px of room under
              the last row (56px on a phone, where its hit area is 44px) lets that row scroll clear of it, so it never
              covers a button at the end of a tool card (Stop waiting) or the right end of a waiting card's answers.
              A pinned waiting card hides the puck on a phone, so there the room is the scroll fade's own 12px. */}
          {hasTrailing && (
            <div className={cn("px-4 pt-4 flex flex-col gap-4 select-none", dockApproval ? "max-md:mt-auto max-md:pb-3 md:pb-12" : "pb-12 max-md:pb-14")} data-chat-trailing="">
              {liveApproval && (
                <div className="max-md:order-last" data-live-approval="">
                  <PendingApprovalCard approval={liveApproval} onRespond={onApprovalResponse} projectName={projectName} />
                </div>
              )}
              {isStreaming && <ThinkingIndicator lastMessage={messages[messages.length - 1]} phase={phase} elapsed={connectingElapsed} statusMessage={compactStatus === "compacting" ? "Compacting messages..." : statusMessage} />}
            </div>
          )}
          {/* With nothing trailing, the same room under the last message for the puck and the fade. */}
          {!hasTrailing && <div aria-hidden className="h-12 max-md:h-14" />}
        </div>
      </div>
      {windowView && (
        <ChatHistoryWindow
          view={windowView}
          controls={history}
          canMerge={canMerge}
          onMerge={handleMerge}
          onBackToLatest={handleBackToLatest}
          liveActivity={liveActivity}
          isStreaming={isStreaming}
          projectName={projectName}
          sessionId={sessionId}
          providerId={providerId}
          handleRef={windowHandle}
        />
      )}
      {windowView && (
        <HistoryWindowPendingPrompts approval={pendingApproval} onRespond={onApprovalResponse} question={pendingQuestion} />
      )}
      </div>
      {!windowView && onReply && <SelectionQuoteToolbar root={scrollEl} onQuote={handleQuote} onAskSide={onAskSide} />}
      {!windowView && (
        <ChatFindBar
          root={scrollEl}
          openSignal={findSignal}
          hasOlder={hasMore}
          onLoadOlder={hasMore ? loadMore : undefined}
          loading={autoLoadingCompact}
          loadError={compactLoadError}
        />
      )}
      {!windowView && <ChatScrollNav scrollElement={scrollEl} userIndices={userIndices} scrollToBottom={followBottom} hideOnPhone={dockApproval} />}
    </div>
  );
}
