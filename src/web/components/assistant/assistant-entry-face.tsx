/**
 * What the one Assistant entry looks like. On a desktop it is the status bar's chip: glyph, name,
 * total and dot as siblings in ONE flex row, so nothing can sit on top of anything. On a phone it is
 * a narrow cell of the bottom nav, 36px wide like a drawer tile: the glyph with the total and the
 * dot stacked under it, so it takes a fixed 37px from the current-tab button at 0, 3 or 120 items.
 * The total is capped at "99+", the content never wraps and has no fixed width of its own. At 0 it
 * is just "Assistant" on a desktop and the glyph alone on a phone.
 */
import { cn } from "@/lib/utils";
import { assistantTotalText, type AssistantDotLevel, type AssistantEntrySummary } from "@/lib/assistant-entry-summary";
import { AssistantBotIcon } from "./assistant-bot-icon";

/** The border carries the level too, so the chip still reads where a dot is easy to miss. */
const LEVEL_BORDER: Record<AssistantDotLevel, string> = {
  red: "border-[color-mix(in_srgb,var(--error)_45%,var(--border))]",
  amber: "border-[color-mix(in_srgb,var(--warning)_45%,var(--border))]",
  none: "border-border",
};

/** The desktop chip's own box: 22px, like every chip in the status bar. */
export function assistantPillClass(level: AssistantDotLevel, on: boolean): string {
  return cn(
    "inline-flex h-[22px] shrink-0 items-center gap-1.5 whitespace-nowrap rounded-md border pl-[5px] pr-2 font-sans text-[11.5px] font-medium leading-none text-text transition-colors",
    LEVEL_BORDER[level],
    on ? "bg-accent-wash" : "bg-panel-2 hover:bg-text/10",
  );
}

/** The phone's nav cell: as tall as the nav (48px), 36px wide, a divider on its left like the cluster's. */
export function assistantCellClass(on: boolean): string {
  return cn(
    "flex h-12 w-9 shrink-0 flex-col items-center justify-center gap-[3px] self-stretch border-l border-border font-sans text-text transition-colors",
    on ? "bg-accent-wash" : "active:bg-text/10",
  );
}

export function AssistantEntryFace({ summary, compact = false }: { summary: AssistantEntrySummary; compact?: boolean }) {
  const { total, level } = summary;
  const dot = level !== "none" && (
    <i aria-hidden data-assistant-entry-dot={level} className={cn("size-[7px] shrink-0 rounded-full", level === "red" ? "bg-error" : "bg-warning")} />
  );
  if (compact) {
    return (
      <>
        <AssistantBotIcon className="size-4 shrink-0 text-primary" />
        {total > 0 && (
          <span className="flex items-center gap-[3px] whitespace-nowrap text-[10px] font-semibold leading-none tabular-nums" data-assistant-entry-stack="">
            <span data-assistant-entry-total={total}>{assistantTotalText(total)}</span>
            {dot}
          </span>
        )}
      </>
    );
  }
  return (
    <>
      <AssistantBotIcon className="size-3.5 shrink-0 text-primary" />
      <span>Assistant</span>
      {total > 0 && (
        <>
          <span aria-hidden className="text-text-subtle">&middot;</span>
          <span className="font-semibold tabular-nums" data-assistant-entry-total={total}>{assistantTotalText(total)}</span>
          {dot}
        </>
      )}
    </>
  );
}
