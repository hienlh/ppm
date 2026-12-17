/**
 * Find in chat: Ctrl/Cmd+F (Keyboard Shortcuts → "Find in Chat") or ··· → Find in chat opens a bar
 * over the transcript. Like Messenger and Telegram the first match is the newest message: Enter steps
 * to an older one, Shift+Enter to a newer one, neither wraps, Escape closes the bar. Past the oldest
 * match on screen Enter opens earlier history itself (`onLoadOlder`, the transcript's own `loadMore`,
 * up to `findTuning.maxPagesPerStep` pages a press) and goes on to the first match found there.
 *
 * Only typing and stepping scroll. A transcript that changes under the bar (a streamed reply, a new
 * message, a page landing above) searches again and keeps the current match by the text node it is
 * in, but never moves the reader (ppm/204: the old effect scrolled back on every refresh).
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { ChevronDown, ChevronUp, Search, X } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { ownsGlobalShortcut } from "@/lib/owns-global-shortcut";
import { useKeybindingsStore } from "@/stores/keybindings-store";
import { findCountLabel, findRanges, findTuning, MAX_FIND_MATCHES, paintMatches, stepIndex, topRowId } from "@/lib/chat-find";
import { takePlace } from "./scroll-row-anchor";

/** Where a match is, kept as plain values: a live `Range` moves when its text node is rewritten. */
interface HitKey { node: Node; offset: number }
const keyOf = (r: Range): HitKey => ({ node: r.startContainer, offset: r.startOffset });
const sameHit = (a: HitKey | undefined, b: HitKey | undefined) => !!a && !!b && a.node === b.node && a.offset === b.offset;

/** What the bar says under the box about opening older history. */
type OlderState = "idle" | "searching" | "capped" | "end";

export function ChatFindBar({ root, openSignal, hasOlder, onLoadOlder, loading, loadError }: {
  /** The transcript's scroll element: what is searched, and where the shortcut's owner is read. */
  root: HTMLElement | null;
  /** Bumped by the chat's ··· menu. */
  openSignal?: number;
  /** More history can be opened: older pages, or folded segments (`hasMore` in message-list.tsx). */
  hasOlder?: boolean;
  /** Opens the next piece of older history and holds the reader's place; it may return before it lands. */
  onLoadOlder?: () => unknown;
  /** A load of older history is already running (the transcript's own sentinel started it): wait for it. */
  loading?: boolean;
  /** Why the last attempt to open older history failed. */
  loadError?: string | null;
}) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [ranges, setRanges] = useState<Range[]>([]);
  const [index, setIndex] = useState(-1);
  const [older, setOlder] = useState<OlderState>("idle");
  const input = useRef<HTMLInputElement>(null);
  // Focus once the bar is on screen: opened from the menu, `show` runs in an effect and a frame
  // callback could fire before the input exists, leaving the box open with no caret.
  const [focusTick, setFocusTick] = useState(0);

  // Read by async work and timers, which must see the latest without being rebuilt.
  const rangesRef = useRef<Range[]>([]);
  const keysRef = useRef<HitKey[]>([]);
  const indexRef = useRef(-1);
  const queryRef = useRef("");
  const hasOlderRef = useRef(hasOlder);
  const loadErrorRef = useRef(loadError);
  const loadingRef = useRef(loading);
  const onLoadOlderRef = useRef(onLoadOlder);
  hasOlderRef.current = hasOlder;
  loadErrorRef.current = loadError;
  loadingRef.current = loading;
  onLoadOlderRef.current = onLoadOlder;
  queryRef.current = query;
  /** Set by typing and stepping only: the next paint scrolls to the current match. */
  const scrollNext = useRef(false);
  /** The run of "open older pages and look again" in progress, if any. */
  const run = useRef<{ cancelled: boolean } | null>(null);

  const show = useCallback(() => {
    setOpen(true);
    setFocusTick((n) => n + 1);
  }, []);

  useEffect(() => {
    if (!focusTick) return;
    input.current?.focus();
    input.current?.select();
  }, [focusTick]);

  useEffect(() => { if (openSignal) show(); }, [openSignal, show]);

  // The shortcut: only for the chat that owns the keyboard, and only from the page or inside the
  // chat, so the editor and the terminal keep their own Ctrl+F.
  useEffect(() => {
    if (!root) return;
    const doc = root.ownerDocument;
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || !useKeybindingsStore.getState().matchesEvent(e, "chat-find")) return;
      const active = doc.activeElement;
      const chat = root.closest<HTMLElement>("[data-onboarding='chat']") ?? root;
      if (active && active !== doc.body && !chat.contains(active)) return;
      if (!ownsGlobalShortcut(root)) return;
      e.preventDefault();
      show();
    };
    doc.addEventListener("keydown", onKey);
    return () => doc.removeEventListener("keydown", onKey);
  }, [root, show]);

  const cancelRun = useCallback(() => {
    if (run.current) run.current.cancelled = true;
    run.current = null;
  }, []);
  useEffect(() => cancelRun, [cancelRun]);

  const put = useCallback((found: Range[], at: number) => {
    rangesRef.current = found;
    keysRef.current = found.map(keyOf);
    indexRef.current = at;
    setRanges(found);
    setIndex(at);
  }, []);

  /** A new query: start at the newest match, and scroll to it. */
  const search = useCallback((q: string) => {
    cancelRun();
    const found = root && q.trim() ? findRanges(root, q) : [];
    scrollNext.current = found.length > 0;
    put(found, found.length === 0 ? -1 : 0);
    setOlder("idle");
  }, [root, put, cancelRun]);

  /** The transcript changed: search again and stay on the match that was current. Never scrolls. */
  const refresh = useCallback((q: string) => {
    const found = root && q.trim() ? findRanges(root, q) : [];
    const was = keysRef.current[indexRef.current];
    const keys = found.map(keyOf);
    const same = was ? keys.findIndex((k) => sameHit(k, was)) : -1;
    // With no current match (the query found nothing yet) a match arriving does not become current: the
    // next Enter goes to it and scrolls there.
    const at = found.length === 0 || indexRef.current < 0 ? -1 : same >= 0 ? same : Math.min(indexRef.current, found.length - 1);
    put(found, at);
  }, [root, put]);

  // Search as you type, a beat after the last key.
  useEffect(() => {
    if (!open) return;
    const t = setTimeout(() => search(query), 120);
    return () => clearTimeout(t);
  }, [open, query, search]);

  // New messages, a streamed reply, an expanded card: search again, keeping the place.
  useEffect(() => {
    const el = root;
    if (!open || !el || !query.trim()) return;
    let t: ReturnType<typeof setTimeout> | undefined;
    const obs = new MutationObserver(() => {
      clearTimeout(t);
      t = setTimeout(() => refresh(query), 300);
    });
    obs.observe(el, { childList: true, subtree: true, characterData: true });
    return () => { clearTimeout(t); obs.disconnect(); };
  }, [open, query, refresh, root]);

  useEffect(() => {
    paintMatches(open ? ranges : [], index);
    if (!scrollNext.current) return;
    scrollNext.current = false;
    const range = open && index >= 0 ? ranges[index] : undefined;
    const found = range?.startContainer.parentElement;
    if (!found) return;
    takePlace(found);
    found.scrollIntoView({ block: "center" });
  }, [open, ranges, index]);
  useEffect(() => () => paintMatches([], -1), []);

  /**
   * Past the oldest match on screen: open earlier history, a piece at a time, until a match turns up
   * above the current one, the history ends, a load fails, the cap is reached or the run is cancelled.
   * The loader is read afresh each round (`loadMore` closes over what is loading and which segment is
   * next), and a load the transcript started itself is waited for rather than asked for again.
   */
  const searchOlder = useCallback(async () => {
    const el = root;
    if (!el || !onLoadOlderRef.current) return;
    cancelRun();
    const mine = { cancelled: false };
    run.current = mine;
    setOlder("searching");
    const pause = (ms: number) => new Promise((r) => setTimeout(r, ms));
    /** A match above the current one, once the transcript has what it has: select it, or keep the list fresh. */
    const look = (): boolean => {
      const found = findRanges(el, queryRef.current);
      const was = keysRef.current[indexRef.current];
      const cur = was ? found.findIndex((r) => sameHit(keyOf(r), was)) : -1;
      if (found.length > cur + 1 && (cur >= 0 || indexRef.current < 0)) {
        scrollNext.current = true;
        put(found, cur + 1);
        return true;
      }
      if (found.length > 0 && cur >= 0) put(found, cur);
      return false;
    };
    const finish = (state: OlderState) => { if (run.current === mine) run.current = null; setOlder(state); };
    for (let page = 0; page < findTuning.maxPagesPerStep; page++) {
      if (loadingRef.current) {
        for (let waited = 0; loadingRef.current && waited < findTuning.loadingWaitMs && !mine.cancelled; waited += 25) await pause(25);
        if (mine.cancelled) return;
        if (look()) return finish("idle");
      }
      if (!hasOlderRef.current) return finish("end");
      const load = onLoadOlderRef.current;
      if (!load) return finish("idle");
      const before = { top: topRowId(el), more: hasOlderRef.current, error: loadErrorRef.current };
      try { await load(); } catch { /* the transcript reports its own failure through loadError */ }
      // The page lands after the call returns (it is drawn in a transition), or never when another
      // load was already in flight: wait for the top row, the flag or a new error to change (a stale
      // error clearing is the load starting, not a page).
      for (let waited = 0; waited < findTuning.pageWaitMs && !mine.cancelled; waited += 25) {
        if (topRowId(el) !== before.top || hasOlderRef.current !== before.more
          || (!!loadErrorRef.current && loadErrorRef.current !== before.error)) break;
        await pause(25);
      }
      if (mine.cancelled) return;
      if (loadErrorRef.current) return finish("idle");
      if (look()) return finish("idle");
      if (!hasOlderRef.current) return finish("end");
    }
    finish("capped");
  }, [root, put, cancelRun]);

  /** +1 = older (Enter), -1 = newer (Shift+Enter). */
  const step = (d: 1 | -1) => {
    if (!queryRef.current.trim()) return; // an empty box finds nothing, however much history there is
    const n = rangesRef.current.length;
    const at = indexRef.current;
    cancelRun(); // a run still going would move the view later, away from where this step puts it
    const next = stepIndex(at, n, d);
    if (next !== at) {
      scrollNext.current = true;
      indexRef.current = next;
      setIndex(next);
      setOlder("idle");
      return;
    }
    if (d < 0) { setOlder("idle"); return; }
    // At the oldest match on screen, or with none: open earlier history if there is some.
    if (hasOlderRef.current && onLoadOlderRef.current) void searchOlder();
    else if (n > 0) setOlder("end");
  };

  if (!open) return null;
  const close = () => { cancelRun(); setOpen(false); setOlder("idle"); put([], -1); };
  const note = loadError && hasOlder ? loadError
    : older === "searching" ? "Searching older…"
    : older === "end" ? "No more results"
    : null;
  const iconButton = "flex size-6 items-center justify-center rounded text-text-subtle hover:bg-surface-hover hover:text-text-primary disabled:opacity-40 max-md:size-[22px]";

  return (
    <div
      data-chat-find-bar=""
      role="search"
      className={cn(
        "absolute right-3 top-2 z-20 flex w-80 max-w-[calc(100%-1.5rem)] flex-col gap-1 rounded-lg border border-border bg-surface-elevated px-2 py-1.5 shadow-lg",
        "max-md:left-2 max-md:right-2 max-md:w-auto max-md:max-w-none",
      )}
    >
      <div className="flex items-center gap-1.5">
        <Search className="size-3.5 shrink-0 text-text-subtle" />
        <input
          ref={input}
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") { e.preventDefault(); step(e.shiftKey ? -1 : 1); }
            else if (e.key === "Escape") { e.preventDefault(); close(); }
          }}
          placeholder="Find in chat"
          aria-label="Find in chat"
          className="min-w-0 flex-1 bg-transparent text-sm text-text-primary placeholder:text-text-subtle focus:outline-none"
        />
        <span className="shrink-0 text-[11px] tabular-nums text-text-subtle" aria-live="polite" data-chat-find-count="">
          {query.trim() ? findCountLabel(index, ranges.length, ranges.length >= MAX_FIND_MATCHES || !!hasOlder) : ""}
        </span>
        {/* Older messages are above, as in Messenger and Telegram: ↑ is older (Enter), ↓ is newer (Shift+Enter). */}
        <button type="button" className={iconButton} onClick={() => step(1)} disabled={!query.trim() || (ranges.length === 0 && !(hasOlder && onLoadOlder))} aria-label="Older match" title="Older match (Enter)">
          <ChevronUp className="size-3.5" />
        </button>
        <button type="button" className={iconButton} onClick={() => step(-1)} disabled={ranges.length === 0} aria-label="Newer match" title="Newer match (Shift+Enter)">
          <ChevronDown className="size-3.5" />
        </button>
        <button type="button" className={iconButton} onClick={close} aria-label="Close find" title="Close (Esc)">
          <X className="size-3.5" />
        </button>
      </div>
      {note && <p className="text-[11px] text-text-subtle" role="status" data-chat-find-note="">{note}</p>}
      {older === "capped" && !(loadError && hasOlder) && (
        <p className="text-[11px] text-text-subtle" role="status" data-chat-find-note="">
          <button type="button" className="text-primary hover:underline" onClick={() => step(1)}>Keep searching older</button>
        </p>
      )}
      {hasOlder && onLoadOlder && (older !== "capped" || !!loadError) && (
        <p className="text-[11px] text-text-subtle">
          <button type="button" className="text-primary hover:underline" onClick={() => { void onLoadOlder(); }}>Load earlier messages</button>
        </p>
      )}
    </div>
  );
}
