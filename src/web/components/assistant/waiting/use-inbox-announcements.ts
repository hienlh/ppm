/**
 * What the inbox says in its toast after something happened to a request the user was looking at:
 *   - an answer waiting out its five seconds: "Answered “Merge now”" with an Undo that takes it back;
 *   - a report marked read: Undo brings it back (the server restores a report the user dismissed);
 *   - a decision dismissed, or one answered, allowed, denied or approved: said, with no Undo, because
 *     the server cannot take those back.
 * Nothing is said for what the card's author took back (`announceWithdrawal` does that) or for a card
 * the user never opened here.
 */
import { useEffect, useRef } from "react";
import { applyAssistantCard } from "@/stores/assistant-cards-store";
import { applyOpenCardResult, isReportCard, useOpenCardsStore } from "@/stores/assistant-open-cards-store";
import { resyncAssistantWaiting } from "@/stores/assistant-waiting-store";
import { restoreAssistantCard } from "@/lib/assistant-cards-api";
import { cardWithdrawal, type AssistantCard } from "../../../../shared/assistant-cards";
import { UNDO_WINDOW_MS, undoHeldAnswer, useHeldAnswers } from "./waiting-held-answers";

/** What to say about a card that stopped waiting after the user dealt with it; null to say nothing. */
export function departureText(card: AssistantCard): { text: string; canUndo: boolean } | null {
  // A bulk "Dismiss all reports" has its own toast and Undo for the whole batch.
  if (card.answer?.by !== "user" || card.answer.bulk || cardWithdrawal(card)) return null;
  // The server brings back a report the user dismissed (and what its author withdrew), never a dismissed decision.
  if (card.status === "dismissed") return isReportCard(card) ? { text: "Marked as read", canUndo: true } : { text: "Dismissed", canUndo: false };
  if (card.status !== "answered" && card.status !== "resolved") return null;
  const where = card.answer.channel === "telegram" ? " on Telegram" : "";
  if (card.kind === "approval") return { text: `${card.answer.approved ? "Allowed" : "Denied"} “${card.title}”${where}`, canUndo: false };
  if (card.kind === "rules_change") return { text: `${card.answer.note ?? "Decided"}${where}`, canUndo: false };
  return { text: `Answered “${card.answer.choice?.label ?? card.title}”${where}`, canUndo: false };
}

export function useInboxAnnouncements({ viewed, show, onRestore }: {
  /** Ids of the requests opened in this window. */
  viewed: React.MutableRefObject<Set<string>>;
  show: (text: string, undo?: () => void) => void;
  /** A request came back (Undo): select it again. */
  onRestore: (card: AssistantCard) => void;
}) {
  const departed = useOpenCardsStore(s => s.departed);
  const held = useHeldAnswers(s => s.last);
  const departedSeen = useRef(useOpenCardsStore.getState().departed?.nonce ?? 0);
  const heldSeen = useRef(useHeldAnswers.getState().last?.nonce ?? 0);
  // An answer that went out after its five seconds was said when it was given.
  const said = useRef(new Set<string>());

  const sent = useHeldAnswers(s => s.sent);
  const sentSeen = useRef(useHeldAnswers.getState().sent?.nonce ?? 0);
  // Once it really went out the toast says so (only if nothing newer replaced it meanwhile).
  useEffect(() => {
    if (!sent || sent.nonce === sentSeen.current) return;
    sentSeen.current = sent.nonce;
    // Never over the toast of a newer answer that still has its Undo.
    if (useHeldAnswers.getState().ids.length === 0) show(sent.text);
  }, [sent, show]);

  useEffect(() => {
    if (!held || held.nonce === heldSeen.current) return;
    heldSeen.current = held.nonce;
    said.current.add(held.card.id);
    show(`${held.text} · sending in ${UNDO_WINDOW_MS / 1000} s`, () => {
      const back = undoHeldAnswer(held.card.id);
      said.current.delete(held.card.id);
      if (back) onRestore(back); else show("Already sent");
    });
  }, [held, show, onRestore]);

  useEffect(() => {
    if (!departed || departed.nonce === departedSeen.current) return;
    departedSeen.current = departed.nonce;
    const card = departed.card;
    if (said.current.delete(card.id) || !viewed.current.has(card.id)) return;
    const line = departureText(card);
    if (!line) return;
    show(line.text, line.canUndo ? () => {
      void restoreAssistantCard(card.id).then(({ card: restored }) => {
        applyAssistantCard(restored); applyOpenCardResult(restored); resyncAssistantWaiting(); onRestore(restored);
      }).catch(() => show("Could not bring it back"));
    } : undefined);
  }, [departed, viewed, show, onRestore]);
}
