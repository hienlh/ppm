/**
 * Find in chat: Ctrl/Cmd+F (Keyboard Shortcuts → "Find in Chat") or ··· → Find in chat opens a bar
 * over the transcript. Enter and Shift+Enter step through the matches, Escape closes it. Only the
 * messages loaded on screen are searched; when older ones exist the bar offers to load them.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { ChevronDown, ChevronUp, Search, X } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { ownsGlobalShortcut } from "@/lib/owns-global-shortcut";
import { useKeybindingsStore } from "@/stores/keybindings-store";
import { findCountLabel, findRanges, MAX_FIND_MATCHES, paintMatches, stepIndex } from "@/lib/chat-find";
import { takePlace } from "./scroll-row-anchor";

export function ChatFindBar({ root, openSignal, hasOlder, onLoadOlder }: {
  /** The transcript's scroll element: what is searched, and where the shortcut's owner is read. */
  root: HTMLElement | null;
  /** Bumped by the chat's ··· menu. */
  openSignal?: number;
  hasOlder?: boolean;
  onLoadOlder?: () => void;
}) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [ranges, setRanges] = useState<Range[]>([]);
  const [index, setIndex] = useState(-1);
  const input = useRef<HTMLInputElement>(null);
  // Focus once the bar is on screen: opened from the menu, `show` runs in an effect and a frame
  // callback could fire before the input exists, leaving the box open with no caret.
  const [focusTick, setFocusTick] = useState(0);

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

  const search = useCallback((q: string, keepNear = false) => {
    const el = root;
    const found = el && q.trim() ? findRanges(el, q) : [];
    setRanges(found);
    setIndex((prev) => (found.length === 0 ? -1 : keepNear ? Math.min(Math.max(prev, 0), found.length - 1) : 0));
  }, [root]);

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
      t = setTimeout(() => search(query, true), 300);
    });
    obs.observe(el, { childList: true, subtree: true, characterData: true });
    return () => { clearTimeout(t); obs.disconnect(); };
  }, [open, query, search, root]);

  useEffect(() => {
    paintMatches(open ? ranges : [], index);
    const range = open && index >= 0 ? ranges[index] : undefined;
    const found = range?.startContainer.parentElement;
    if (!found) return;
    takePlace(found);
    found.scrollIntoView({ block: "center" });
  }, [open, ranges, index]);
  useEffect(() => () => paintMatches([], -1), []);

  if (!open) return null;
  const close = () => { setOpen(false); setRanges([]); setIndex(-1); };
  const step = (d: 1 | -1) => setIndex((i) => stepIndex(i, ranges.length, d));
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
          {query.trim() ? findCountLabel(index, ranges.length, ranges.length >= MAX_FIND_MATCHES) : ""}
        </span>
        <button type="button" className={iconButton} onClick={() => step(-1)} disabled={ranges.length === 0} aria-label="Previous match" title="Previous match (Shift+Enter)">
          <ChevronUp className="size-3.5" />
        </button>
        <button type="button" className={iconButton} onClick={() => step(1)} disabled={ranges.length === 0} aria-label="Next match" title="Next match (Enter)">
          <ChevronDown className="size-3.5" />
        </button>
        <button type="button" className={iconButton} onClick={close} aria-label="Close find" title="Close (Esc)">
          <X className="size-3.5" />
        </button>
      </div>
      {hasOlder && onLoadOlder && (
        <p className="text-[11px] text-text-subtle">
          Searches the messages loaded here.{" "}
          <button type="button" className="text-primary hover:underline" onClick={onLoadOlder}>Load earlier messages</button>
        </p>
      )}
    </div>
  );
}
