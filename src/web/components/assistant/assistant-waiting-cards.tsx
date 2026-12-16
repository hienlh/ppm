/** Opens the standalone Waiting window from the Assistant composer. */
import { BellRing } from "@/lib/icons";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { useAssistantCardsStore } from "@/stores/assistant-cards-store";
import { useOpenCards } from "@/stores/assistant-open-cards-store";
import { useAssistantWaitingParts } from "@/stores/assistant-waiting-store";
import { useHasUnseenWaiting } from "@/stores/waiting-unseen-store";
import { openWaitingWindow } from "./waiting/open-waiting-window";
import { WaitingCounts, waitingCountLabel } from "./waiting-counts";
export const WAITING_LABEL = "Waiting on you";
export function AssistantWaitingChip() {
  useOpenCards();
  const counts = useAssistantWaitingParts();
  const filter = useAssistantCardsStore(s => s.filter);
  const unseen = useHasUnseenWaiting();
  const total = counts.decisions + counts.reports + (counts.replies ?? 0);
  if (!total) return null;
  return <button className={TEXT_CONTROL_HEIGHT + " inline-flex shrink-0 items-center whitespace-nowrap gap-1.5 rounded-full bg-accent-wash px-2.5 text-[11.5px] text-text max-md:px-[5px]"}
    onClick={() => openWaitingWindow({ project: filter })} data-waiting-dock="" data-waiting-chip="" data-waiting-count={total}
    data-waiting-unseen={unseen ? "" : undefined}
    aria-label={`${WAITING_LABEL}: ${waitingCountLabel(counts.decisions, counts.reports, counts.replies)}${unseen ? " · new since you last looked" : ""}`}>
    {/* The dot sits on the bell, inside the chip, so the footer row's sideways clip never cuts it. */}
    <span className="relative inline-flex shrink-0"><BellRing className="size-3.5 shrink-0" />
      {unseen && <span aria-hidden className="absolute -right-[3px] -top-[3px] size-2 rounded-full bg-error ring-2 ring-background" data-waiting-unseen-dot="" />}
    </span><span className={unseen ? "font-semibold max-md:hidden" : "max-md:hidden"}>Waiting</span><span className="max-md:hidden"><WaitingCounts {...counts} compact /></span><span className="md:hidden"><WaitingCounts {...counts} totalBadge /></span>
  </button>;
}
/** Also available without an AI provider: opening the window needs no chat. */
export function AssistantWaitingList() {
  return <div className="p-4"><AssistantWaitingChip /></div>;
}
