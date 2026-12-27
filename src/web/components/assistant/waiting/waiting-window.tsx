import { isDecisionCard } from "@/lib/decision-set/decision-set-model";
import { WaitingDecisionCard } from "../cards/decision-set/waiting-decision-card";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { CheckCircle2, ListChecks } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { TEXT_BUTTON } from "@/lib/control-size";
import { useElementWidth } from "@/hooks/use-element-width";
import { applyAssistantCard } from "@/stores/assistant-cards-store";
import { applyOpenCardResult, isReportCard, useOpenCards, resyncOpenCards, useOpenCardsStore } from "@/stores/assistant-open-cards-store";
import { forgetCard } from "@/stores/decision-set-store";
import { cardReplyTarget } from "@/stores/assistant-card-reply-store";
import { dismissAssistantCard, fetchAssistantCard } from "@/lib/assistant-cards-api";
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
import { resolveSelection } from "./waiting-selection-model";
import { WaitingRail } from "./waiting-rail";
import { waitingLayout } from "./waiting-layout";
import { WaitingDetailBar } from "./waiting-detail-bar";
import { WaitingDetailHead } from "./waiting-detail-head";
import { WaitingToast, useInboxToast } from "./waiting-toast";
import { useInboxAnnouncements } from "./use-inbox-announcements";
import { WaitingKeyHint } from "./waiting-key-hint";
import { clearKeySelection, getKeySelection, selectKeyStep, setKeySelection } from "./waiting-key-selection";
import { isUnreadCard, markCardSeen, useSeenCards } from "./waiting-seen-cards";
import { useWaitingSnooze } from "./use-waiting-snooze";
import { WaitingAwaitingSection } from "./waiting-awaiting-section";
import { isAwaitingCard, useAwaitingCards } from "@/stores/assistant-awaiting-cards-store";

// The keyboard focus ring of every control in the window is a rule in `globals.css` (`[data-waiting-window] …:focus-visible`).
const WINDOW_CLASS = cn(
  "@container/win relative flex h-full min-h-0 w-full flex-col bg-bg outline-none",
  // Dark: text on the accent is the theme's background colour (white is 3.2:1). Light: primary fills are
  // a touch darker than the accent, which takes white text from 4.5:1 to above 5.
  "[.dark_&]:[--accent-fg:var(--bg-solid)] [--waiting-primary:color-mix(in_srgb,var(--accent)_90%,var(--text))] [&_.bg-primary]:bg-[var(--waiting-primary)]",
  // Two surfaces only: `bg-bg` is the window, `bg-panel` is whatever sits on it (the open row, tiles, fields, the working-chat box).
  // The shared card parts drawn inside (working chat, draft figure) ask for `bg-panel-2`, which in a dark theme is a third, lighter level.
  "[&_.bg-panel-2]:bg-panel",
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
  const seenIds = useSeenCards(s => s.ids);
  const [project, setProject] = useState<string | null>(null);
  const [kind, setKind] = useState<WaitingKind | null>(null);
  const [sort, setSort] = useState<WaitingSort>(readWaitingSort);
  const [selected, setSelected] = useState<string | null>(() => typeof metadata?.waitingCard === "string" ? metadata.waitingCard : null);
  const [linked, setLinked] = useState<Card | null>(null);
  const [linkError, setLinkError] = useState<string | null>(null);
  const [linkId, setLinkId] = useState<string | null>(() => typeof metadata?.waitingCard === "string" && !all?.some(card => card.id === metadata.waitingCard) ? metadata.waitingCard : null);
  const [showCard, setShowCard] = useState(Boolean(metadata?.waitingCard));
  const [reply, setReply] = useState<string | null>(null);
  const [dismissing, setDismissing] = useState(false);
  const [now, setNow] = useState(() => Date.now());
  // The ids as the user last saw them while the open request was in the list: where its neighbour is once it leaves.
  const walked = useRef<string[]>([]);
  const section = useRef<HTMLElement>(null);
  // The layout follows the window's own width (a floating window dragged to any size, a tab in a narrow panel, a phone's
  // whole screen), never the viewport: a narrow panel on a wide monitor is not a phone.
  const layout = waitingLayout(useElementWidth(section));
  const mobile = layout === "narrow";
  // Medium: the collapsed sidebar opens as the full list over the request.
  const [railOpen, setRailOpen] = useState(false);
  useEffect(() => { if (layout !== "medium") setRailOpen(false); }, [layout]);
  const hadFocus = useRef(false);
  const viewed = useRef(new Set<string>());
  const { toast, show } = useInboxToast();
  const closeReply = useCallback(() => setReply(null), []);
  const host = useMemo(() => ({ replyTo: (card: Card) => setReply(id => id === card.id ? null : card.id), inManagerChat: true }), []);
  useEffect(() => {
    setProject(typeof metadata?.waitingProject === "string" ? metadata.waitingProject : null);
    setKind(waitingKind(metadata?.waitingKind));
    setSelected(typeof metadata?.waitingCard === "string" ? metadata.waitingCard : null);
    const id = typeof metadata?.waitingCard === "string" ? metadata.waitingCard : null;
    const missingId = id && !all?.some(card => card.id === id) ? id : null;
    setLinkId(missingId); setLinked(null); setLinkError(null);
    let cancelled = false;
    if (missingId) fetchAssistantCard(missingId).then(({ card }) => { if (!cancelled) setLinked(card); }).catch(() => { if (!cancelled) setLinkError("This card could not be loaded."); });
    setShowCard(Boolean(id));
    setReply(null); walked.current = [];
    return () => { cancelled = true; };
  }, [metadata?.waitingRequest]);
  useEffect(() => { const t = setInterval(() => setNow(Date.now()), 30_000); return () => clearInterval(t); }, []);
  // What the user sent leaves the list the moment the server takes it, and the inbox opens the next one in the walking order.
  const waiting = useMemo(() => all ?? [], [all]);
  // Nothing waits at all: on a phone "You're all caught up" is the screen, not an empty list.
  const empty = all !== null && !waiting.length;
  // The order shown is the order the keys and "2 of 7" walk, whatever the sort.
  const rows = useMemo(() => sortedWaitingRows(waitingView(waiting, project, kind), sort), [waiting, project, kind, sort]);
  // What is open never changes by itself (waiting-selection-model.ts): a card that arrives or sorts differently does not take the
  // screen. When the open request leaves, its neighbour opens, and the choice is pinned so a card that left and returns later
  // cannot take it back. An empty list pins nothing.
  const rowIds = useMemo(() => rows.map(c => c.id), [rows]);
  const shownId = linkId ? selected : resolveSelection({ selected, rowIds, order: walked.current });
  const index = shownId === null ? -1 : rowIds.indexOf(shownId);
  const current = rows[index] ?? (linkId === selected ? linked ?? undefined : undefined);
  useEffect(() => { if (!linkId && shownId !== null && shownId !== selected) setSelected(shownId); }, [linkId, shownId, selected]);
  useEffect(() => { if (index >= 0) walked.current = rowIds; }, [rowIds, index]);
  useEffect(() => setReply(null), [current?.id]);
  // A selection made with the keys belongs to one request: moving to another (or answering, or leaving) drops it.
  useEffect(() => { clearKeySelection(); return clearKeySelection; }, [current?.id]);
  // A request opens at its top: the title is never cut off by what a previous one (or a focus) scrolled.
  useLayoutEffect(() => {
    const top = () => section.current?.querySelectorAll<HTMLElement>("[data-waiting-detail] [data-waiting-scroll]").forEach(el => { el.scrollTop = 0; });
    top();
    const frame = requestAnimationFrame(top);
    return () => cancelAnimationFrame(frame);
  }, [current?.id]);
  const reading = Boolean(current) && (showCard || !mobile);
  useEffect(() => { if (current && reading) { viewed.current.add(current.id); markCardSeen(current.id); } }, [current?.id, reading]);
  // On a phone the list is hidden while a request is open, and the row that was tapped is hidden with it: the focus then falls to the
  // page, and every key after the first would miss the window. The window itself takes the focus when the detail opens.
  useEffect(() => { if (mobile && showCard && current) section.current?.focus({ preventScroll: true }); }, [mobile, showCard, current?.id]);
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
  const changed = useCallback((card: Card) => { setLinked(old => old?.id === card.id ? card : old); applyAssistantCard(card); applyOpenCardResult(card); }, []);

  const select = useCallback((card: Card) => { setRailOpen(false); clearKeySelection(); setLinkId(null); setLinked(null); setSelected(card.id); setShowCard(true); setReply(null); }, []);
  const go = (by: number) => { const next = rows[Math.min(rows.length - 1, Math.max(0, index + by))]; if (next && next.id !== current?.id) select(next); };
  const resetFilters = () => { setLinkId(null); setLinked(null); setProject(null); setKind(null); setSelected(null); walked.current = []; setReply(null); setShowCard(false); resyncOpenCards(); };
  const narrow = (next: () => void) => { setLinkId(null); setLinked(null); next(); setSelected(null); walked.current = []; setReply(null); setShowCard(false); };
  useInboxAnnouncements({ viewed, show });
  // A snoozed card, or one answered in words that waits for the manager, opens like a linked one: it is not in the list.
  const openSnoozed = useCallback((card: Card) => { setRailOpen(false); clearKeySelection(); setLinkId(card.id); setLinked(card); setSelected(card.id); setShowCard(true); setReply(null); }, []);
  const snooze = useWaitingSnooze({ current, sheet: mobile, now, changed, show, open: openSnoozed });
  const awaitingCards = useAwaitingCards();
  const footer = <>
    <WaitingAwaitingSection cards={awaitingCards ?? []} now={now} currentId={current?.id} onSelect={openSnoozed} />
    {snooze.section}
  </>;

  async function dismiss(card: Card) {
    setDismissing(true);
    try { const result = await dismissAssistantCard(card.id, card.payload.rev ?? 0); changed(result.card); forgetCard(card.id); }
    catch (error) { show(error instanceof Error ? error.message : "Could not dismiss this request"); }
    finally { setDismissing(false); }
  }

  function onKeyDown(e: KeyboardEvent<HTMLElement>) {
    const target = e.target as HTMLElement;
    const detail = section.current?.querySelector<HTMLElement>("[data-waiting-detail]");
    const inField = !!target.closest("textarea, input, select, [contenteditable='true'], [role='textbox']");
    const action = waitingShortcut({ key: e.key, ctrlKey: e.ctrlKey, metaKey: e.metaKey, altKey: e.altKey, inField }, {
      hasCurrent: reading, isReport: !!current && isReportCard(current), choices: detail?.querySelectorAll("[data-question-option]").length ?? 0,
    });
    const live = (selector: string) => {
      const el = section.current?.querySelector<HTMLButtonElement>(selector);
      return el && !el.disabled ? el : null;
    };
    // Select, then Enter: a digit, A or D only selects (drawn on the tile or the button, with a hint); Enter sends it, Esc drops it.
    // Ctrl/Cmd+Enter sends the selected answer or the ticked ones, from the list or from inside a field. The focus on a button of
    // the detail keeps plain Enter for that button.
    const step = selectKeyStep(e.nativeEvent, {
      inField,
      neutral: !target.closest("button, a, summary, select, [role='tab']") || !!target.closest("[data-waiting-item]"),
      selection: getKeySelection(),
      sendReady: !!live("[data-waiting-act='send-answers']"),
      choiceSends: index => {
        const tile = detail?.querySelector<HTMLButtonElement>(`[data-question-option="${index}"]`);
        return !tile || tile.disabled ? null : tile.hasAttribute("data-sends");
      },
      actReady: act => !!live(`[data-waiting-act='${act}']`),
    }, action);
    if (step) {
      e.preventDefault();
      if (step.type === "arm") setKeySelection(step.selection);
      else if (step.type === "toggle") detail?.querySelector<HTMLElement>(`[data-question-option="${step.index}"]`)?.click();
      else if (step.type === "cancel") clearKeySelection();
      else if (step.type === "send-answers") live("[data-waiting-act='send-answers']")?.click();
      else {
        // The same tile or button a pointer presses, so every check it makes (a confirm before something that cannot be undone,
        // a card that went stale) still happens; one that is gone or off does nothing.
        const selection = getKeySelection();
        clearKeySelection();
        if (selection?.kind === "choice") live("[data-waiting-act='send-selected']")?.click();
        else if (selection?.kind === "act") live(`[data-waiting-act='${selection.act}']`)?.click();
      }
      return;
    }
    if (isSendChord({ key: e.key, ctrlKey: e.ctrlKey, metaKey: e.metaKey, altKey: e.altKey, shiftKey: e.shiftKey, isComposing: e.nativeEvent.isComposing })) return;
    // Esc leaves a reply field (the draft stays in it) and gives the keys back to the list: ↑↓ j k, 1–9, E, R.
    if (e.key === "Escape" && inField) {
      e.preventDefault();
      target.blur();
      section.current?.focus({ preventScroll: true });
      return;
    }
    if (!action) return;
    e.preventDefault();
    // Every key that is not a selection acts at once and drops any selection (moving to another request included).
    clearKeySelection();
    if (action.type === "move") go(action.by);
    else if (action.type === "read") detail?.querySelector<HTMLElement>("[data-waiting-act='read']")?.click();
    else if (action.type === "act") {
      // C (ask for changes), X (dismiss), O (open chat): the buttons a pointer presses. Allow/Approve and Deny/Revert are
      // selected, not pressed, so they only get here when the card has no such button: nothing happens.
      if (action.act !== "approve" && action.act !== "decline") live(`[data-waiting-act='${action.act}']`)?.click();
    } else if (action.type === "reply") {
      // Reply: a report's button opens its field; a decision already has its own field, which takes the focus.
      const button = detail?.querySelector<HTMLElement>("[data-waiting-act='reply']");
      if (button) button.click(); else detail?.querySelector<HTMLElement>("[data-decision-reply]")?.focus();
    }
  }

  const win = current ? {
    head: <WaitingDetailHead card={current} now={now} />,
    toast: <WaitingToast toast={toast} />,
    hint: <WaitingKeyHint />,
    reply: reply === current.id ? <CardReplyBar target={cardReplyTarget(current)} onClose={closeReply} onCard={changed} compact /> : null,
    onBack: () => setShowCard(false),
  } : null;
  return <section ref={section} tabIndex={-1} className={WINDOW_CLASS} data-waiting-window="" data-waiting-layout={layout} onKeyDown={onKeyDown}
    onFocusCapture={e => { hadFocus.current = true; if ((e.target as HTMLElement).closest("textarea, input, [contenteditable='true'], [role='textbox']")) clearKeySelection(); }} onBlurCapture={e => { if (e.relatedTarget && !section.current?.contains(e.relatedTarget as Node)) hadFocus.current = false; }}>
    <header className="flex shrink-0 items-center gap-2.5 border-b border-border-soft px-4 py-2.5">
      <span aria-hidden className="grid size-7 shrink-0 place-items-center rounded-lg bg-accent-wash text-primary"><ListChecks className="size-[15px]" /></span>
      <div className="min-w-0"><h1 className="text-sm font-semibold leading-[18px]">Waiting on you</h1><p className="truncate text-[11.5px] leading-4 text-text-secondary" data-waiting-summary="">{all === null ? "Loading…" : waitingSummary(waiting)}</p></div>
    </header>
    <div className="relative flex min-h-0 flex-1">
      {layout === "medium" && <WaitingRail rows={rows} currentId={reading ? current?.id : undefined} unread={unread} open={railOpen} onToggle={() => setRailOpen(o => !o)} onSelect={select} />}
      {layout === "medium" && railOpen && <button type="button" aria-label="Close the list" tabIndex={-1} onClick={() => setRailOpen(false)} className="absolute inset-0 z-20 bg-black/30" data-waiting-rail-backdrop="" />}
      {(layout !== "medium" || railOpen) && <WaitingListPane layout={layout} loaded={all !== null} error={loadError} groups={waitingSections(rows, sort)} sort={sort} onSort={s => { setSort(s); writeWaitingSort(s); }} total={rows.length} project={project} kind={kind} projects={projects}
        projectCounts={projectCounts} typeCounts={typeCounts} currentId={reading ? current?.id : undefined} unread={unread} now={now} hidden={(showCard && !!current) || empty}
        onType={k => narrow(() => setKind(kind === k ? null : k))} onProject={p => narrow(() => setProject(p))} onKind={k => narrow(() => setKind(k))}
        onSelect={select} onReset={resetFilters} onRetry={resyncOpenCards} footer={footer} />}
      <main className={cn("flex min-h-0 min-w-0 flex-1 flex-col bg-bg", layout === "narrow" && (!showCard || !current) && !empty && "hidden")}>
        {current && win ? <>
          <WaitingDetailBar position={index + 1} total={rows.length} onPrev={() => go(-1)} onNext={() => go(1)} onBack={() => setShowCard(false)}
            onOpenChat={() => openCardManagerChat(current)} openChatDisabled={!current.sessionId} busy={dismissing}
            onDismiss={() => void dismiss(current)} dismissable={current.status !== "open" || DISMISSABLE_CARD_KINDS.includes(current.kind)}
            onSnooze={snooze.toggle} snoozable={snooze.snoozable} snoozeOpen={snooze.menuOpen} snoozeMenu={snooze.menu} />
          {/* A column: the line above a finished card takes its own height and the card the rest, so the card's bottom row
              (actions and reply field) is never pushed below the window. */}
          <div className="flex min-h-0 flex-1 flex-col" key={current.id} data-waiting-detail={current.id}>
            <CardReplyHostContext.Provider value={host}><CardWindowContext.Provider value={win}>
              {linkId && current.status !== "open" && <p className="shrink-0 px-4 py-2 text-sm text-text-secondary" data-finished-card="">{isAwaitingCard(current) ? "You answered this card · the manager's answer comes as a new card" : "Finished request"}</p>}
              <div className="min-h-0 flex-1">{current.status === "open" && isDecisionCard(current) ? <WaitingDecisionCard card={current} /> : <AssistantCard card={current} onCard={changed} />}</div>
            </CardWindowContext.Provider></CardReplyHostContext.Provider>
          </div></>
          : <div className="relative flex flex-1 flex-col items-center justify-center gap-1.5 p-8 text-center" data-waiting-empty="">
            <span aria-hidden className="grid size-12 place-items-center rounded-[14px] bg-success/15 text-success"><CheckCircle2 className="size-6" /></span>
            <h2 className="mt-2.5 text-[17px] font-semibold">{linkId ? linkError ?? "Loading card?" : loadError ? "Could not load requests" : all === null ? "Loading…" : empty ? "You're all caught up" : "Nothing matches these filters"}</h2>
            {!loadError && all !== null && <p className="text-[13px] text-text-secondary">{empty ? "New requests from your managers will show up here." : "Clear the filters to see what is waiting."}</p>}
            {!empty && all !== null && !loadError && (project !== null || kind !== null || isExtraKind(kind)) && <button type="button" className={`${TEXT_BUTTON} mt-2 inline-flex border border-border bg-panel`} onClick={resetFilters}>Show everything</button>}
            {empty && mobile && <div className="mt-3 w-full max-w-[360px] text-left">{footer}</div>}
            <div className="absolute inset-x-0 bottom-4 h-0"><WaitingToast toast={toast} /></div>
          </div>}
      </main>
    </div>
  </section>;
}
