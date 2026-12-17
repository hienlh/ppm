/**
 * What the inbox says in its toast after something happened to a request the user was looking at: a report marked read,
 * a decision dismissed, or one answered, allowed, denied or approved. It is only said: what the user sent was selected and
 * then sent on purpose, so nothing offers to take it back.
 * Nothing is said for what the card's author took back (`announceWithdrawal` does that) or for a card
 * the user never opened here.
 */
import { useEffect, useRef } from "react";
import { isReportCard, useOpenCardsStore } from "@/stores/assistant-open-cards-store";
import { cardWithdrawal, type AssistantCard } from "../../../../shared/assistant-cards";

/** What to say about a card that stopped waiting after the user dealt with it; null to say nothing. */
export function departureText(card: AssistantCard): string | null {
  // A bulk "Dismiss all reports" has its own toast and Undo for the whole batch.
  if (card.answer?.by !== "user" || card.answer.bulk || cardWithdrawal(card)) return null;
  if (card.status === "dismissed") return isReportCard(card) ? "Marked as read" : "Dismissed";
  if (card.status !== "answered" && card.status !== "resolved") return null;
  const where = card.answer.channel === "telegram" ? " on Telegram" : "";
  if (card.kind === "approval") return `${card.answer.approved ? "Allowed" : "Denied"} “${card.title}”${where}`;
  if (card.kind === "rules_change") return `${card.answer.note ?? "Decided"}${where}`;
  // Words typed on the card answer it too; the manager comes back with a card of its own.
  if (!card.answer.choice && !card.answer.ok && card.answer.note?.startsWith("You replied")) return `Reply sent${where}`;
  return `Answered “${card.answer.choice?.label ?? card.title}”${where}`;
}

export function useInboxAnnouncements({ viewed, show }: {
  /** Ids of the requests opened in this window. */
  viewed: React.MutableRefObject<Set<string>>;
  show: (text: string) => void;
}) {
  const departed = useOpenCardsStore(s => s.departed);
  const departedSeen = useRef(useOpenCardsStore.getState().departed?.nonce ?? 0);

  useEffect(() => {
    if (!departed || departed.nonce === departedSeen.current) return;
    departedSeen.current = departed.nonce;
    const card = departed.card;
    if (!viewed.current.has(card.id)) return;
    const text = departureText(card);
    if (text) show(text);
  }, [departed, viewed, show]);
}
