import { cn } from "@/lib/utils";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import { kindLook, KindTile } from "./waiting-kind-look";
import { rowTime } from "./waiting-inbox-model";

/**
 * One request in the list: a tinted icon for what it is, the title on up to two lines, "project ·
 * kind" under it, and on the right how long it has waited (red "due 20m" when it gives up by itself)
 * with a blue dot while it has not been opened. The row being read has the accent wash and a bar.
 */
export function WaitingRow({ card, selected, unread, onSelect, now }: {
  card: AssistantCard; selected: boolean; unread: boolean; onSelect: () => void; now: number;
}) {
  const look = kindLook(card);
  const time = rowTime(card, now);
  return (
    <button
      type="button"
      onClick={onSelect}
      aria-current={selected}
      data-waiting-item={card.id}
      data-unread={unread ? "" : undefined}
      className={cn(
        "relative my-px flex w-full items-start gap-2.5 rounded-[10px] py-2 pl-2 pr-2.5 text-left transition-colors can-hover:hover:bg-surface-hover @max-[40rem]/win:py-2.5",
        // The row being read is the one secondary surface (the same as the answer tiles) with a hairline, not a tint of its own.
        selected && "bg-panel shadow-[0_0_0_1px_var(--border-soft)] can-hover:hover:bg-panel before:absolute before:inset-y-2.5 before:left-0 before:w-[3px] before:rounded-r-[3px] before:bg-primary",
      )}
    >
      <KindTile look={look} className="mt-px" />
      <span className="flex min-w-0 flex-1 flex-col gap-[3px]">
        <span className={cn("line-clamp-2 break-words text-[13px] leading-[18px] @max-[40rem]/win:text-sm @max-[40rem]/win:leading-[19px]", unread || selected ? "font-semibold text-text" : "font-medium text-text-secondary")}>{card.title}</span>
        <span className="flex items-center gap-1.5 whitespace-nowrap text-[11.5px] leading-4 text-text-secondary">
          <span className="min-w-0 truncate">{card.projectName ?? "PPM"}</span>
          <i aria-hidden className="size-[3px] shrink-0 rounded-full bg-current" />
          <span className="shrink-0">{look.label}</span>
        </span>
      </span>
      <span className="flex shrink-0 flex-col items-end gap-1.5 pt-px">
        <time className={cn("text-[11px] leading-4 tabular-nums", time.due ? "font-semibold text-error-ink" : "text-text-secondary")} data-waiting-time="">{time.text}</time>
        {unread && <span role="img" aria-label="Unread" className="size-[7px] rounded-full bg-primary" />}
      </span>
    </button>
  );
}
