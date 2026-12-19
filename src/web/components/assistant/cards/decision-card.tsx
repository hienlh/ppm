/**
 * A manager asking the user to decide: needs-decision and urgent reports. The draft, when there is
 * one, is shown whole and verbatim, with hidden characters made visible.
 *
 * "OK, send" (or "OK" with no draft) is offered only when the server says the whole decision is on
 * the card and nothing in it was hidden; it names the exact draft by its hash. A card that offers
 * choices gets one button per choice in place of OK, under the same rule. "Reply" opens the
 * reply bar under the chat (in a manager chat, under the card), where the user's own words go to the manager chat word for word.
 */
import { useCardWindow } from "./card-window-context";
import { useState } from "react";
import { BellRing, Check, ExternalLink, TriangleAlert, Undo2, X } from "@/lib/icons";
import { CardDraft } from "./card-draft";
import { CardImages } from "./card-images";
import { CardFiles } from "./card-files";
import { chooseAssistantCardOption, chooseAssistantCardOptions, dismissAssistantCard, okAssistantCard } from "@/lib/assistant-cards-api";
import { CardChoices } from "./card-choices";
import { CardMultiChoices } from "./card-multi-choices";
import { multiSelectLimits, okDoes, okIrreversible, type AssistantCard } from "../../../../shared/assistant-cards";
import { escapeHiddenCharacters } from "../../../../shared/reveal-hidden-characters";
import { CardConfirmPress } from "./card-confirm-press";
import { CardButton, CardShell, CardText, cardTime } from "./card-shell";
import { openCardManagerChat, useCardAction } from "./use-card-action";
import { useCardReplyHost } from "./card-reply-host";
import { CardHandedOffTasks } from "./card-task-items";

export function DecisionCard({ card, onCard }: { card: AssistantCard; onCard?: (card: AssistantCard) => void }) {
  const { busy, error, run } = useCardAction(onCard);
  const { replyTo, inManagerChat } = useCardReplyHost();
  const windowCard = useCardWindow();
  const limits = multiSelectLimits(card.payload);
  const choices = optionsForCard();
  function optionsForCard() {
    if (limits) return <CardMultiChoices options={card.payload.options ?? []} limits={limits} pressable={card.status === "open" && card.okOffered === true} sentIds={card.answer?.choices?.map(c => c.id)} disabled={busy}
      onSend={(optionIds, confirmed) => void run(() => chooseAssistantCardOptions(card.id, optionIds, { rev: card.payload.rev ?? 0, confirmed }))} />;
    return <CardChoices options={card.payload.options ?? []} pressable={card.status === "open" && card.okOffered === true} chosenId={card.answer?.choice?.id} disabled={busy} onChoose={(optionId, confirmed) => void run(() => chooseAssistantCardOption(card.id, optionId, { rev: card.payload.rev ?? 0, confirmed }))} compact={Boolean(windowCard)} />;
  }
  const urgent = card.kind === "urgent";
  const draft = card.payload.draft;
  const options = card.payload.options ?? [];
  const open = card.status === "open";
  // A press names the card's version it was drawn for: one rewritten since is refused, not answered.
  const rev = card.payload.rev ?? 0;
  const does = options.length === 0 ? okDoes(card.payload) : undefined;
  const okLabel = draft ? "OK, send" : "OK";
  const irreversible = okIrreversible(card.payload);
  const [confirmingOk, setConfirmingOk] = useState(false);
  const pressOk = (confirmed: boolean) => void run(() => okAssistantCard(card.id, draft?.sha256 ?? null, { rev, confirmed }));
  return (
    <CardShell
      card={card}
      look={{ label: urgent ? "Urgent" : "Needs your decision", Icon: urgent ? TriangleAlert : BellRing, tone: "need" }}
      error={error}
      actions={(
        <>
          {windowCard && options.length > 0 && choices}
          {open && card.okOffered && options.length === 0 && (
            <CardButton variant={irreversible ? "danger" : "primary"} disabled={busy} onClick={() => (irreversible ? setConfirmingOk(true) : pressOk(false))}>
              {irreversible ? <TriangleAlert className="size-3.5" /> : <Check className="size-3.5" />}{okLabel}
            </CardButton>
          )}
          {!windowCard && <CardButton disabled={!card.sessionId} onClick={() => replyTo(card)}>
            {!windowCard && <Undo2 className="size-3.5" />}{windowCard ? "Write an answer" : "Reply"}
          </CardButton>}
        </>
      )}
      secondary={(
        <>
          {windowCard && <CardButton variant="ghost" secondary disabled={!card.sessionId} onClick={() => replyTo(card)}>Write an answer</CardButton>}
          {!inManagerChat && (
            <CardButton variant="ghost" secondary title="Open manager chat" onClick={() => openCardManagerChat(card)} disabled={!card.sessionId}>
              <ExternalLink className="size-3.5" />Open chat
            </CardButton>
          )}
          <CardButton variant="ghost" secondary disabled={busy} onClick={() => void run(() => dismissAssistantCard(card.id, card.payload.rev ?? 0))}>
            <X className="size-3.5" />Dismiss
          </CardButton>
        </>
      )}
    >
      {!windowCard && <h4 className="text-[15px] font-semibold leading-snug text-text-primary" data-card-title="">{card.title}</h4>}
      {card.body && <CardText text={card.body} fold={card.status !== "open"} projectName={card.projectName} />}
      <CardImages images={card.payload.images} />
      <CardFiles files={card.payload.files} />
      {card.payload.tasks && <CardHandedOffTasks projectName={card.projectName} tasks={card.payload.tasks} />}
      {!windowCard && limits && choices}
      {!windowCard && !limits && options.length > 0 && (
        <CardChoices
          options={options}
          pressable={open && card.okOffered === true}
          chosenId={card.answer?.choice?.id}
          disabled={busy}
          onChoose={(optionId, confirmed) => void run(() => chooseAssistantCardOption(card.id, optionId, { rev, confirmed }))}
        />
      )}
      {options.length > 0 && !card.okOffered && open && (
        <p className="text-xs text-text-subtle">These choices are too long or hold a hidden value, so they cannot be pressed here. Answer with Reply, or open the manager chat.</p>
      )}
      {draft && <CardDraft draft={draft} />}
      {does && (
        <p className={irreversible ? "text-[13px] text-error-ink" : "text-[13px] text-text-secondary"} data-card-ok-does="">
          <span className="font-semibold">{okLabel}:</span> {escapeHiddenCharacters(does)}
          {irreversible && <span className="font-medium"> Cannot be undone: asks again.</span>}
          {card.payload.effectsText && <span className="block text-[12px] italic text-text-subtle" data-card-ok-effects="">{escapeHiddenCharacters(card.payload.effectsText)}</span>}
        </p>
      )}
      {confirmingOk && open && card.okOffered && (
        <CardConfirmPress
          label={okLabel}
          does={does}
          disabled={busy}
          onConfirm={() => { setConfirmingOk(false); pressOk(true); }}
          onCancel={() => setConfirmingOk(false)}
        />
      )}
      {draft && !card.okOffered && open && (
        <p className="text-xs text-text-subtle">This draft is too long or holds a hidden value, so it cannot be approved here. Answer with Reply, or open the manager chat.</p>
      )}
      {card.payload.updatedAt && card.payload.updateNote && (
        <p className="text-xs text-text-subtle" data-card-updated="">
          Updated {cardTime(card.payload.updatedAt)}: {card.payload.updateNote}
        </p>
      )}
      {card.payload.urgentCapped && (
        <p className="text-xs text-text-subtle">Held for the morning: this manager already raised its urgent reports tonight.</p>
      )}
    </CardShell>
  );
}
