/**
 * The one Assistant entry on a desktop: the status bar's "Assistant · 7 ●" chip (22px, like every
 * chip in that bar). A click is the same toggle as Ctrl+J, whether the side panel is shown, hidden
 * or closed; hovering it (or focusing it) shows the breakdown above it, whose header and rows open
 * the Waiting window and whose one button opens the Assistant. On a phone the same entry is
 * `assistant-mobile-pill.tsx`; the rail, the hidden side panel and the drawer have none of their own.
 */
import { memo, useState } from "react";
import { HoverCard } from "radix-ui";
import { cn } from "@/lib/utils";
import { useAssistantEntrySummary } from "@/hooks/use-assistant-entry-summary";
import { useKeybindingsStore } from "@/stores/keybindings-store";
import { formatShortcut } from "@/lib/commands/format-shortcut";
import { assistantEntryLabel } from "@/lib/assistant-entry-summary";
import { usePortalContainer } from "@/components/ui/portal-container-context";
import { AssistantEntryBreakdown } from "./assistant-entry-breakdown";
import { AssistantEntryFace, assistantPillClass } from "./assistant-entry-face";
import { useAssistantWindowShown } from "./use-assistant-window-shown";
import { openAssistant, toggleAssistant } from "./open-assistant";
import { openWaitingWindow } from "./waiting/open-waiting-window";

export const AssistantStatusPill = memo(function AssistantStatusPill() {
  const summary = useAssistantEntrySummary();
  const shown = useAssistantWindowShown();
  const [open, setOpen] = useState(false);
  const container = usePortalContainer();
  const key = useKeybindingsStore((s) => s.getBinding("open-assistant"));
  const label = assistantEntryLabel(summary, key ? formatShortcut(key) : null);
  return (
    <HoverCard.Root open={open} onOpenChange={setOpen} openDelay={150} closeDelay={120}>
      <HoverCard.Trigger asChild>
        <button
          type="button"
          onClick={() => { setOpen(false); toggleAssistant(); }}
          aria-label={label}
          className={cn(assistantPillClass("desktop", summary.level, shown || open), "cursor-pointer")}
          data-assistant-status=""
          data-waiting={summary.total}
          data-level={summary.level}
        >
          <AssistantEntryFace summary={summary} />
        </button>
      </HoverCard.Trigger>
      <HoverCard.Portal container={container}>
        <HoverCard.Content
          side="top"
          align="end"
          sideOffset={8}
          collisionPadding={8}
          className="popover-solid z-[60] w-[268px] rounded-xl border border-border p-1.5 font-sans text-text shadow-[var(--shadow-float)] animate-in fade-in-0 data-[side=top]:slide-in-from-bottom-1"
          data-assistant-entry-popover=""
        >
          <AssistantEntryBreakdown
            summary={summary}
            onOpenWaiting={(kind) => { setOpen(false); openWaitingWindow(kind ? { kind } : {}); }}
            onOpenAssistant={() => { setOpen(false); openAssistant(); }}
          />
        </HoverCard.Content>
      </HoverCard.Portal>
    </HoverCard.Root>
  );
});
