/**
 * Under a card the user replied to: every round of reply and answer the card keeps, in the order
 * the replies were sent. Each round is one box with the user's reply on top and the manager's
 * answer under it, so the two read as one exchange, and a second reply reads after the first answer.
 *
 * A reply shows from the moment it is sent, marked as waiting for the manager; the answer fills the
 * same box when it comes. A round that ended without one says so (the turn stopped, or no answer
 * came back here). A round kept before the reply itself was stored has no reply: only the answer is
 * drawn, under the label it always had. A round answered with a new card names that card
 * ({@link FollowUpNewCards}). Everything here was written by people or a manager AI, so it is
 * rendered as text, never markup.
 */
import { CardReplyRequests } from "./card-reply-requests";
import { cn } from "@/lib/utils";
import { followUpRounds, type AssistantCard, type CardFollowUp } from "../../../../shared/assistant-cards";
import { CardText, cardTime } from "./card-shell";
import { FollowUpNewCards } from "./card-followup-new-cards";

/** The label over an answer that has its reply drawn above it. */
export const FOLLOWUP_ANSWER_LABEL = "The manager's answer";
/** The label over an answer whose reply was not kept (an older card, or a reply of images only). */
export const FOLLOWUP_ANSWER_ALONE_LABEL = "The manager's answer to your reply";
export const FOLLOWUP_REPLY_LABEL = "Your reply";
export const FOLLOWUP_WAITING_NOTE = "waiting for the manager's answer";
export const FOLLOWUP_STOPPED_NOTE = "The manager's turn stopped before it answered. See the manager chat.";
export const FOLLOWUP_UNANSWERED_NOTE = "No answer came back to this card. See the manager chat.";

export function CardFollowUpThread({ card }: { card: AssistantCard }) {
  const requestIds = new Set(card.replyRequests?.map(request => request.id));
  const rounds = followUpRounds(card).filter(round => !round.id || !requestIds.has(round.id));
  if (rounds.length === 0) return card.replyRequests?.length ? <CardReplyRequests card={card} /> : null;
  return (
    <>
    <div className="mx-3.5 mb-3 space-y-2" data-card-followup="">
      {rounds.map((round, i) => <FollowUpRound key={round.id ?? `${round.at}-${i}`} card={card} round={round} />)}
    </div>
    {card.replyRequests?.length ? <CardReplyRequests card={card} /> : null}
    </>
  );
}

function FollowUpRound({ card, round }: { card: AssistantCard; round: CardFollowUp }) {
  const reply = round.reply?.trim();
  const waiting = round.state === "waiting";
  const note = round.state === "stopped" ? FOLLOWUP_STOPPED_NOTE : round.state === "unanswered" ? FOLLOWUP_UNANSWERED_NOTE : null;
  return (
    <div className="overflow-hidden rounded-md border border-border text-sm" data-card-followup-round="" data-card-followup-state={round.state ?? "answered"}>
      {reply && (
        <div className={cn("bg-surface px-2.5 py-2", !waiting && "border-b border-border")} data-card-followup-reply="">
          <p className="flex min-w-0 flex-wrap items-center gap-x-1 pb-1 text-[11px] font-medium text-text-subtle">
            <span>{FOLLOWUP_REPLY_LABEL}{round.repliedAt ? ` · ${cardTime(round.repliedAt)}` : ""}</span>
            {waiting && (
              <span className="inline-flex items-center gap-1 text-primary" data-card-followup-waiting="">
                <span aria-hidden>·</span>
                <span aria-hidden className="size-1.5 shrink-0 animate-pulse rounded-full bg-primary motion-reduce:animate-none" />
                {FOLLOWUP_WAITING_NOTE}
              </span>
            )}
          </p>
          <CardText text={reply} fold projectName={card.projectName} />
        </div>
      )}
      {!waiting && (
        <div className="bg-panel-2 px-2.5 py-2" data-card-followup-answer="">
          {note
            ? <p className="text-xs text-text-subtle" data-card-followup-note="">{note}</p>
            : round.newCards?.length
              ? <FollowUpNewCards card={card} newCards={round.newCards} at={round.at} />
              : (
                <>
                  <p className="pb-1 text-[11px] font-medium text-text-subtle">
                    {reply ? FOLLOWUP_ANSWER_LABEL : FOLLOWUP_ANSWER_ALONE_LABEL} · {cardTime(round.at)}
                  </p>
                  <CardText text={round.text} fold projectName={card.projectName} />
                  {round.truncated && <p className="pt-1 text-xs text-text-subtle">The rest is in the manager chat.</p>}
                </>
              )}
        </div>
      )}
    </div>
  );
}
