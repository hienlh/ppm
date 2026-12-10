/**
 * The chat doing the work a manager's report is about, as one row on the card: which chat it is
 * (the one the report named, or the one working on the card's task) and "Open chat", which opens it
 * the way every card opens a chat (`openManagerChat`: a window on a desktop, a tab on a phone) under
 * that chat's own provider. PPM works the chat out (`card.openChat`); a card that names none, or
 * names only its manager chat (which "Open manager chat" already opens), has no row.
 *
 * Shown whatever the card's status: the chat is worth opening after the card was answered too.
 */
import { ExternalLink, MessageCircle } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { TEXT_BUTTON } from "@/lib/control-size";
import type { AssistantCard, CardOpenChat } from "../../../../shared/assistant-cards";
import { openManagerChat } from "../open-manager-chat";

/** How the row says which chat it is: "Working on ppm/12" or "About". */
export function workingChatCaption(chat: CardOpenChat): string {
  return chat.via === "task" && chat.taskRef ? `Working on ${chat.taskRef}` : "About";
}

/** Opens the card's chat; false when the card has none to open. */
export function openCardWorkingChat(card: Pick<AssistantCard, "projectName" | "openChat">): boolean {
  const chat = card.openChat;
  if (!chat || !card.projectName) return false;
  void openManagerChat({ projectName: card.projectName, sessionId: chat.sessionId, chat: { title: chat.title, providerId: chat.providerId } });
  return true;
}

export function CardWorkingChat({ card, className }: { card: Pick<AssistantCard, "projectName" | "openChat">; className?: string }) {
  const chat = card.openChat;
  if (!chat || !card.projectName) return null;
  return (
    <div
      className={cn("flex min-w-0 items-center gap-2 rounded-md border border-border bg-panel-2 py-1 pl-2.5 pr-1", className)}
      data-card-working-chat={chat.sessionId}
      data-via={chat.via}
    >
      <MessageCircle className="size-3.5 shrink-0 text-text-subtle" />
      <span className="flex min-w-0 flex-1 items-baseline gap-1.5 text-[13px]">
        <span className="shrink-0 text-text-subtle">{workingChatCaption(chat)}</span>
        <span className="min-w-0 truncate text-text-primary" title={chat.title}>{chat.title}</span>
      </span>
      {/* A text button: 28px, 26px on a phone (docs/design-guidelines.md rule 3; no 44px minimum). */}
      <button
        type="button"
        onClick={() => openCardWorkingChat(card)}
        title={`Open ${chat.title}`}
        className={cn(
          "inline-flex shrink-0 items-center whitespace-nowrap border border-border bg-surface font-medium text-text-primary transition-colors can-hover:hover:bg-surface-elevated",
          TEXT_BUTTON,
        )}
        data-card-open-working-chat=""
      >
        <ExternalLink className="size-3.5" />Open chat
      </button>
    </div>
  );
}
