/**
 * Snooze in the Waiting on you window: the Snooze button's menu for the open request, the "Snoozed" section under the
 * list, the toast with Undo after a snooze, and Show now. Kept out of `waiting-window.tsx`, which only places the parts.
 */
import { useCallback, useState } from "react";
import { toast } from "sonner";
import { unsnoozeAssistantCard } from "@/lib/assistant-cards-api";
import { snoozedToastText } from "@/lib/assistant-card-snooze-text";
import { applySnoozedCardResult, useSnoozedCards } from "@/stores/assistant-snoozed-cards-store";
import { SHOWN_WAITING_CARD_KINDS, type AssistantCard } from "../../../../shared/assistant-cards";
import { CardSnoozeMenu } from "./card-snooze-menu";
import { WaitingSnoozedSection } from "./waiting-snoozed-section";

/** Whether the Snooze button is on for a card: an open card of a kind Waiting on you lists, not already snoozed. */
export function canSnooze(card: AssistantCard): boolean {
  const signIn = card.kind === "failed" && typeof (card.payload as unknown as { mcpServer?: unknown }).mcpServer === "string";
  return card.status === "open" && SHOWN_WAITING_CARD_KINDS.includes(card.kind) && typeof card.snoozedUntil !== "number" && !signIn;
}

export function useWaitingSnooze({ current, sheet, now, changed, show, open }: {
  current: AssistantCard | undefined;
  /** A phone-width window: the menu is a bottom sheet. */
  sheet: boolean;
  now: number;
  /** Takes in a card an action brought (the window's own `changed`). */
  changed: (card: AssistantCard) => void;
  /** The window's own toast line, for a refusal. */
  show: (text: string) => void;
  /** Opens a card from the Snoozed section in the detail. */
  open: (card: AssistantCard) => void;
}) {
  const { cards, zone } = useSnoozedCards();
  const [menuFor, setMenuFor] = useState<string | null>(null);
  const close = useCallback(() => setMenuFor(null), []);

  const take = useCallback((card: AssistantCard) => { changed(card); applySnoozedCardResult(card); }, [changed]);

  const showNow = useCallback(async (card: AssistantCard) => {
    try { take((await unsnoozeAssistantCard(card.id)).card); }
    catch (e) { show(e instanceof Error ? e.message : "Could not bring this request back"); }
  }, [take, show]);

  const snoozed = useCallback((card: AssistantCard) => {
    take(card);
    if (typeof card.snoozedUntil === "number") {
      toast.success(snoozedToastText(card.snoozedUntil, Date.now(), zone), { action: { label: "Undo", onClick: () => void showNow(card) } });
    }
  }, [take, zone, showNow]);

  const menuOpen = !!current && menuFor === current.id;
  const menu = menuOpen && current
    ? <CardSnoozeMenu card={current} sheet={sheet} onClose={close} onSnoozed={snoozed} onError={show} />
    : null;
  const section = <WaitingSnoozedSection cards={cards ?? []} zone={zone} now={now} currentId={current?.id} onSelect={open} onShowNow={card => void showNow(card)} />;

  return {
    menu,
    menuOpen,
    snoozable: !!current && canSnooze(current),
    toggle: () => setMenuFor(id => (current && id !== current.id ? current.id : null)),
    section,
  };
}
