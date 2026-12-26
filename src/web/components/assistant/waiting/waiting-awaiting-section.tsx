/**
 * "Answered, waiting for the manager" at the end of the Waiting on you list: the cards the user answered in words whose
 * answer has not come yet, the oldest reply first. Each row shows what the user typed, when, and how the wait stands
 * (waiting, the manager reminded, blocked). A row opens its card to read, with the reply and Ask again. Folded until
 * opened (remembered on this device). Not counted as waiting on the user: the answer comes as a new card in the list.
 */
import { useState } from "react";
import { ChevronDown, MessageSquare } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { TEXT_BUTTON } from "@/lib/control-size";
import { owedReplies } from "@/stores/assistant-awaiting-cards-store";
import type { AssistantCard, CardReplyRequest } from "../../../../shared/assistant-cards";
import { cardTime } from "../cards/card-shell";

const OPEN_KEY = "ppm-waiting-awaiting-open-v1";

function readOpen(): boolean {
  try { return globalThis.localStorage?.getItem(OPEN_KEY) === "1"; } catch { return false; }
}

/** How one owed reply stands, in a few words. */
export function awaitingState(reply: CardReplyRequest): string {
  if (reply.state === "blocked") return "Blocked";
  if (reply.userNotified) return "Still waiting";
  if (reply.managerReminded) return "Manager reminded";
  return "Waiting for the manager";
}

export function WaitingAwaitingSection({ cards, now, currentId, onSelect }: {
  cards: readonly AssistantCard[];
  now: number;
  currentId?: string;
  onSelect: (card: AssistantCard) => void;
}) {
  const [open, setOpen] = useState(readOpen);
  if (!cards.length) return null;
  const toggle = () => setOpen(o => {
    try { globalThis.localStorage?.setItem(OPEN_KEY, o ? "0" : "1"); } catch { /* the choice then lasts until reload */ }
    return !o;
  });
  return (
    <section aria-label="Answered, waiting for the manager" className="mt-2.5 border-t border-border-soft pt-1" data-waiting-awaiting="">
      <button type="button" onClick={toggle} aria-expanded={open} data-waiting-awaiting-toggle=""
        className={cn(TEXT_BUTTON, "mx-0.5 inline-flex w-[calc(100%-4px)] items-center gap-1.5 text-[10.5px] font-semibold uppercase tracking-[0.06em] text-text-secondary [&_svg]:size-3.5")}>
        <ChevronDown aria-hidden className={cn("transition-transform", open && "rotate-180")} /><MessageSquare aria-hidden />
        <span className="min-w-0 truncate">Answered, waiting for the manager</span><span className="tracking-normal tabular-nums">{cards.length}</span>
      </button>
      {open && cards.map(card => {
        const replies = owedReplies(card);
        const last = replies[replies.length - 1];
        return (
          <button type="button" key={card.id} data-awaiting-card={card.id} onClick={() => onSelect(card)}
            className={cn("block w-full min-w-0 rounded-lg px-2 py-1.5 text-left", card.id === currentId ? "bg-panel" : "can-hover:hover:bg-surface-hover")}>
            <span className="block truncate text-[12.5px] text-text-secondary">{card.title}</span>
            {last && <span className="block truncate text-[11.5px] text-text-primary" data-awaiting-words="">“{last.reply || "Attached files"}”</span>}
            {last && (
              <span className={cn("block truncate text-[11px]", last.state === "blocked" ? "text-error-ink" : "text-text-3")} data-awaiting-state={last.state}>
                {card.projectName ? `${card.projectName} · ` : ""}{cardTime(last.createdAt, now)} · {awaitingState(last)}{replies.length > 1 ? ` · ${replies.length} replies` : ""}
              </span>
            )}
          </button>
        );
      })}
    </section>
  );
}
