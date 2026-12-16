import { isDecisionCard } from "@/lib/decision-set/decision-set-model";
import { WaitingDecisionCard } from "../cards/decision-set/waiting-decision-card";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { CheckCircle2, ListChecks } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { TEXT_BUTTON } from "@/lib/control-size";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { applyAssistantCard } from "@/stores/assistant-cards-store";
import { applyOpenCardResult, isReportCard, useOpenCards, resyncOpenCards, useOpenCardsStore } from "@/stores/assistant-open-cards-store";
import { forgetCard } from "@/stores/decision-set-store";
import { cardReplyTarget } from "@/stores/assistant-card-reply-store";
import { dismissAssistantCard } from "@/lib/assistant-cards-api";
import { DISMISSABLE_CARD_KINDS, type AssistantCard as Card } from "../../../../shared/assistant-cards";
import { AssistantCard } from "../cards/assistant-card";
import { CardReplyHostContext } from "../cards/card-reply-host";
import { CardReplyBar } from "../cards/card-reply-bar";
import { CardWindowContext } from "../cards/card-window-context";
import { openCardManagerChat } from "../cards/use-card-action";
import { waitingKind, waitingView, type WaitingKind } from "./window-model";
import { isSendChord, isExtraKind, typeCounts as countTypes, waitingShortcut, waitingSummary } from "./waiting-inbox-model";
import { readWaitingSort, sortedWaitingRows, waitingSections, writeWaitingSort, type WaitingSort } from "./waiting-sort";
import { WaitingListPane } from "./waiting-list-pane";
import { WaitingDetailBar } from "./waiting-detail-bar";
import { WaitingDetailHead } from "./waiting-detail-head";
import { WaitingToast, useInboxToast } from "./waiting-toast";
import { useInboxAnnouncements } from "./use-inbox-announcements";
import { flushHeldAnswers, useHeldAnswers } from "./waiting-held-answers";
import { isUnreadCard, markCardSeen, useSeenCards } from "./waiting-seen-cards";

// The keyboard focus ring of every control in the window is a rule in `globals.css` (`[data-waiting-window] …:focus-visible`).
const WINDOW_CLASS = cn(
  "flex h-full min-h-0 flex-col bg-bg outline-none",
  // Dark: text on the accent is the theme's background colour (white is 3.2:1). Light: primary fills are
  // a touch darker than the accent, which takes white text from 4.5:1 to above 5.
  "[.dark_&]:[--accent-fg:var(--bg-solid)] [--waiting-primary:color-mix(in_srgb,var(--accent)_90%,var(--text))] [&_.bg-primary]:bg-[var(--waiting-primary)]",
);

/**
 * "Waiting on you": every request that needs the user, as one inbox. The list (left) groups them as
 * Urgent / Needs your answer / To read; the detail (right) is the request itself with its answers
 * pinned under it. Answering, dismissing or marking read moves to the next request on its own and says
 * so in a toast. On a phone the list and the detail are screens of their own.
 *
 * In a dark theme white text on the accent is about 3.2:1, so inside this window text on a primary
 * button takes the theme's own background colour instead (`--accent-fg`, the token behind
 * `text-primary-foreground`), which is
 * above 6:1 on every built-in accent; light themes keep white.
 */
export function WaitingWindow({ metadata }: { metadata?: Record<string, unknown> }) {
  const all = useOpenCards();
  const loadError = useOpenCardsStore(s => s.error);
  const heldIds = useHeldAnswers(s => s.ids);
  const seenIds = useSeenCards(s => s.ids);
  const mobile = useIsMobile();
  const [project, setProject] = useState<string | null>(null);
  const [kind, setKind] = useState<WaitingKind | null>(null);
  const [sort, setSort] = useState<WaitingSort>(readWaitingSort);
  const [selected, setSelected] = useState<string | null>(null);
  const [showCard, setShowCard] = useState(false);
  const [reply, setReply] = useState<string | null>(null);
  const [dismissing, setDismissing] = useState(false);
  const [now, setNow] = useState(() => Date.now());
  const lastIndex = useRef(0);
  const section = useRef<HTMLElement>(null);
  const hadFocus = useRef(false);
  const viewed = useRef(new Set<string>());
  const { toast, show, hide } = useInboxToast();
  const closeReply = useCallback(() => setReply(null), []);
  const host = useMemo(() => ({ replyTo: (card: Card) => setReply(id => id === card.id ? null : card.id), inManagerChat: true }), []);
  useEffect(() => {
    setProject(typeof metadata?.waitingProject === "string" ? metadata.waitingProject : null);
    setKind(waitingKind(metadata?.waitingKind));
    setSelected(typeof metadata?.waitingCard === "string" ? metadata.waitingCard : null);
    setShowCard(Boolean(metadata?.waitingCard));
    setReply(null); lastIndex.current = 0;
  }, [metadata?.waitingRequest]);
  useEffect(() => { const t = setInterval(() => setNow(Date.now()), 30_000); return () => clearInterval(t); }, []);
  // Leaving the inbox sends any answer still waiting out its five seconds: it is never lost.
  useEffect(() => () => flushHeldAnswers(), []);

  // A card whose answer is held is hidden at once, so the inbox has already moved on to the next one.
  const waiting = useMemo(() => (all ?? []).filter(c => !heldIds.includes(c.id)), [all, heldIds]);
  // Nothing waits at all: on a phone "You're all caught up" is the screen, not an empty list.
  const empty = all !== null && !waiting.length;
  // The order shown is the order the keys and "2 of 7" walk, whatever the sort.
  const rows = useMemo(() => sortedWaitingRows(waitingView(waiting, project, kind), sort), [waiting, project, kind, sort]);
  let index = rows.findIndex(c => c.id === selected);
  if (index < 0) index = Math.min(lastIndex.current, rows.length - 1);
  lastIndex.current = Math.max(index, 0);
  const current = rows[index];
  useEffect(() => setReply(null), [current?.id]);
  // A request opens at its top: the title is never cut off by what a previous one (or a focus) scrolled.
  useLayoutEffect(() => {
    const top = () => section.current?.querySelectorAll<HTMLElement>("[data-waiting-detail] [data-waiting-scroll]").forEach(el => { el.scrollTop = 0; });
    top();
    const frame = requestAnimationFrame(top);
    return () => cancelAnimationFrame(frame);
  }, [current?.id]);
  const reading = Boolean(current) && (showCard || !mobile);
  useEffect(() => { if (current && reading) { viewed.current.add(current.id); markCardSeen(current.id); } }, [current?.id, reading]);
  // After an answer the tile that had the focus is gone; keep the keys working for the next request.
  useEffect(() => {
    if (hadFocus.current && (!document.activeElement || document.activeElement === document.body)) section.current?.focus({ preventScroll: true });
  }, [current?.id]);

  const projects = useMemo(() => [...new Set(waiting.map(c => c.projectName).filter((p): p is string => p !== null))].sort(), [waiting]);
  const projectCounts = useMemo(() => Object.fromEntries(projects.map(p => [p, waitingView(waiting, p, null).length])), [waiting, projects]);
  const typeCounts = useMemo(() => countTypes(waiting, project), [waiting, project]);
  const unread = useMemo(() => {
    const seen = new Set(seenIds);
    return new Set(rows.filter(c => isUnreadCard(c, seen)).map(c => c.id));
  }, [rows, seenIds]);
  const changed = useCallback((card: Card) => { applyAssistantCard(card); applyOpenCardResult(card); }, []);

  const select = useCallback((card: Card) => { setSelected(card.id); setShowCard(true); setReply(null); }, []);
  const go = (by: number) => { const next = rows[Math.min(rows.length - 1, Math.max(0, index + by))]; if (next && next.id !== current?.id) select(next); };
  const resetFilters = () => { setProject(null); setKind(null); setSelected(null); lastIndex.current = 0; setReply(null); setShowCard(false); resyncOpenCards(); };
  const narrow = (next: () => void) => { next(); setSelected(null); lastIndex.current = 0; setReply(null); setShowCard(false); };
  useInboxAnnouncements({ viewed, show, onRestore: select });

  async function dismiss(card: Card) {
    setDismissing(true);
    try { const result = await dismissAssistantCard(card.id); changed(result.card); forgetCard(card.id); }
    catch (error) { show(error instanceof Error ? error.message : "Could not dismiss this request"); }
    finally { setDismissing(false); }
  }

  function onKeyDown(e: KeyboardEvent<HTMLElement>) {
    const detail = section.current?.querySelector<HTMLElement>("[data-waiting-detail]");
    const inField = !!(e.target as HTMLElement).closest("textarea, input, select, [contenteditable='true'], [role='textbox']");
    // Ctrl+Enter (Cmd+Enter on a Mac) sends the ticked answers of a question, from the list or from inside its field.
    if (isSendChord({ key: e.key, ctrlKey: e.ctrlKey, metaKey: e.metaKey, altKey: e.altKey, shiftKey: e.shiftKey, isComposing: e.nativeEvent.isComposing })) {
      const send = section.current?.querySelector<HTMLButtonElement>("[data-waiting-act='send-answers']");
      if (send && !send.disabled) { e.preventDefault(); send.click(); }
      return;
    }
    // Esc leaves a reply field (the draft stays in it) and gives the keys back to the list: ↑↓ j k, 1–9, E, R.
    if (e.key === "Escape" && inField) {
      e.preventDefault();
      (e.target as HTMLElement).blur();
      section.current?.focus({ preventScroll: true });
      return;
    }
    const action = waitingShortcut({ key: e.key, ctrlKey: e.ctrlKey, metaKey: e.metaKey, altKey: e.altKey, inField }, {
      hasCurrent: reading, isReport: !!current && isReportCard(current), choices: detail?.querySelectorAll("[data-question-option]").length ?? 0,
    });
    if (!action) return;
    e.preventDefault();
    if (action.type === "move") go(action.by);
    else if (action.type === "choose") detail?.querySelector<HTMLElement>(`[data-question-option="${action.index}"]`)?.click();
    else if (action.type === "read") detail?.querySelector<HTMLElement>("[data-waiting-act='read']")?.click();
    else if (action.type === "act") {
      // The same buttons a pointer presses, so every check they make (a confirm before something that cannot be undone,
      // a card that went stale) still happens; a button the card does not have, or that is off, does nothing.
      const button = section.current?.querySelector<HTMLButtonElement>(`[data-waiting-act='${action.act}']`);
      if (button && !button.disabled) button.click();
    } else {
      // Reply: a report's button opens its field; a decision already has its own field, which takes the focus.
      const button = detail?.querySelector<HTMLElement>("[data-waiting-act='reply']");
      if (button) button.click(); else detail?.querySelector<HTMLElement>("[data-decision-reply]")?.focus();
    }
  }

  const win = current ? {
    head: <WaitingDetailHead card={current} now={now} />,
    toast: <WaitingToast toast={toast} onUndone={hide} />,
    reply: reply === current.id ? <CardReplyBar target={cardReplyTarget(current)} onClose={closeReply} onCard={changed} compact /> : null,
    onBack: () => setShowCard(false),
  } : null;
  return <section ref={section} tabIndex={-1} className={WINDOW_CLASS} data-waiting-window="" onKeyDown={onKeyDown}
    onFocusCapture={() => { hadFocus.current = true; }} onBlurCapture={e => { if (e.relatedTarget && !section.current?.contains(e.relatedTarget as Node)) hadFocus.current = false; }}>
    <header className="flex shrink-0 items-center gap-2.5 border-b border-border-soft px-4 py-2.5">
      <span aria-hidden className="grid size-7 shrink-0 place-items-center rounded-lg bg-accent-wash text-primary"><ListChecks className="size-[15px]" /></span>
      <div className="min-w-0"><h1 className="text-sm font-semibold leading-[18px]">Waiting on you</h1><p className="truncate text-[11.5px] leading-4 text-text-secondary" data-waiting-summary="">{all === null ? "Loading…" : waitingSummary(waiting)}</p></div>
    </header>
    <div className="flex min-h-0 flex-1">
      <WaitingListPane loaded={all !== null} error={loadError} groups={waitingSections(rows, sort)} sort={sort} onSort={s => { setSort(s); writeWaitingSort(s); }} total={rows.length} project={project} kind={kind} projects={projects}
        projectCounts={projectCounts} typeCounts={typeCounts} currentId={reading ? current?.id : undefined} unread={unread} now={now} hidden={(showCard && !!current) || empty}
        onType={k => narrow(() => setKind(kind === k ? null : k))} onProject={p => narrow(() => setProject(p))} onKind={k => narrow(() => setKind(k))}
        onSelect={select} onReset={resetFilters} onRetry={resyncOpenCards} />
      <main className={cn("flex min-h-0 min-w-0 flex-1 flex-col bg-bg", (!showCard || !current) && !empty && "max-md:hidden")}>
        {current && win ? <>
          <WaitingDetailBar position={index + 1} total={rows.length} onPrev={() => go(-1)} onNext={() => go(1)} onBack={() => setShowCard(false)}
            onOpenChat={() => openCardManagerChat(current)} openChatDisabled={!current.sessionId} busy={dismissing}
            onDismiss={() => void dismiss(current)} dismissable={current.status === "open" && DISMISSABLE_CARD_KINDS.includes(current.kind)} />
          <div className="min-h-0 flex-1" key={current.id} data-waiting-detail={current.id}>
            <CardReplyHostContext.Provider value={host}><CardWindowContext.Provider value={win}>
              {current.status === "open" && isDecisionCard(current) ? <WaitingDecisionCard card={current} /> : <AssistantCard card={current} onCard={changed} />}
            </CardWindowContext.Provider></CardReplyHostContext.Provider>
          </div></>
          : <div className="relative flex flex-1 flex-col items-center justify-center gap-1.5 p-8 text-center" data-waiting-empty="">
            <span aria-hidden className="grid size-12 place-items-center rounded-[14px] bg-success/15 text-success"><CheckCircle2 className="size-6" /></span>
            <h2 className="mt-2.5 text-[17px] font-semibold">{loadError ? "Could not load requests" : all === null ? "Loading…" : empty ? "You're all caught up" : "Nothing matches these filters"}</h2>
            {!loadError && all !== null && <p className="text-[13px] text-text-secondary">{empty ? "New requests from your managers will show up here." : "Clear the filters to see what is waiting."}</p>}
            {!empty && all !== null && !loadError && (project !== null || kind !== null || isExtraKind(kind)) && <button type="button" className={`${TEXT_BUTTON} mt-2 inline-flex border border-border bg-panel-2`} onClick={resetFilters}>Show everything</button>}
            <div className="absolute inset-x-0 bottom-4 h-0"><WaitingToast toast={toast} onUndone={hide} /></div>
          </div>}
      </main>
    </div>
  </section>;
}
