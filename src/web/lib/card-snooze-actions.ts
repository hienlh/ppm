/**
 * What every place that snoozes a card shares (the Waiting on you window, a card's right-click / long-press menu): which
 * cards can be snoozed, taking a snoozed or brought-back card into every store, Show now, and the toast with Undo.
 */
import { toast } from "sonner";
import { unsnoozeAssistantCard } from "@/lib/assistant-cards-api";
import { snoozedToastText } from "@/lib/assistant-card-snooze-text";
import { applyAssistantCard } from "@/stores/assistant-cards-store";
import { applyOpenCardResult } from "@/stores/assistant-open-cards-store";
import { applySnoozedCardResult, useSnoozedCardsStore } from "@/stores/assistant-snoozed-cards-store";
import { SHOWN_WAITING_CARD_KINDS, type AssistantCard } from "../../shared/assistant-cards";

/** Whether Snooze is offered on a card: an open card of a kind Waiting on you lists, not snoozed already, not a sign-in notice. */
export function canSnooze(card: AssistantCard): boolean {
  const signIn = card.kind === "failed" && typeof (card.payload as unknown as { mcpServer?: unknown }).mcpServer === "string";
  return card.status === "open" && SHOWN_WAITING_CARD_KINDS.includes(card.kind) && typeof card.snoozedUntil !== "number" && !signIn;
}

/** A card a snooze or Show now brought, taken into the stream, the waiting list and the Snoozed list. */
export function takeSnoozeResult(card: AssistantCard): void {
  applyAssistantCard(card);
  applyOpenCardResult(card);
  applySnoozedCardResult(card);
}

/** Show now: the card waits again at once, on top. The card as it is now. */
export async function showSnoozedNow(card: AssistantCard): Promise<AssistantCard> {
  const { card: back } = await unsnoozeAssistantCard(card.id);
  return back;
}

/** "Snoozed until 16:30 today", with Undo (= Show now). `take` takes the brought-back card in. */
export function announceSnoozed(card: AssistantCard, take: (card: AssistantCard) => void = takeSnoozeResult): void {
  if (typeof card.snoozedUntil !== "number") return;
  const zone = useSnoozedCardsStore.getState().zone;
  toast.success(snoozedToastText(card.snoozedUntil, Date.now(), zone), {
    action: {
      label: "Undo",
      onClick: () => { showSnoozedNow(card).then(take).catch((e) => toast.error(e instanceof Error ? e.message : "Could not bring it back")); },
    },
  });
}
