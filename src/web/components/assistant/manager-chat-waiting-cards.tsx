/** Project-scoped Waiting launcher above a manager chat composer. */
import { openWaitingWindow } from "./waiting/open-waiting-window";
import { WaitingCounts } from "./waiting-counts";
import { waitingSplit, useOpenCards, orderWaitingCards, isReportCard } from "@/stores/assistant-open-cards-store";
import { TEXT_BUTTON } from "@/lib/control-size";
import { useManagerChats } from "@/hooks/use-manager-chats";
import { ANSWERABLE_CARD_KINDS, type AssistantCard } from "../../../shared/assistant-cards";
export const MANAGER_WAITING_NOTE = "Open this project's Waiting window.";
export function managerChatWaitingCards(cards: readonly AssistantCard[], sessionId: string): AssistantCard[] {
  return orderWaitingCards(cards.filter(c => c.sessionId === sessionId && !ANSWERABLE_CARD_KINDS.includes(c.kind) && !isReportCard(c)));
}
export function ManagerChatWaitingCards({ sessionId }: { sessionId: string | null }) {
  const managers = useManagerChats();
  const manager = managers?.find(m => m.sessionId === sessionId);
  const all = useOpenCards(Boolean(manager));
  if (!manager || !all?.length) return null;
  const mine = all.filter(card => card.projectName === manager.projectName);
  if (!mine.length) return null;
  return <div className="px-3 py-1" data-manager-waiting-cards=""><button className={TEXT_BUTTON + " inline-flex items-center gap-2 bg-accent-wash text-text"} onClick={() => openWaitingWindow({ project: manager.projectName })}>
    Waiting on you<WaitingCounts {...waitingSplit(mine)} compact />
  </button></div>;
}
