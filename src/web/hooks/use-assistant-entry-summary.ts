import { useMemo } from "react";
import { useAssistantWaitingStore, useAssistantWaitingTotal } from "@/stores/assistant-waiting-store";
import { useOpenCards } from "@/stores/assistant-open-cards-store";
import { useHasUnseenWaiting } from "@/stores/waiting-unseen-store";
import { summarizeAssistantEntry, type AssistantEntrySummary } from "@/lib/assistant-entry-summary";

/**
 * The one Assistant entry's numbers (`lib/assistant-entry-summary.ts`), following the waiting
 * counts, the open cards and the "looked at" time from the first mount where `enabled`.
 */
export function useAssistantEntrySummary(enabled = true): AssistantEntrySummary {
  useAssistantWaitingTotal(enabled);
  const cards = useOpenCards(enabled);
  const unseen = useHasUnseenWaiting();
  const total = useAssistantWaitingStore((s) => s.total);
  const decisions = useAssistantWaitingStore((s) => s.decisions);
  const reports = useAssistantWaitingStore((s) => s.reports);
  const replies = useAssistantWaitingStore((s) => s.replies);
  return useMemo(
    () => summarizeAssistantEntry({ total, byProject: {}, decisions, reports, replies }, cards, unseen),
    [total, decisions, reports, replies, cards, unseen],
  );
}
