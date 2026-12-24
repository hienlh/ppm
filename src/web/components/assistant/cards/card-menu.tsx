/**
 * A card's menu: right-click on a desktop, long press → bottom sheet on a phone (the adaptive
 * menu, which disarms its press on `touchcancel`, so a scroll that starts on a card opens
 * nothing). It repeats the card's lesser actions: Reply (the user's own words to the card's
 * manager chat), Open manager chat, Snooze… (the times, as a panel or a bottom sheet) and Dismiss.
 */
import { useState, type ReactNode } from "react";
import { toast } from "sonner";
import {
  ContextMenu, ContextMenuContent, ContextMenuItem, ContextMenuTrigger,
} from "@/components/ui/adaptive-context-menu";
import { cardRefusal, dismissAssistantCard } from "@/lib/assistant-cards-api";
import { announceSnoozed, canSnooze, takeSnoozeResult } from "@/lib/card-snooze-actions";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { applyAssistantCard } from "@/stores/assistant-cards-store";
import { useCardReplyStore } from "@/stores/assistant-card-reply-store";
import { useCardReplyHost, type CardReplyHost } from "./card-reply-host";
import { MANAGER_REPLY_CARD_KINDS, type AssistantCard } from "../../../../shared/assistant-cards";
import { cardDismissable } from "../../../../shared/mcp-sign-in-card";
import { openCardManagerChat } from "./use-card-action";
import { CardSnoozeMenu } from "../waiting/card-snooze-menu";

export interface CardMenuItem {
  label: string;
  run: () => void;
  destructive?: boolean;
}

export function cardMenuItems(card: AssistantCard, host?: CardReplyHost, onSnooze?: () => void): CardMenuItem[] {
  const items: CardMenuItem[] = [];
  const hasManager = !!card.sessionId && !!card.projectName;
  const replyTo = host?.replyTo ?? ((c: AssistantCard) => useCardReplyStore.getState().replyTo(c));
  if (hasManager && MANAGER_REPLY_CARD_KINDS.includes(card.kind)) {
    items.push({ label: "Reply", run: () => replyTo(card) });
  }
  if (hasManager && !host?.inManagerChat) items.push({ label: "Open manager chat", run: () => openCardManagerChat(card) });
  // A snooze answers nothing: offered on every card that waits, approvals and questions included.
  if (onSnooze && canSnooze(card)) items.push({ label: "Snooze…", run: onSnooze });
  if (card.status === "open" && cardDismissable(card)) {
    items.push({
      label: "Dismiss",
      destructive: true,
      run: () => {
        dismissAssistantCard(card.id, card.payload.rev ?? 0)
          .then((res) => applyAssistantCard(res.card))
          .catch((e) => toast.error(cardRefusal(e).error));
      },
    });
  }
  return items;
}

export function CardMenu({ card, children }: { card: AssistantCard; children: ReactNode }) {
  const [snoozing, setSnoozing] = useState(false);
  const mobile = useIsMobile();
  const items = cardMenuItems(card, useCardReplyHost(), () => setSnoozing(true));
  if (items.length === 0) return <>{children}</>;
  return (
    <>
      <ContextMenu>
        <ContextMenuTrigger asChild>{children}</ContextMenuTrigger>
        <ContextMenuContent data-card-menu="">
          {items.map((item) => (
            <ContextMenuItem key={item.label} variant={item.destructive ? "destructive" : "default"} onClick={item.run} className="min-h-11 md:min-h-0">
              {item.label}
            </ContextMenuItem>
          ))}
        </ContextMenuContent>
      </ContextMenu>
      {snoozing && (
        <CardSnoozeMenu card={card} sheet={mobile} floating={!mobile} onClose={() => setSnoozing(false)}
          onSnoozed={(snoozed) => { takeSnoozeResult(snoozed); announceSnoozed(snoozed); }}
          onError={(message) => toast.error(message)} />
      )}
    </>
  );
}
