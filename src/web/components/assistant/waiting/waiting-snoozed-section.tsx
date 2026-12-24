/**
 * "Snoozed" at the end of the Waiting on you list: the cards the user snoozed, the soonest back first, each with when it
 * comes back and Show now. Folded until opened (remembered on this device). A row opens its card, which can still be
 * answered. Snoozed cards are not counted anywhere else.
 */
import { useState } from "react";
import { ChevronDown, Clock } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { TEXT_BUTTON } from "@/lib/control-size";
import { snoozeBackText } from "@/lib/assistant-card-snooze-text";
import type { AssistantCard } from "../../../../shared/assistant-cards";

const OPEN_KEY = "ppm-waiting-snoozed-open-v1";

function readOpen(): boolean {
  try { return globalThis.localStorage?.getItem(OPEN_KEY) === "1"; } catch { return false; }
}

export function WaitingSnoozedSection({ cards, zone, now, currentId, onSelect, onShowNow }: {
  cards: readonly AssistantCard[];
  zone?: string;
  now: number;
  currentId?: string;
  onSelect: (card: AssistantCard) => void;
  onShowNow: (card: AssistantCard) => void;
}) {
  const [open, setOpen] = useState(readOpen);
  if (!cards.length) return null;
  const toggle = () => setOpen(o => {
    try { globalThis.localStorage?.setItem(OPEN_KEY, o ? "0" : "1"); } catch { /* the choice then lasts until reload */ }
    return !o;
  });
  return (
    <section aria-label="Snoozed" className="mt-2.5 border-t border-border-soft pt-1" data-waiting-snoozed="">
      <button type="button" onClick={toggle} aria-expanded={open} data-waiting-snoozed-toggle=""
        className={cn(TEXT_BUTTON, "mx-0.5 inline-flex w-[calc(100%-4px)] items-center gap-1.5 text-[10.5px] font-semibold uppercase tracking-[0.06em] text-text-secondary [&_svg]:size-3.5")}>
        <ChevronDown aria-hidden className={cn("transition-transform", open && "rotate-180")} /><Clock aria-hidden />
        Snoozed<span className="tracking-normal tabular-nums">{cards.length}</span>
      </button>
      {open && cards.map(card => (
        <div key={card.id} data-snoozed-card={card.id}
          className={cn("flex items-center gap-2 rounded-lg px-2 py-1.5", card.id === currentId ? "bg-panel" : "can-hover:hover:bg-surface-hover")}>
          <button type="button" className="min-w-0 flex-1 text-left" onClick={() => onSelect(card)}>
            <span className="block truncate text-[12.5px] text-text-secondary">{card.title}</span>
            <span className="block truncate text-[11px] text-text-3">
              {card.projectName ? `${card.projectName} · ` : ""}{typeof card.snoozedUntil === "number" ? snoozeBackText(card.snoozedUntil, now, zone) : ""}
            </span>
          </button>
          <button type="button" className={cn(TEXT_BUTTON, "shrink-0 rounded-full border border-border bg-panel text-[11.5px]")} onClick={() => onShowNow(card)}>Show now</button>
        </div>
      ))}
    </section>
  );
}
