/**
 * The cards among the Assistant's messages: a card that waits on the user is a compact row that
 * opens the Waiting window on it (answers are given there only); a card that no longer waits is
 * drawn in its finished form.
 */
import { useEffect, useMemo } from "react";
import { useManagerChats } from "@/hooks/use-manager-chats";
import {
  ensureAssistantCards, loadEarlierAssistantCards, useAssistantCardsStore,
} from "@/stores/assistant-cards-store";
import { collapsedWakeTurns, hiddenByProjectFilter } from "@/lib/assistant-stream-filter";
import { rowTimes } from "@/lib/assistant-timeline-merge";
import type { ChatTimelineExtension, ChatTimelineItem } from "@/components/chat/chat-timeline-extension";
import { REPORT_KINDS, type AssistantCard as Card } from "../../../shared/assistant-cards";
import { AssistantCard } from "./cards/assistant-card";
import { AnsweredCardFold, isAnsweredDecision } from "./cards/answered-card-fold";
import { WaitingStreamRow } from "./cards/waiting-stream-row";
import { isWaitingCard, useOpenCards } from "@/stores/assistant-open-cards-store";
import { WakeTurnLine } from "./wake-turn-line";

/** Report cards that landed in a wake turn's window: what that turn read. */
export function reportsRead(cards: readonly Card[], since: number, at: number): number {
  return cards.filter((c) => (REPORT_KINDS as readonly string[]).includes(c.kind) && c.createdAt > since && c.createdAt <= at).length;
}

/**
 * Whether older cards should be fetched to keep up with the chat's history: the loaded messages
 * reach further back than the oldest loaded card, and the server has older ones.
 */
export function needsEarlierCards(oldestRowAt: number | null, cards: readonly Card[], nextBefore: number | null): boolean {
  if (nextBefore === null || oldestRowAt === null || cards.length === 0) return false;
  return oldestRowAt < cards[cards.length - 1]!.createdAt;
}

/**
 * The cards the stream draws: its loaded pages plus every waiting card the filter lets in that no
 * loaded page holds yet (a card that just arrived, or one older than the loaded history). A card
 * both lists hold is taken from whichever saw it change last, so an answer given anywhere turns
 * its row finished at once, never back to waiting.
 */
export function streamCards(loaded: readonly Card[], waiting: readonly Card[], filter: string | null): Card[] {
  const open = new Map(waiting.filter(c => !filter || c.projectName === filter).map(c => [c.id, c]));
  const merged = loaded.map(card => {
    const other = open.get(card.id);
    open.delete(card.id);
    return other && other.updatedAt > card.updatedAt ? other : card;
  });
  return [...merged, ...open.values()];
}

/** How a card is drawn: a compact row while it waits, its finished form once it does not. */
export function cardNode(card: Card) {
  if (isWaitingCard(card)) return <WaitingStreamRow card={card} />;
  return isAnsweredDecision(card) ? <AnsweredCardFold card={card} /> : <AssistantCard card={card} />;
}

export function useAssistantStreamTimeline(): ChatTimelineExtension {
  useEffect(() => ensureAssistantCards(), []);
  const open = useOpenCards();
  const cards = useAssistantCardsStore((s) => s.cards);
  const filter = useAssistantCardsStore((s) => s.filter);
  const nextBefore = useAssistantCardsStore((s) => s.nextBefore);
  const managers = useManagerChats();
  const managerSession = filter ? managers?.find((m) => m.projectName === filter)?.sessionId ?? null : null;

  return useMemo<ChatTimelineExtension>(() => ({
    build: (rows) => {
      const list = cards ?? [];
      const items: ChatTimelineItem[] = streamCards(list, open ?? [], filter).map(card => ({
        key: `card:${card.id}`, at: card.createdAt, node: cardNode(card),
        // A waiting card is drawn even before the history page that reaches its time has loaded.
        keep: isWaitingCard(card),
      }));
      const hidden = new Set<string>();
      for (const turn of collapsedWakeTurns(rows)) {
        for (const id of turn.ids) hidden.add(id);
        if (!filter) items.push({ key: `wake:${turn.ids[0]}`, at: turn.at, node: <WakeTurnLine reports={reportsRead(list, turn.since, turn.at)} /> });
      }
      if (filter) for (const id of hiddenByProjectFilter(rows, { projectName: filter, sessionId: managerSession })) hidden.add(id);
      // With every project shown, older cards follow the history the user scrolled back to.
      const times = rowTimes(rows);
      if (!filter && needsEarlierCards(times.length ? times[0]! : null, list, nextBefore)) {
        setTimeout(() => void loadEarlierAssistantCards(), 0);
      }
      return { items, hidden };
    },
    manualPaging: !!filter,
    hasEarlier: nextBefore !== null,
    onLoadEarlier: () => void loadEarlierAssistantCards(),
  }), [cards, open, filter, managerSession, nextBefore]);
}
