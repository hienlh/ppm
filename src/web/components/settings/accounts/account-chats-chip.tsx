/**
 * "💬 3": how many chats are running on this account now. Pressing it lists them, each with the
 * project it belongs to; picking one opens that chat (a window on a desktop, a tab on a phone).
 */
import { MessageSquare } from "@/lib/icons";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import {
  DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuLabel, DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { openManagerChat } from "@/components/assistant/open-manager-chat";
import type { AccountRow } from "@/lib/accounts-view/account-row-model";
import type { RunningChat } from "./use-running-chats";

export function openRunningChat(chat: RunningChat): void {
  const title = chat.title?.trim() || "Chat";
  void openManagerChat({ projectName: chat.project, sessionId: chat.sessionId, chat: { title, providerId: chat.provider } });
}

export function AccountChatsChip({ row, chats, asPill }: {
  row: AccountRow;
  chats: RunningChat[];
  /** Beside the name (narrow tables) rather than in its own column. */
  asPill?: boolean;
}) {
  if (chats.length === 0) return asPill ? null : <span className="text-xs text-text-subtle" aria-label="No chats running">—</span>;
  // It opens a menu, so it takes the chip size of design-guidelines rule 3 (28px, 26px on a phone);
  // the display-only pills beside it stay small as drawn.
  const look = asPill
    ? `inline-flex ${TEXT_CONTROL_HEIGHT} shrink-0 items-center gap-1 rounded-full bg-primary/10 px-2 text-[11.5px] font-medium text-primary hover:bg-primary/15`
    : `inline-flex ${TEXT_CONTROL_HEIGHT} items-center gap-1 rounded-full px-2 font-mono text-[11.5px] font-medium text-primary hover:bg-primary/10`;
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <button
          type="button"
          className={`${look} cursor-pointer`}
          aria-label={`${chats.length} chat${chats.length > 1 ? "s" : ""} running on ${row.name}`}
          data-testid="account-chats-chip"
          onClick={(e) => e.stopPropagation()}
        >
          <MessageSquare className="size-3" />{chats.length}
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-[270px]" onClick={(e) => e.stopPropagation()}>
        <DropdownMenuLabel className="text-xs">Running on {row.name} · {chats.length}</DropdownMenuLabel>
        {chats.map((c) => (
          <DropdownMenuItem key={c.sessionId} onSelect={() => openRunningChat(c)} className="gap-2 text-xs" data-testid="account-running-chat">
            <MessageSquare className="size-3.5 text-text-subtle" />
            <span className="min-w-0 flex-1 truncate">{c.title?.trim() || c.sessionId.slice(0, 8)}</span>
            <span className="shrink-0 text-[11px] text-text-subtle">{c.project}</span>
          </DropdownMenuItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
