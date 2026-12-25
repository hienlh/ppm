/**
 * The Snooze menu of a "Waiting on you" card: the times the server offers in the user's zone (1 hour, 3 hours, this
 * evening 19:00, tomorrow 09:00, Monday 09:00; a past time is not offered), then "Pick a date and time…". A menu under
 * the button on a wide window, a bottom sheet on a phone-width one (design-guidelines rule 1).
 *
 * A card with a deadline (an approval or question that expires) says so first and offers "10 min before it expires";
 * a time after the deadline is marked and asks once before snoozing past it. An urgent card says it is urgent.
 * A snooze answers nothing: the chat that asked keeps waiting.
 */
import { useEffect, useRef, useState } from "react";
import { CalendarClock, Clock, Moon, Sun, Calendar, TriangleAlert } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { TEXT_BUTTON } from "@/lib/control-size";
import { BottomSheet } from "@/components/ui/mobile-bottom-sheet";
import { fetchSnoozeChoices, snoozeAssistantCard, type SnoozeChoice } from "@/lib/assistant-cards-api";
import { snoozeUntilPhrase, wallTimeFields, zonedWallTimeToMs } from "@/lib/assistant-card-snooze-text";
import type { AssistantCard } from "../../../../shared/assistant-cards";

const ICONS: Record<string, typeof Clock> = { before_deadline: Clock, "1h": Clock, "3h": Clock, evening: Moon, tomorrow: Sun, monday: Calendar };

interface Offer { choices: SnoozeChoice[]; expiresAt: number | null; zone: string }

export function CardSnoozeMenu({ card, sheet, floating, onClose, onSnoozed, onError }: {
  card: AssistantCard;
  /** A bottom sheet (a phone-width window) rather than a menu under the button. */
  sheet: boolean;
  /** Opened from a card's right-click menu, with no button to sit under: a panel in the middle of the screen. */
  floating?: boolean;
  onClose: () => void;
  onSnoozed: (card: AssistantCard) => void;
  onError: (message: string) => void;
}) {
  const [offer, setOffer] = useState<Offer | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  const [confirm, setConfirm] = useState<SnoozeChoice | null>(null);
  const [picking, setPicking] = useState(false);
  const [busy, setBusy] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  const now = Date.now();

  useEffect(() => {
    let cancelled = false;
    fetchSnoozeChoices(card.id)
      .then(r => { if (!cancelled) setOffer({ choices: r.choices ?? [], expiresAt: r.expiresAt ?? null, zone: r.zone }); })
      .catch(e => { if (!cancelled) setFailed(e instanceof Error ? e.message : "Could not load the times"); });
    return () => { cancelled = true; };
  }, [card.id]);

  // The menu closes on a press outside it (the Snooze button toggles it itself) and on Esc.
  useEffect(() => {
    if (sheet) return;
    const down = (e: MouseEvent) => {
      const target = e.target as HTMLElement;
      if (box.current?.contains(target) || target.closest?.("[data-waiting-act='snooze']")) return;
      onClose();
    };
    const key = (e: KeyboardEvent) => { if (e.key === "Escape") { e.stopPropagation(); onClose(); } };
    document.addEventListener("mousedown", down);
    document.addEventListener("keydown", key, true);
    return () => { document.removeEventListener("mousedown", down); document.removeEventListener("keydown", key, true); };
  }, [sheet, onClose]);

  async function snooze(body: { choice?: string; until?: number }, pastDeadline = false) {
    setBusy(true);
    try {
      const rev = typeof card.payload.rev === "number" ? { rev: card.payload.rev } : {};
      const { card: snoozed } = await snoozeAssistantCard(card.id, { ...body, ...rev, ...(pastDeadline ? { confirmPastDeadline: true } : {}) });
      onClose();
      onSnoozed(snoozed);
    } catch (e) {
      onError(e instanceof Error ? e.message : "Could not snooze this request");
    } finally { setBusy(false); }
  }

  const pick = (choice: SnoozeChoice) => (choice.afterDeadline ? setConfirm(choice) : void snooze({ choice: choice.id }));
  const zone = offer?.zone;
  const before = offer?.choices.find(c => c.id === "before_deadline");
  const row = cn("flex w-full items-center gap-2.5 rounded-md px-2 text-left text-[13px] can-hover:hover:bg-surface-hover disabled:opacity-50 [&_svg]:size-[15px] [&_svg]:shrink-0 [&_svg]:text-text-secondary",
    sheet ? "h-10 text-sm" : "h-8");

  const body = confirm && offer ? (
    <div className="p-2" data-snooze-confirm="">
      <p className="mb-1 text-[13px] font-semibold">Snooze past the deadline?</p>
      <p className="mb-2.5 text-[12.5px] leading-snug text-text-secondary">
        It expires at {snoozeUntilPhrase(offer.expiresAt ?? 0, now, zone)}, before {confirm.detail}. When it expires PPM refuses it and the chat goes on without it.
      </p>
      <div className="flex flex-wrap justify-end gap-1.5">
        {before ? <button type="button" className={cn(TEXT_BUTTON, "border border-border bg-panel")} disabled={busy} onClick={() => void snooze({ choice: before.id })}>Remind me at {before.detail}</button>
          : <button type="button" className={cn(TEXT_BUTTON, "border border-border bg-panel")} onClick={() => setConfirm(null)}>Back</button>}
        <button type="button" className={cn(TEXT_BUTTON, "bg-primary text-primary-foreground")} disabled={busy} data-snooze-confirm-go=""
          onClick={() => void snooze(confirm.id ? { choice: confirm.id } : { until: confirm.at }, true)}>Snooze to {confirm.detail}</button>
      </div>
    </div>
  ) : picking && offer ? (
    <SnoozePickDateTime zone={offer.zone} now={now} busy={busy} onBack={() => setPicking(false)} expiresAt={offer.expiresAt}
      onPick={until => {
        // A time after the deadline asks once, as a listed time does.
        if (offer.expiresAt !== null && until > offer.expiresAt) {
          setPicking(false);
          setConfirm({ id: "", at: until, label: "", detail: snoozeUntilPhrase(until, now, offer.zone), afterDeadline: true });
        } else void snooze({ until });
      }} />
  ) : (
    <div className="flex flex-col p-1" role="menu" aria-label="Snooze until">
      <p className={cn("px-2 pb-1 pt-0.5 font-semibold text-text-secondary", sheet ? "text-[15px] text-text" : "text-[12px]")}>Remind me again…</p>
      {sheet && zone && <p className="px-2 pb-1.5 text-[12px] text-text-3">{zone}</p>}
      {offer?.expiresAt ? (
        <div className="mx-1 mb-1.5 flex gap-2 rounded-lg bg-warning/10 px-2.5 py-2 text-[12px] leading-snug text-warning" data-snooze-deadline-warning="">
          <TriangleAlert className="mt-px size-[15px] shrink-0" />
          <span>This {card.kind === "question" ? "question" : "request"} <b>expires at {snoozeUntilPhrase(offer.expiresAt, now, zone)}</b>. Its chat stays stopped until then, and it is refused when it expires. Times after that are marked.</span>
        </div>
      ) : card.kind === "urgent" ? (
        <div className="mx-1 mb-1.5 flex gap-2 rounded-lg bg-warning/10 px-2.5 py-2 text-[12px] leading-snug text-warning" data-snooze-urgent-warning="">
          <TriangleAlert className="mt-px size-[15px] shrink-0" /><span>{card.provenance ?? "Marked urgent by its manager"}.</span>
        </div>
      ) : null}
      {!offer && !failed && <p className="px-2 py-1.5 text-[12.5px] text-text-secondary">Loading…</p>}
      {failed && <p className="px-2 py-1.5 text-[12.5px] text-destructive">{failed}</p>}
      {offer?.choices.map(choice => {
        const Icon = ICONS[choice.id] ?? Clock;
        return (
          <button key={choice.id} type="button" role="menuitem" className={row} disabled={busy} data-snooze-choice={choice.id} onClick={() => pick(choice)}>
            <Icon aria-hidden /><span className="min-w-0 flex-1 truncate">{choice.label}</span>
            <span className={cn("shrink-0 whitespace-nowrap text-[11.5px]", choice.afterDeadline ? "text-destructive" : "text-text-3")}>{choice.detail}{choice.afterDeadline ? " · after expiry" : ""}</span>
          </button>
        );
      })}
      {offer && <div className="mx-1 my-1 h-px bg-border-soft" />}
      {offer && (
        <button type="button" role="menuitem" className={row} disabled={busy} data-snooze-pick-date="" onClick={() => setPicking(true)}>
          <CalendarClock aria-hidden /><span className="flex-1">Pick a date and time…</span>
        </button>
      )}
    </div>
  );

  if (sheet) {
    return <BottomSheet open onClose={onClose} className="flex max-h-[88%] flex-col"><div className="min-h-0 flex-1 overflow-y-auto px-3 pb-3" data-snooze-sheet="">{body}</div></BottomSheet>;
  }
  const panel = (
    <div ref={box} className={cn("w-[320px] max-w-[calc(100vw-24px)] rounded-xl border border-border bg-panel p-1 shadow-lg", !floating && "absolute right-0 top-full z-30 mt-1")} data-snooze-menu="">
      {body}
    </div>
  );
  return floating ? <div className="fixed inset-0 z-50 grid place-items-center bg-black/20" data-snooze-floating="">{panel}</div> : panel;
}

/** "Pick a date and time…": a date and a time in the user's zone, then Snooze. */
function SnoozePickDateTime({ zone, now, busy, expiresAt, onBack, onPick }: {
  zone: string; now: number; busy: boolean; expiresAt: number | null; onBack: () => void; onPick: (until: number) => void;
}) {
  const [initialDay, initialTime] = wallTimeFields(now + 24 * 3_600_000, zone);
  const [day, setDay] = useState(initialDay);
  const [time, setTime] = useState(initialTime.slice(0, 2) + ":00");
  const until = zonedWallTimeToMs(day, time, zone);
  const valid = until !== null && until >= now + 60_000;
  const field = "h-7 rounded-md border border-border bg-bg px-2 text-[13px] max-md:h-[26px]";
  return (
    <div className="flex flex-col gap-2 p-2" data-snooze-picker="">
      <p className="text-[13px] font-semibold">Pick a date and time</p>
      <div className="flex gap-1.5">
        <input type="date" className={cn(field, "min-w-0 flex-1")} value={day} min={wallTimeFields(now, zone)[0]} onChange={e => setDay(e.target.value)} aria-label="Date" />
        <input type="time" className={cn(field, "w-[96px]")} value={time} onChange={e => setTime(e.target.value)} aria-label="Time" />
      </div>
      <p className="text-[12px] text-text-secondary">
        {valid ? `Back ${snoozeUntilPhrase(until, now, zone)} (${zone}).` : "Pick a time at least a minute from now."}
        {valid && expiresAt !== null && until > expiresAt ? " That is after it expires." : ""}
      </p>
      <div className="flex justify-end gap-1.5">
        <button type="button" className={cn(TEXT_BUTTON, "border border-border bg-panel")} onClick={onBack}>Back</button>
        <button type="button" className={cn(TEXT_BUTTON, "bg-primary text-primary-foreground")} disabled={!valid || busy} data-snooze-pick-go="" onClick={() => valid && onPick(until)}>Snooze</button>
      </div>
    </div>
  );
}
