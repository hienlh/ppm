/**
 * The one Assistant entry on a phone: a compact pill (glyph, total, dot; the glyph alone at 0) at
 * the right end of the bottom nav. A tap opens the breakdown as a bottom sheet; the sheet's rows
 * open the Waiting window and its one button opens the Assistant. It replaces the Menu badge and
 * the drawer tile. Desktop's twin is `assistant-status-pill.tsx`.
 */
import { memo, useState } from "react";
import { BottomSheet } from "@/components/ui/mobile-bottom-sheet";
import { useAssistantEntrySummary } from "@/hooks/use-assistant-entry-summary";
import { assistantEntryLabel } from "@/lib/assistant-entry-summary";
import { AssistantEntryBreakdown } from "./assistant-entry-breakdown";
import { AssistantEntryFace, assistantPillClass } from "./assistant-entry-face";
import { openAssistant } from "./open-assistant";
import { openWaitingWindow } from "./waiting/open-waiting-window";

export const AssistantMobilePill = memo(function AssistantMobilePill({ enabled = true }: { enabled?: boolean }) {
  const summary = useAssistantEntrySummary(enabled);
  const [open, setOpen] = useState(false);
  if (!enabled) return null;
  const label = assistantEntryLabel(summary);
  const close = () => setOpen(false);
  return (
    <>
      <button
        type="button"
        onClick={() => setOpen(true)}
        aria-label={label}
        aria-haspopup="dialog"
        className={`${assistantPillClass("phone", summary.level, open)} ml-1 mr-1.5`}
        data-assistant-entry-mobile=""
        data-waiting={summary.total}
        data-level={summary.level}
      >
        <AssistantEntryFace summary={summary} compact />
      </button>
      <BottomSheet open={open} onClose={close}>
        <div className="px-3 pb-2" role="dialog" aria-label="Waiting on you" data-assistant-entry-sheet="">
          <AssistantEntryBreakdown
            summary={summary}
            sheet
            onOpenWaiting={(kind) => { close(); openWaitingWindow(kind ? { kind } : {}); }}
            onOpenAssistant={() => { close(); openAssistant(); }}
          />
        </div>
      </BottomSheet>
    </>
  );
});
