/**
 * An open decision in the "Waiting on you" inbox: the manager's words whole (the window's head,
 * then Markdown, pictures, files, draft, handed-off tasks), and under them, pinned, the answers as
 * large numbered tiles plus "Or answer in your own words…" with mic, attach and send. Pressing a tile only
 * selects it; the Send button (or Enter) sends it, and sending the words answers too. The checks that stop a
 * stale or irreversible answer are the same ones the decision set runs (`sendDecision`), only their screen is this one.
 */
import { useMemo, useRef, type RefObject } from "react";
import { TriangleAlert, Lock } from "@/lib/icons";
import { answerIsReady, decisionTiles, isTicked, sameAnswer, type DecisionAnswer } from "@/lib/decision-set/decision-set-model";
import { cardVoiceTarget } from "@/hooks/use-card-voice-reply";
import { IRREVERSIBLE_QUESTION_PREFIX, multiSelectHint, multiSelectLimits, type AssistantCard } from "../../../../shared/assistant-cards";
import { CardText } from "../cards/card-shell";
import { CardImages } from "../cards/card-images";
import { CardFiles } from "../cards/card-files";
import { CardDraft } from "../cards/card-draft";
import { CardHandedOffTasks } from "../cards/card-task-items";
import { CardWorkingChat } from "../cards/card-working-chat";
import { CardFollowUpThread } from "../cards/card-followup-thread";
import { PreviousCardSection } from "../cards/previous-card-section";
import { CardReplacesLine, CardTaskClosedLine } from "../cards/card-withdrawal-parts";
import { useCardWindow } from "../cards/card-window-context";
import { DecisionReplyField, type ReplyValue } from "../cards/decision-set/decision-reply-field";
import { SET_BUTTON, toneButtons } from "../cards/decision-set/decision-set-buttons";
import { WaitingChoiceTile } from "./waiting-choice-tile";
import { FieldWithHint, enterToSend } from "./waiting-field-hint";
import { keyCap, REPLY_KEY } from "./waiting-inbox-model";
import { useKeySelection } from "./waiting-key-selection";
import { SendSelectedButton } from "./waiting-send-selected-button";

const EMPTY_REPLY: ReplyValue = { text: "", images: [] };

export function WaitingDecisionView({ card, answer, replyRef, busy, notice, confirm, onSelect, onToggle, onSendSelected, onReplyChange, onSendReply, onSendNow, onConfirm, onCancelConfirm }: {
  card: AssistantCard;
  answer: DecisionAnswer | undefined;
  replyRef: RefObject<HTMLTextAreaElement | null>;
  busy: boolean;
  notice?: string;
  confirm?: string;
  /** A tile was pressed: it is selected, nothing is sent. */
  onSelect: (index: number) => void;
  /** A multi-select card's tile was pressed: that option is ticked or unticked, nothing is sent. */
  onToggle?: (optionId: string) => void;
  /** Send was pressed (or Enter) for the selected tile: the answer, and whether it cannot be undone. */
  onSendSelected: (answer: DecisionAnswer, irreversible: boolean) => void;
  onReplyChange: (answer: DecisionAnswer | null) => void;
  onSendReply: (answer: DecisionAnswer) => void;
  onSendNow: (answer: DecisionAnswer) => void;
  onConfirm: () => void;
  onCancelConfirm: () => void;
}) {
  const win = useCardWindow();
  const tiles = decisionTiles(card);
  const keySelection = useKeySelection();
  const picked = keySelection?.kind === "choice" ? tiles[keySelection.index] : undefined;
  const sendRef = useRef<HTMLButtonElement>(null);
  const draft = card.payload.draft;
  const tone = card.kind === "urgent" ? "urgent" : "decision";
  const reply = answer?.kind === "reply" ? answer : EMPTY_REPLY;
  const voiceTarget = useMemo(() => (card.sessionId ? cardVoiceTarget(card) : null), [card.projectName, card.sessionId, card.payload.chat?.providerId]);
  // Kept as typed (a first space included); whether it is enough to send is `answerIsReady`'s.
  const asAnswer = (next: ReplyValue): DecisionAnswer | null =>
    next.text.length || next.images.length ? { kind: "reply", text: next.text, images: next.images, ...(next.voice ? { voice: next.voice } : {}) } : null;
  const readyReply = answer?.kind === "reply" && answerIsReady(card, answer) ? answer : null;
  // A multi-select card: tiles tick, and one Send button shows how many are ticked.
  const limits = multiSelectLimits(card.payload);
  const ticked = answer?.kind === "choose_many" ? answer : null;
  const tickedReady = !!ticked && answerIsReady(card, ticked);
  const tickedIrreversible = !!ticked && ticked.optionIds.some(id => card.payload.options?.find(o => o.id === id)?.irreversible);
  return (
    <div className="@container/set flex h-full min-h-0 flex-col bg-bg" data-decision-card={card.id} data-assistant-card={card.kind} data-card-status={card.status}>
      <div className="min-h-0 flex-1 overflow-y-auto px-4 pb-5 pt-4 @[40rem]/win:px-6 @[40rem]/win:pt-[18px]" data-waiting-scroll="">
        <div className="space-y-2.5">
          {win?.head}
          {card.body && <CardText text={card.body} fold={false} projectName={card.projectName} className="max-w-[68ch] text-text-secondary" />}
          <CardImages images={card.payload.images} />
          {draft && <CardDraft draft={draft} />}
          <CardFiles files={card.payload.files} />
          {card.payload.tasks && <CardHandedOffTasks projectName={card.projectName} tasks={card.payload.tasks} />}
          <CardWorkingChat card={card} />
          <CardReplacesLine card={card} />
          <CardTaskClosedLine card={card} />
          <PreviousCardSection card={card} />
          {card.payload.urgentCapped && <p className="text-xs text-text-secondary">Held for the morning: this manager already raised its urgent reports tonight.</p>}
          {/* Why a card that was answered waits again (the answer never reached the manager chat). */}
          {card.answer?.note && <p className="rounded-md bg-error/10 px-2.5 py-1.5 text-xs text-error-ink" data-card-notice="">{card.answer.note}</p>}
        </div>
      </div>
      <div className="relative shrink-0 border-t border-border-soft bg-panel" data-pinned-actions="">
        {win?.toast}
        <div className="max-h-[55dvh] space-y-2 overflow-y-auto px-3 py-3 @[40rem]/win:px-6">
          {win?.hint}
          {tiles.length > 0 && <p className="text-[10.5px] font-semibold uppercase tracking-[0.06em] text-text-secondary" data-multi-hint={limits ? "" : undefined}>{limits ? multiSelectHint(limits, tiles.length) : tiles.length > 1 ? "Choose one" : "Your answer"}</p>}
          {tiles.length > 0 && (
            <div className="grid grid-cols-1 gap-2 @[34rem]/set:grid-cols-[repeat(auto-fit,minmax(14rem,1fr))]" role="group" aria-label="Answers">
              {tiles.map((tile, i) => (
                <WaitingChoiceTile key={tile.key} index={i} label={tile.label} description={tile.description || undefined} disabled={busy} sends={!limits} multi={!!limits}
                  selected={limits && tile.answer.kind === "choose" ? isTicked(answer, tile.answer.optionId) : sameAnswer(answer, tile.answer)}
                  onSelect={() => {
                    if (limits && tile.answer.kind === "choose") { onToggle?.(tile.answer.optionId); return; }
                    onSelect(i); requestAnimationFrame(() => sendRef.current?.focus({ preventScroll: true }));
                  }}>
                  {tile.irreversible && <span className="inline-flex items-center gap-1 text-[10.5px] font-medium text-error-ink [&_svg]:size-3" data-irreversible=""><TriangleAlert />Cannot be undone: PPM asks again before sending it</span>}
                  {tile.draftSha256 && <span className="inline-flex items-center gap-1 text-[10.5px] text-text-secondary [&_svg]:size-3"><Lock />Bound to this draft (sha256 {tile.draftSha256.slice(0, 8)}…)</span>}
                </WaitingChoiceTile>
              ))}
            </div>
          )}
          {limits && tiles.length > 0
            ? <SendSelectedButton ref={sendRef} label="" busy={busy} ticked={{ count: ticked?.optionIds.length ?? 0, ready: tickedReady }}
                onSend={() => { if (ticked && tickedReady) onSendSelected(ticked, tickedIrreversible); }} />
            : picked && <SendSelectedButton ref={sendRef} label={picked.label} busy={busy} onSend={() => onSendSelected(picked.answer, picked.irreversible === true)} />}
          <FieldWithHint>
          <DecisionReplyField
            // A recording made on one card never carries over to the next.
            key={card.id}
            voiceTarget={voiceTarget}
            cap={keyCap(REPLY_KEY)}
            onSendNow={next => { const a = asAnswer(next); if (a) onSendNow(a); }}
            tone={tone}
            value={reply}
            disabled={busy || !card.sessionId}
            focused={false}
            onFocus={() => {}}
            inputRef={replyRef}
            onKeyDown={enterToSend(() => { if (readyReply) onSendReply(readyReply); }, !!readyReply)}
            placeholder={tiles.length ? "Or answer in your own words…" : "Your answer, to the manager chat word for word…"}
            onChange={next => onReplyChange(asAnswer(next))}
            onSend={() => { if (readyReply) onSendReply(readyReply); }}
            sendDisabled={!readyReply}
          />
          </FieldWithHint>
          <p className="text-[11px] text-text-secondary">Your own words go to the manager chat as written.</p>
          {tiles.length === 0 && (
            <p className="text-xs text-text-secondary">
              {draft ? "This draft is too long or holds a hidden value, so it cannot be approved here. Answer in words, or open the manager chat."
                : card.payload.options?.length ? "These choices are too long or hold a hidden value, so they cannot be pressed here. Answer in words, or open the manager chat."
                : "This card is not shown whole here. Answer in words, or open the manager chat."}
            </p>
          )}
          {confirm && (
            <div className="flex flex-wrap items-center gap-2 rounded-lg border border-warning/40 bg-warning/5 px-3 py-2 text-xs" role="alert" data-decision-confirm="">
              <span className="min-w-0 flex-1">{confirm}</span>
              <button type="button" className={toneButtons(tone).primary} onClick={onConfirm} disabled={busy}>{confirm.startsWith(IRREVERSIBLE_QUESTION_PREFIX) ? "Yes, do it" : "Send anyway"}</button>
              {confirm.startsWith(IRREVERSIBLE_QUESTION_PREFIX) && <button type="button" className={SET_BUTTON.plain} onClick={onCancelConfirm} disabled={busy}>Cancel</button>}
            </div>
          )}
          {!!card.replyRequests?.length && <CardFollowUpThread card={card} />}
          {notice && <p className="text-xs text-error-ink" role="alert" data-decision-notice="">{notice}</p>}
          {win?.reply}
        </div>
      </div>
    </div>
  );
}
