/** Opens the standalone Waiting window from the Assistant composer. */
import { BellRing } from "@/lib/icons";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { useAssistantCardsStore } from "@/stores/assistant-cards-store";
import { useOpenCards } from "@/stores/assistant-open-cards-store";
import { useAssistantWaitingParts } from "@/stores/assistant-waiting-store";
import { openWaitingWindow } from "./waiting/open-waiting-window";
import { WaitingCounts, waitingCountLabel } from "./waiting-counts";
export const WAITING_LABEL = "Waiting on you";
export function AssistantWaitingChip() {
  useOpenCards();
  const counts = useAssistantWaitingParts();
  const filter = useAssistantCardsStore(s => s.filter);
  const total = counts.decisions + counts.reports;
  if (!total) return null;
  return <button className={TEXT_CONTROL_HEIGHT + " inline-flex items-center gap-2 rounded-full bg-accent-wash px-2.5 text-[11.5px] text-text max-md:px-[5px]"}
    onClick={() => openWaitingWindow({ project: filter })} data-waiting-dock="" data-waiting-chip="" data-waiting-count={total}
    aria-label={`${WAITING_LABEL}: ${waitingCountLabel(counts.decisions, counts.reports)}`}>
    <BellRing className="size-3.5" />{WAITING_LABEL}<WaitingCounts {...counts} compact />
  </button>;
}
/** Also available without an AI provider: opening the window needs no chat. */
export function AssistantWaitingList() {
  return <div className="p-4"><AssistantWaitingChip /></div>;
}
