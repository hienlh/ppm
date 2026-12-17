/**
 * What the one Assistant entry looks like, shared by the desktop status-bar pill and the phone's
 * bottom-nav pill: glyph, name, total and dot as siblings in ONE flex row, so nothing can sit on
 * top of anything. The total is capped at "99+", the row never wraps and has no fixed width.
 * At 0 it is just "Assistant" (the glyph alone on a phone).
 */
import { cn } from "@/lib/utils";
import { assistantTotalText, type AssistantDotLevel, type AssistantEntrySummary } from "@/lib/assistant-entry-summary";
import { AssistantBotIcon } from "./assistant-bot-icon";

/** The pill's own box. `desktop` is the 22px status-bar chip; `phone` the 26px nav pill. */
export function assistantPillClass(size: "desktop" | "phone", level: AssistantDotLevel, on: boolean): string {
  return cn(
    "inline-flex shrink-0 items-center whitespace-nowrap border font-sans font-medium leading-none text-text transition-colors",
    size === "desktop"
      ? "h-[22px] gap-1.5 rounded-md pl-[5px] pr-2 text-[11.5px]"
      : "h-[26px] gap-[5px] rounded-full pl-[7px] pr-[9px] text-[11px]",
    // The border carries the level too, so the pill still reads where a dot is easy to miss.
    level === "red" ? "border-[color-mix(in_srgb,var(--error)_45%,var(--border))]"
      : level === "amber" ? "border-[color-mix(in_srgb,var(--warning)_45%,var(--border))]" : "border-border",
    on ? "bg-accent-wash" : "bg-panel-2 hover:bg-text/10",
  );
}

export function AssistantEntryFace({ summary, compact = false }: { summary: AssistantEntrySummary; compact?: boolean }) {
  const { total, level } = summary;
  return (
    <>
      <AssistantBotIcon className={cn("shrink-0 text-primary", compact ? "size-4" : "size-3.5")} />
      {!compact && <span>Assistant</span>}
      {total > 0 && (
        <>
          {!compact && <span aria-hidden className="text-text-subtle">&middot;</span>}
          <span className="font-semibold tabular-nums" data-assistant-entry-total={total}>{assistantTotalText(total)}</span>
          {level !== "none" && (
            <i aria-hidden data-assistant-entry-dot={level} className={cn("size-[7px] shrink-0 rounded-full", level === "red" ? "bg-error" : "bg-warning")} />
          )}
        </>
      )}
    </>
  );
}
