/**
 * The collapsed sidebar of a medium-width "Waiting on you" window: a narrow rail with one kind tile per request (its
 * title is the tile's name), a dot on the ones not opened yet, and a button that opens the full list over the request.
 * The rows are the same requests in the same order as the list.
 */
import { PanelLeftOpen } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { ICON_CONTROL_SIZE } from "@/lib/control-size";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import { kindLook, KindTile } from "./waiting-kind-look";

export function WaitingRail({ rows, currentId, unread, open, onToggle, onSelect }: {
  rows: readonly AssistantCard[]; currentId: string | undefined; unread: ReadonlySet<string>;
  open: boolean; onToggle: () => void; onSelect: (card: AssistantCard) => void;
}) {
  return (
    <aside aria-label="Requests (collapsed)" data-waiting-rail="" className="flex w-14 shrink-0 flex-col items-center gap-1 overflow-y-auto border-r border-border-soft bg-bg py-2 [scrollbar-width:none]">
      <button type="button" onClick={onToggle} aria-expanded={open} aria-label="Show the list" title="Show the list" data-waiting-rail-toggle=""
        className={cn(ICON_CONTROL_SIZE, "mb-1 inline-flex shrink-0 items-center justify-center rounded-full text-text-secondary transition-colors can-hover:hover:bg-surface-hover can-hover:hover:text-text [&_svg]:size-4")}>
        <PanelLeftOpen />
      </button>
      {rows.map(card => (
        <button key={card.id} type="button" onClick={() => onSelect(card)} aria-current={card.id === currentId} aria-label={card.title} title={card.title}
          data-waiting-item={card.id} data-unread={unread.has(card.id) ? "" : undefined}
          className={cn("relative grid size-10 shrink-0 place-items-center rounded-[10px] transition-colors can-hover:hover:bg-surface-hover", card.id === currentId && "bg-panel shadow-[0_0_0_1px_var(--border-soft)] can-hover:hover:bg-panel")}>
          <KindTile look={kindLook(card)} />
          {unread.has(card.id) && <span role="img" aria-label="Unread" className="absolute right-1 top-1 size-[7px] rounded-full bg-primary ring-2 ring-bg" />}
        </button>
      ))}
    </aside>
  );
}
