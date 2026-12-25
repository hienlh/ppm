/**
 * One card of the set, as its tab shows it: the head (decision or urgent, project and the code of
 * the task the card is about, time, Open chat, Dismiss), the manager's words whole (Markdown, pictures, draft, the tasks it handed off), then
 * the answers as the chat's question form draws them — a numbered tile per choice (or one OK), and
 * "Other" for the user's own words and pictures.
 */
import { useMemo, type KeyboardEvent, type RefObject, type ReactNode } from "react";
import { BellRing, ExternalLink, Lock, TriangleAlert, X } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { QuestionOptionTile, type QuestionTone } from "@/components/chat/question-form-parts";
import { cardOffersAnswers, decisionTiles, isOvernightCard, isTicked, sameAnswer, toggleOption, type DecisionAnswer } from "@/lib/decision-set/decision-set-model";
import { multiSelectHint, multiSelectLimits, type AssistantCard } from "../../../../../shared/assistant-cards";
import { CardText, cardTime } from "../card-shell";
import { CardImages } from "../card-images";
import { CardFiles } from "../card-files";
import { CardReplacesLine, CardTaskClosedLine } from "../card-withdrawal-parts";
import { CardDraft } from "../card-draft";
import { CardHandedOffTasks, TaskCodeText } from "../card-task-items";
import { CardWorkingChat } from "../card-working-chat";
import { CardFollowUpThread } from "../card-followup-thread";
import { PreviousCardSection } from "../previous-card-section";
import { DecisionReplyField, type ReplyValue } from "./decision-reply-field";
import { DecisionConfirmStep } from "./decision-confirm-step";
import { SET_BUTTON } from "./decision-set-buttons";
import { cardVoiceTarget } from "@/hooks/use-card-voice-reply";

const EMPTY_REPLY: ReplyValue = { text: "", images: [] };

export const toneOf = (card: Pick<AssistantCard, "kind">): Extract<QuestionTone, "decision" | "urgent"> => (card.kind === "urgent" ? "urgent" : "decision");

/**
 * The code of the task the card is about, beside its project, as every other Assistant card shows
 * it (`ppm/12`: the set spans projects). Only a card that names its tasks has one — the handed-off
 * work card does; with several, the first and "+N".
 */
function HeadTaskCodes({ card }: { card: AssistantCard }) {
  const refs = [...new Set((card.payload.tasks ?? []).map((t) => t.ref))];
  if (!refs.length) return null;
  return (
    <span className="inline-flex min-w-0 items-baseline gap-1 truncate" data-decision-task-codes="">
      <TaskCodeText code={refs[0]!} className="text-[11.5px]" />
      {refs.length > 1 && <span className="text-[11px] text-text-subtle" title={refs.slice(1).join(", ")}>+{refs.length - 1}</span>}
    </span>
  );
}

function Head({ card, onOpenChat, onDismiss, busy }: { card: AssistantCard; onOpenChat?: () => void; onDismiss?: () => void; busy: boolean }) {
  const urgent = card.kind === "urgent";
  const Icon = urgent ? TriangleAlert : BellRing;
  return (
    <div className="flex min-w-0 items-center gap-1.5 text-xs">
      <span className={cn(
        "inline-flex shrink-0 items-center gap-1 rounded-full px-2 py-0.5 font-semibold [&_svg]:size-3.5",
        urgent ? "bg-error/10 text-error-ink" : "bg-warning/10 text-warning-ink",
      )} data-card-kind-label="">
        <Icon />
        {urgent ? "Urgent" : <><span className="@max-[26rem]/set:hidden">Needs your decision</span><span className="@[26rem]/set:hidden">Decision</span></>}
      </span>
      {card.projectName && (
        <span className="flex min-w-0 max-w-[60%] shrink items-baseline gap-1.5" data-task-code-pair="">
          <span data-task-code-title="" className="min-w-0 truncate rounded-full border border-border bg-panel-2 px-2 py-0.5 font-medium text-text-primary">{card.projectName}</span>
          <HeadTaskCodes card={card} />
        </span>
      )}
      {!card.projectName && <HeadTaskCodes card={card} />}
      <span className="flex-1" />
      <time className="shrink-0 text-[11px] tabular-nums text-text-subtle">{cardTime(card.createdAt)}</time>
      {onOpenChat && card.sessionId && (
        <button type="button" className={cn(SET_BUTTON.ghost, "md:@max-[26rem]/set:h-6 max-md:h-[22px]")} onClick={onOpenChat} title="Open manager chat">
          <ExternalLink /><span className="@max-[26rem]/set:hidden">Open chat</span>
        </button>
      )}
      {onDismiss && (
        <button type="button" className={cn(SET_BUTTON.ghost, "md:@max-[26rem]/set:h-6 max-md:h-[22px]")} onClick={onDismiss} disabled={busy} title="Dismiss this card">
          <X /><span className="@max-[26rem]/set:hidden">Dismiss</span>
        </button>
      )}
    </div>
  );
}

export function DecisionSetCard({
  card, answer, onAnswer, focusedRow, setFocusedRow, replyRef, onReplyKeyDown, onOpenChat, onDismiss, busy, notice, confirm, onConfirm, onCancelConfirm, onSendNow, pinned = false, footer,
}: {
  card: AssistantCard;
  pinned?: boolean;
  footer?: ReactNode;
  answer: DecisionAnswer | undefined;
  onAnswer: (answer: DecisionAnswer | null) => void;
  focusedRow: number;
  setFocusedRow: (row: number) => void;
  replyRef: RefObject<HTMLTextAreaElement | null>;
  onReplyKeyDown: (e: KeyboardEvent<HTMLTextAreaElement>) => void;
  onOpenChat: () => void;
  onDismiss: () => void;
  busy: boolean;
  notice?: string;
  confirm?: string;
  /** Takes the question back without sending (a button that cannot be undone: "Cancel"). */
  onCancelConfirm?: () => void;
  onConfirm: () => void;
  /** Sends this card's answer now: a spoken answer with "Read the transcript before sending" off. */
  onSendNow?: (answer: DecisionAnswer) => void;
}) {
  const tone = toneOf(card);
  const noManager = !cardOffersAnswers(card);
  const tiles = decisionTiles(card);
  const limits = multiSelectLimits(card.payload);
  const draft = card.payload.draft;
  const reply = answer?.kind === "reply" ? answer : EMPTY_REPLY;
  const voiceTarget = useMemo(() => (card.sessionId ? cardVoiceTarget(card) : null), [card.projectName, card.sessionId, card.payload.chat?.providerId]);
  // Kept as typed (a first space included); whether it is enough to send is `answerIsReady`'s.
  const asAnswer = (next: ReplyValue): DecisionAnswer | null =>
    next.text.length || next.images.length ? { kind: "reply", text: next.text, images: next.images, ...(next.voice ? { voice: next.voice } : {}) } : null;
  return (
    <div className={pinned ? "@container/set flex h-full min-h-0 flex-col gap-2.5 p-3 md:p-4" : "space-y-2.5"} data-decision-card={card.id} data-assistant-card={card.kind} data-card-status={card.status}>
      <div className={pinned ? "min-h-0 flex-1 space-y-2.5 overflow-y-auto" : "contents"}>
      <Head card={card} onOpenChat={onOpenChat} onDismiss={onDismiss} busy={busy} />
      {card.provenance && <p className="-mt-1 text-[11px] italic text-text-subtle" data-card-provenance="">{card.provenance}</p>}
      <h4 className="break-words text-[15px] font-semibold leading-snug text-text-primary" data-card-title="">{card.title}</h4>
      {card.body && <CardText text={card.body} fold={false} projectName={card.projectName} />}
      <CardImages images={card.payload.images} />
      <CardFiles files={card.payload.files} />
      {card.payload.tasks && <CardHandedOffTasks projectName={card.projectName} tasks={card.payload.tasks} />}
      <CardWorkingChat card={card} />
      {draft && <CardDraft draft={draft} />}
      <CardReplacesLine card={card} />
      <CardTaskClosedLine card={card} />
      {card.payload.urgentCapped && (
        <p className="text-xs text-text-subtle">Held for the morning: this manager already raised its urgent reports tonight.</p>
      )}
      {/* Why a card that was answered waits again (the answer never reached the manager chat). */}
      {card.answer?.note && <p className="rounded-md bg-error/10 px-2.5 py-1.5 text-xs text-error-ink" data-card-notice="">{card.answer.note}</p>}

      </div>
      <div className={pinned ? "max-h-[65%] shrink-0 space-y-2.5 overflow-y-auto" : "contents"} data-pinned-actions={pinned || undefined}>
      {noManager ? (
        <p className="rounded-md border border-border bg-panel-2 px-2.5 py-1.5 text-xs text-text-secondary" data-decision-no-manager="">
          No manager chat to answer to, so there is nothing to send here. Open the chat working on it above, or dismiss this card.
        </p>
      ) : (
      <>
        <p className="pt-1 text-[11px] font-semibold uppercase tracking-wide text-text-subtle">
          {limits ? multiSelectHint(limits, tiles.length) : tiles.length > 1 ? "Choose one" : "Your answer"}
        </p>
        <div className="flex flex-col gap-1.5" role="group" aria-label="Answers">
          {tiles.map((tile, i) => (
            <QuestionOptionTile
              key={tile.key}
              index={i}
              tone={tone}
              label={tile.label}
              description={tile.description || undefined}
              selected={limits && tile.answer.kind === "choose" ? isTicked(answer, tile.answer.optionId) : sameAnswer(answer, tile.answer)}
              focused={focusedRow === i}
              disabled={busy}
              onSelect={() => {
                setFocusedRow(i);
                // A multi-select card ticks the option on or off the pick; any other card picks the tile or takes it back.
                if (limits && tile.answer.kind === "choose") { onAnswer(toggleOption(card, answer, tile.answer.optionId) ?? null); return; }
                onAnswer(sameAnswer(answer, tile.answer) ? null : tile.answer);
              }}
            >
              {tile.irreversible && (
                <span className="inline-flex items-center gap-1 text-[10.5px] font-medium text-error-ink [&_svg]:size-3" data-irreversible="">
                  <TriangleAlert />Cannot be undone: PPM asks again before sending it
                </span>
              )}
              {tile.draftSha256 && (
                <span className="inline-flex items-center gap-1 text-[10.5px] text-text-subtle [&_svg]:size-3">
                  <Lock />Bound to this draft (sha256 {tile.draftSha256.slice(0, 8)}…)
                </span>
              )}
            </QuestionOptionTile>
          ))}
          {/* An Overnight card takes no words: there is no chat to send them to. */}
          {!isOvernightCard(card) && <DecisionReplyField
            // A recording made on one card never carries over to the next tab.
            key={card.id}
            voiceTarget={voiceTarget}
            onSendNow={onSendNow ? (next) => { const a = asAnswer(next); if (a) onSendNow(a); } : undefined}
            tone={tone}
            value={reply}
            disabled={busy || !card.sessionId}
            focused={focusedRow === tiles.length}
            onFocus={() => setFocusedRow(tiles.length)}
            inputRef={replyRef}
            onKeyDown={onReplyKeyDown}
            placeholder={tiles.length ? "Other — your own words go to the manager chat as written…" : "Your answer, to the manager chat word for word…"}
            onChange={(next) => onAnswer(asAnswer(next))}
          />}
        </div>
        {tiles.length === 0 && (
          <p className="text-xs text-text-subtle">
            {draft
              ? "This draft is too long or holds a hidden value, so it cannot be approved here. Answer in words, or open the manager chat."
              : card.payload.options?.length
                ? "These choices are too long or hold a hidden value, so they cannot be pressed here. Answer in words, or open the manager chat."
                : "This card is not shown whole here. Answer in words, or open the manager chat."}
          </p>
        )}
      </>
      )}
      {confirm && <DecisionConfirmStep question={confirm} tone={tone} busy={busy} onConfirm={onConfirm} onCancel={onCancelConfirm} />}
      {card.payload.replyTo && <div className="mx-3.5 mb-3"><PreviousCardSection card={card} /></div>}
      {!!card.replyRequests?.length && <CardFollowUpThread card={card} />}
      {notice && <p className="text-xs text-error-ink" role="alert" data-decision-notice="">{notice}</p>}
      </div>
      {footer && <div className="shrink-0">{footer}</div>}
    </div>
  );
}
