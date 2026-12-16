/**
 * Which card the Assistant's composer is answering, if any: set by a card's Edit button, cleared
 * by the bar's close button, by a sent reply, and when the Assistant view goes away. Reply-to mode
 * never sticks: the next message after a reply goes to the Assistant again.
 */
import { create } from "zustand";
import { REPORT_CARD_KINDS, cardWithdrawal, type AssistantCard } from "../../shared/assistant-cards";

export interface CardReplyTarget {
  cardId: string;
  projectName: string | null;
  title: string;
  /** The chat the card came from: a spoken reply's tidy-up reads it (`useCardVoiceReply`). */
  sessionId?: string | null;
  providerId?: string;
  /** A done or failed report that its manager did not withdraw: a reply to it after an earlier answer is normal, so it is never asked about. */
  report?: true;
}

/** The reply target for a card. */
export const cardReplyTarget = (card: AssistantCard): CardReplyTarget => ({
  cardId: card.id, projectName: card.projectName, title: card.title, sessionId: card.sessionId,
  ...(card.payload.chat ? { providerId: card.payload.chat.providerId } : {}),
  ...(REPORT_CARD_KINDS.includes(card.kind) && !cardWithdrawal(card) ? { report: true as const } : {}),
});

interface CardReplyState {
  target: CardReplyTarget | null;
  replyTo: (card: AssistantCard) => void;
  close: () => void;
}

export const useCardReplyStore = create<CardReplyState>((set) => ({
  target: null,
  replyTo: (card) => set({ target: cardReplyTarget(card) }),
  close: () => set({ target: null }),
}));
