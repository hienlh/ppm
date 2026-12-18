/**
 * The breakdown behind the one Assistant entry (`assistant-status-pill.tsx` on a desktop,
 * `assistant-mobile-pill.tsx` on a phone): a popover above the status bar, a bottom sheet on a
 * phone. The header and every row are links into the Waiting window (unfiltered, or on that
 * filter); the two buttons open the Assistant and the Waiting window. Nothing here clears or answers anything: a decision
 * stays until it is answered, and "Dismiss all reports" lives inside the Unread reports list only.
 */
import type { ReactNode } from "react";
import { Bot, BellRing, ChevronRight, FileText, MessageSquare } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import { TEXT_BUTTON } from "@/lib/control-size";
import type { AssistantEntrySummary } from "@/lib/assistant-entry-summary";
import type { WaitingKind } from "./waiting/window-model";

interface RowDef {
  kind: Extract<WaitingKind, "decisions" | "replies" | "reports">;
  label: string;
  icon: typeof BellRing;
  count: (s: AssistantEntrySummary) => number;
}

/** The labels are the Waiting window's own filter names (`WAITING_FILTERS`). */
const ROWS: readonly RowDef[] = [
  { kind: "decisions", label: "Needs decision", icon: BellRing, count: (s) => s.decisions },
  { kind: "replies", label: "Waiting for result", icon: MessageSquare, count: (s) => s.replies },
  { kind: "reports", label: "Unread reports", icon: FileText, count: (s) => s.reports },
];

export interface AssistantEntryBreakdownProps {
  summary: AssistantEntrySummary;
  /** The phone's bottom sheet: taller rows and 13px text. */
  sheet?: boolean;
  /** Open the Waiting window, unfiltered (`null`) or on a filter. */
  onOpenWaiting: (kind: WaitingKind | null) => void;
  onOpenAssistant: () => void;
}

export function AssistantEntryBreakdown({ summary, sheet = false, onOpenWaiting, onOpenAssistant }: AssistantEntryBreakdownProps) {
  const rowHeight = sheet ? "h-9" : "h-[30px]";
  return (
    <div className={cn("flex flex-col", sheet ? "text-[13px]" : "text-[12.5px]")} data-assistant-entry-breakdown={sheet ? "sheet" : "popover"}>
      <button
        type="button"
        onClick={() => onOpenWaiting(null)}
        className={cn("flex w-full items-center gap-[7px] rounded-lg px-1.5 text-left hover:bg-text/10", rowHeight)}
        data-assistant-entry-header=""
      >
        <BellRing className="size-[15px] shrink-0 text-primary" aria-hidden />
        <b className="font-semibold text-text">Waiting on you</b>
        <span className="flex-1" />
        <span className="tabular-nums text-[11.5px] text-text-subtle" data-assistant-entry-open-total={summary.total}>
          {summary.total ? `${summary.total} open` : "All clear"}
        </span>
        <ChevronRight className="size-3 shrink-0 text-text-subtle" aria-hidden />
      </button>
      {summary.unseen && (
        <p className="flex items-center gap-1.5 px-2 pb-0.5 pt-0.5 text-[11.5px] text-text-secondary" data-assistant-entry-new="">
          <i aria-hidden className="size-1.5 shrink-0 rounded-full bg-primary" />New since you last looked
        </p>
      )}
      {ROWS.map((row) => (
        <EntryRow key={row.kind} row={row} summary={summary} height={rowHeight} onOpen={() => onOpenWaiting(row.kind)} />
      ))}
      <p className="mt-1 border-t border-border-soft px-2 pb-0.5 pt-1.5 text-[11px] leading-snug text-text-subtle">
        Each row opens Waiting on you on that filter. A decision stays until you answer it.
      </p>
      {/* Stacked in the 268px popover, side by side in the phone's sheet: neither label is cut. */}
      <div className={cn("flex gap-1.5 px-0.5 pb-0.5 pt-1.5", sheet ? "flex-row" : "flex-col")}>
        <Button type="button" onClick={onOpenAssistant} className={cn(TEXT_BUTTON, sheet ? "flex-1" : "w-full")} data-assistant-entry-open-assistant="">
          <Bot className="size-3.5" aria-hidden />Open PPM Assistant
        </Button>
        <Button type="button" variant="outline" onClick={() => onOpenWaiting(null)} className={cn(TEXT_BUTTON, sheet ? "flex-1" : "w-full")} data-assistant-entry-open-waiting="">
          <BellRing className="size-3.5" aria-hidden />Open Waiting on you
        </Button>
      </div>
    </div>
  );
}

function EntryRow({ row, summary, height, onOpen }: { row: RowDef; summary: AssistantEntrySummary; height: string; onOpen: () => void }): ReactNode {
  const n = row.count(summary);
  const Icon = row.icon;
  return (
    <button
      type="button"
      onClick={onOpen}
      className={cn("flex w-full items-center gap-2 rounded-lg pl-2 pr-1.5 text-left text-text-secondary hover:bg-text/10", height, n === 0 && "opacity-60")}
      data-assistant-entry-row={row.kind}
      data-count={n}
    >
      <Icon className="size-3.5 shrink-0 text-text-subtle" aria-hidden />
      <span className="flex min-w-0 flex-1 items-center gap-1.5 whitespace-nowrap text-text">
        {row.label}
        {row.kind === "decisions" && summary.urgent > 0 && (
          <em className="rounded-full bg-error/15 px-1.5 py-0.5 text-[10.5px] font-semibold not-italic text-error-ink" data-assistant-entry-urgent={summary.urgent}>
            {summary.urgent} urgent
          </em>
        )}
      </span>
      <span className="min-w-[3ch] text-right font-semibold tabular-nums text-text">{n}</span>
      {/* Decisions get a filled amber dot; the rest an outline, so only a decision reads as "asks you". */}
      <i
        aria-hidden
        className={cn(
          "size-[7px] shrink-0 rounded-full",
          n === 0 && "invisible",
          row.kind === "decisions" ? "bg-warning" : "border-[1.5px] border-text-subtle",
        )}
      />
      <ChevronRight className="-ml-0.5 size-3 shrink-0 text-text-subtle" aria-hidden />
    </button>
  );
}
