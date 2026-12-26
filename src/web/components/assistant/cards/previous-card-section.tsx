/**
 * "Previous card": under a card that answers a reply the user typed on an older card, or that took the place of an older
 * card (`supersedes`), a section (closed until pressed) that shows that older card: its title, what it said, and the words
 * the user typed on it, each with its time. A typed reply takes its card out of Waiting and the answer comes as a new card,
 * so this section is how the whole conversation is read back. It is read only, whatever state the old card is in
 * (answered, dismissed, withdrawn), and it is loaded only when opened. "Go to previous" follows the older card's own link,
 * so a chain of any length can be walked back; "Back to newer" returns along the way it came.
 *
 * Everything shown was written by people or a manager AI, so it is text, never markup. Sizes follow the window's own width
 * (container classes), never the viewport: it sits in a floating window, a tab or a phone's whole screen alike.
 */
import { useEffect, useRef, useState } from "react";
import { ChevronDown } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { TEXT_BUTTON } from "@/lib/control-size";
import { fetchAssistantCard } from "@/lib/assistant-cards-api";
import type { AssistantCard, CardReplyTo } from "../../../../shared/assistant-cards";
import { CardText, cardTime } from "./card-shell";

/** Where "Previous card" leads: the card this one answers, else the card it replaced. `replyId` is absent for a replaced card. */
export type PreviousLink = { cardId: string; title?: string; replyId?: string };
type Shown = { card: AssistantCard; replyId?: string };

export function previousLink(card: AssistantCard): PreviousLink | null {
  const reply: CardReplyTo | undefined = card.payload.replyTo;
  if (reply?.cardId) return reply;
  const replaced = card.payload.supersedes?.[0];
  return replaced?.id ? { cardId: replaced.id, title: replaced.title } : null;
}

/** What the user typed on `card`, each with its time: the one reply the link names, or every reply when it names none. */
export function typedOnCard(card: AssistantCard, replyId?: string): Array<{ id: string; text: string; at: number }> {
  const requests = (card.replyRequests ?? []).filter(r => (replyId ? r.id === replyId : true) && r.reply?.trim());
  return requests.map(r => ({ id: r.id, text: r.reply.trim(), at: r.createdAt }));
}

export function PreviousCardSection({ card }: { card: AssistantCard }) {
  const link = previousLink(card);
  const [open, setOpen] = useState(false);
  // The older cards looked at, newest last; the last one is on screen.
  const [trail, setTrail] = useState<Shown[]>([]);
  const [failed, setFailed] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const wanted = useRef<string | null>(null);

  // Another card in the window: nothing of the last one stays.
  useEffect(() => { setOpen(false); setTrail([]); setFailed(null); setLoading(false); wanted.current = null; }, [card.id]);

  if (!link?.cardId) return null;

  function load(next: PreviousLink) {
    wanted.current = next.cardId;
    setFailed(null); setLoading(true);
    fetchAssistantCard(next.cardId).then(({ card: older }) => {
      if (wanted.current !== next.cardId) return;
      setTrail(t => [...t, { card: older, replyId: next.replyId }]);
      setLoading(false);
    }).catch(() => {
      if (wanted.current !== next.cardId) return;
      setLoading(false); setFailed("The previous card could not be loaded.");
    });
  }
  function toggle() {
    const next = !open;
    setOpen(next);
    if (next && trail.length === 0 && !loading) load(link!);
  }
  const shown = trail[trail.length - 1];
  const older = shown ? previousLink(shown.card) : null;
  return (
    <section className="rounded-md border border-border text-sm" data-previous-card="" data-previous-card-open={open ? "" : undefined}>
      <button type="button" onClick={toggle} aria-expanded={open} data-previous-card-toggle=""
        className={cn(TEXT_BUTTON, "flex w-full min-w-0 items-center justify-start gap-1.5 rounded-md text-left font-medium text-text-secondary can-hover:hover:bg-surface-hover")}>
        <ChevronDown aria-hidden className={cn("size-3.5 shrink-0 transition-transform", !open && "-rotate-90")} />
        <span className="shrink-0">Previous card</span>
        {link.title && <span className="min-w-0 truncate font-normal text-text-subtle">· {link.title}</span>}
      </button>
      {open && (
        <div className="space-y-2 border-t border-border px-2.5 py-2" data-previous-card-body="">
          {loading && <p className="text-xs text-text-subtle" role="status">Loading…</p>}
          {failed && (
            <p className="flex flex-wrap items-center gap-2 text-xs text-error-ink" role="alert" data-previous-card-error="">
              {failed}
              <button type="button" className={cn(TEXT_BUTTON, "border border-border")} onClick={() => load(trail.length ? previousLink(trail[trail.length - 1]!.card) ?? link! : link!)}>Retry</button>
            </p>
          )}
          {shown && !loading && (
            <article className="space-y-2" data-previous-card-shown={shown.card.id}>
              <header className="min-w-0">
                <h3 className="break-words text-[13px] font-semibold text-text">{shown.card.title}</h3>
                <p className="text-[11px] text-text-subtle">{cardTime(shown.card.createdAt)}{shown.card.status !== "open" ? ` · ${shown.card.status}` : ""}</p>
              </header>
              {shown.card.body && <CardText text={shown.card.body} fold projectName={shown.card.projectName} className="text-text-secondary" />}
              {typedOnCard(shown.card, shown.replyId).map(said => (
                <div key={said.id} className="rounded-md bg-surface px-2.5 py-2" data-previous-card-reply="">
                  <p className="pb-1 text-[11px] font-medium text-text-subtle">Your reply · {cardTime(said.at)}</p>
                  <CardText text={said.text} fold projectName={shown.card.projectName} />
                </div>
              ))}
              <div className="flex flex-wrap items-center gap-2">
                {older?.cardId && <button type="button" className={cn(TEXT_BUTTON, "border border-border")} data-previous-card-older="" onClick={() => load(older)}>Go to previous</button>}
                {trail.length > 1 && <button type="button" className={cn(TEXT_BUTTON, "border border-border")} data-previous-card-newer="" onClick={() => { wanted.current = null; setFailed(null); setTrail(t => t.slice(0, -1)); }}>Back to newer</button>}
              </div>
            </article>
          )}
        </div>
      )}
    </section>
  );
}
