/**
 * A decision the user no longer has to make, in the Assistant's stream: one line naming the card,
 * its project, how it ended ("OK given in PPM", "Chose "Ship tonight"", "You replied", "Dismissed")
 * and when, so a chat full of answered cards still reads as a conversation. When the user replied
 * on it, the folded line also shows the start of the latest reply (from the moment it is sent) and
 * the first two lines of the manager's answer, or that the answer is still to come, as plain text,
 * so it can be read without opening. A press opens the card
 * whole again, read-only (it has no buttons any more, only its status line), and a second press
 * folds it. Opening scrolls the stream just enough to show the card's last line above the footer
 * (never so far that the line itself leaves the top). Whether a card is open is kept by id outside
 * the component: the stream re-places a card among new messages as they arrive, which mounts it
 * afresh.
 */
import { useEffect, useMemo, useRef } from "react";
import { Check, ChevronDown, MessageCircle, X } from "@/lib/icons";
import { create } from "zustand";
import { revealInScrollList } from "@/lib/reveal-in-scroll-list";
import { cn } from "@/lib/utils";
import { followUpRounds, WAITING_CARD_KINDS, type AssistantCard as Card } from "../../../../shared/assistant-cards";
import { AssistantCard } from "./assistant-card";
import { cardStatusLine, cardTime } from "./card-shell";
import { answeredCardPreview } from "./answered-card-preview";

/** The folded row's second line while the latest reply has no answer yet. */
export const FOLLOWUP_WAITING_LINE = "Waiting for the manager's answer";

/** A card that asked the user for something and no longer waits: folded in the stream. */
export function isAnsweredDecision(card: Card): boolean {
  return WAITING_CARD_KINDS.includes(card.kind) && card.status !== "open";
}

const useUnfolded = create<{ ids: ReadonlySet<string> }>(() => ({ ids: new Set() }));

function toggle(id: string): void {
  useUnfolded.setState((s) => {
    const ids = new Set(s.ids);
    if (ids.has(id)) ids.delete(id); else ids.add(id);
    return { ids };
  });
}

/** How the card ended, without the time (the line shows the time on its own). */
export function answerSummary(card: Card): string {
  const line = cardStatusLine(card) ?? "Answered";
  const at = card.answer ? ` · ${cardTime(card.answer.at)}` : "";
  return at && line.endsWith(at) ? line.slice(0, -at.length) : line;
}

export function AnsweredCardFold({ card }: { card: Card }) {
  const open = useUnfolded((s) => s.ids.has(card.id));
  const box = useRef<HTMLDivElement>(null);
  const pressed = useRef(false);
  // Only an open the user just asked for scrolls; a card that mounts open (re-placed) stays put.
  useEffect(() => {
    if (!open || !pressed.current || !box.current) return;
    pressed.current = false;
    revealInScrollList(box.current, "reveal");
  }, [open]);
  const panel = `answered-card-${card.id}`;
  // Set aside (dismissed, withdrawn by its author, or it stopped waiting by itself) reads differently from answered.
  const setAside = card.status === "dismissed" || card.status === "gone";
  const Mark = setAside ? X : Check;
  // Folded, the start of the reply and its answer are read in place; opened, the card shows them whole.
  const { followUp, followUps } = card;
  const preview = useMemo(() => (open ? null : answeredCardPreview({ followUp, followUps })), [open, followUp, followUps]);
  // "manager answered" only while the latest reply has its answer: a newer one may still wait.
  const latest = followUpRounds({ followUp, followUps }).at(-1);
  const answered = !!latest && !latest.state;
  return (
    <div ref={box} className="w-full space-y-2" data-answered-card={card.id} data-answered-open={open ? "" : undefined}>
      <button
        type="button"
        onClick={() => { pressed.current = true; toggle(card.id); }}
        aria-expanded={open}
        aria-controls={panel}
        // A list row, sized by what it holds (no 44px minimum: docs/design-guidelines.md rule 3).
        className={cn(
          "flex w-full min-w-0 gap-2.5 rounded-xl border border-border bg-surface/60 px-3 py-1.5 text-left can-hover:hover:bg-surface-elevated",
          preview ? "items-start" : "items-center",
        )}
        data-answered-toggle=""
      >
        <span aria-hidden className={cn("grid size-6 shrink-0 place-items-center rounded-full", setAside ? "bg-panel-2 text-text-secondary" : "bg-success/10 text-success")}>
          <Mark className="size-3.5" />
        </span>
        {/* Two lines: the card, then how it ended. Narrow, each truncates on its own. */}
        <span className="flex min-w-0 flex-1 flex-col">
          <span className="flex min-w-0 items-center gap-1.5">
            <span className="min-w-0 truncate text-[13px] font-medium text-text-primary" data-answered-title="">{card.title}</span>
            {card.projectName && (
              <span className="shrink-0 rounded-full border border-border bg-panel-2 px-1.5 text-[11px] font-medium text-text-secondary">{card.projectName}</span>
            )}
          </span>
          <span className="flex min-w-0 items-center gap-1 text-xs text-text-secondary">
            <span className="min-w-0 truncate" data-answered-summary="">{answerSummary(card)}</span>
            {answered && (
              <span className="inline-flex shrink-0 items-center gap-0.5 text-primary" data-answered-followup="">
                <MessageCircle className="size-3" />manager answered
              </span>
            )}
          </span>
          {preview && (
            <span className="mt-1 flex min-w-0 flex-col gap-0.5 border-l-2 border-border pl-2 text-xs leading-snug" data-answered-preview="">
              {preview.reply && (
                <span className="min-w-0 truncate text-text-subtle" data-answered-reply="">
                  <span className="font-medium">You: </span>{preview.reply}
                </span>
              )}
              {preview.waiting && (
                <span className="inline-flex min-w-0 items-center gap-1 text-primary" data-answered-waiting="">
                  <span aria-hidden className="size-1.5 shrink-0 animate-pulse rounded-full bg-primary motion-reduce:animate-none" />
                  {FOLLOWUP_WAITING_LINE}
                </span>
              )}
              {preview.answer && (
                <span className="line-clamp-2 break-words text-text-secondary" data-answered-answer="">
                  <span className="font-medium">Manager: </span>{preview.answer}
                </span>
              )}
            </span>
          )}
        </span>
        <time className={cn("shrink-0 text-[11px] tabular-nums text-text-subtle", preview && "pt-0.5")}>{cardTime(card.answer?.at ?? card.updatedAt)}</time>
        <ChevronDown className={cn("size-4 shrink-0 text-text-subtle transition-transform", preview && "mt-0.5", open && "rotate-180")} />
      </button>
      {open && (
        <div id={panel}>
          <AssistantCard card={card} />
        </div>
      )}
    </div>
  );
}
