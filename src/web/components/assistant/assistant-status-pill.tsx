/**
 * The status bar's Assistant item: how many cards wait on the user, always in view on a desktop
 * whether the side panel is shown, hidden or closed, and the same toggle as Ctrl+J on a click.
 * Red ink while an urgent card waits.
 */
import { AssistantWaitingCounts } from "./waiting-counts";
import { memo } from "react";
import { Bot } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { useAssistantWaitingTotal, useAssistantWaitingWords } from "@/stores/assistant-waiting-store";
import { useOpenCards } from "@/stores/assistant-open-cards-store";
import { useKeybindingsStore } from "@/stores/keybindings-store";
import { formatShortcut } from "@/lib/commands/format-shortcut";
import { toggleAssistant } from "./open-assistant";

export const AssistantStatusPill = memo(function AssistantStatusPill() {
  const waiting = useAssistantWaitingTotal();
  // "3 to decide · 4 reports" once reports wait too, so a report never reads as a decision.
  const words = useAssistantWaitingWords();
  const urgent = useOpenCards()?.some((c) => c.kind === "urgent" && c.status === "open") ?? false;
  const key = useKeybindingsStore((s) => s.getBinding("open-assistant"));
  const label = `PPM Assistant${words ? ` · ${words}` : ""}${key ? ` (${formatShortcut(key)})` : ""}`;
  return (
    <button
      type="button"
      onClick={() => toggleAssistant()}
      title={label}
      aria-label={label}
      className={cn(
        "flex items-center gap-1 rounded-sm px-1 font-sans transition-colors hover:bg-accent/15 hover:text-text-primary",
        urgent ? "text-error-ink" : waiting ? "text-text-secondary" : "text-text-subtle",
      )}
      data-assistant-status=""
      data-waiting={waiting}
    >
      <Bot className={cn("size-[11px]", !urgent && "text-primary")} />
      <span>Assistant</span><AssistantWaitingCounts />
    </button>
  );
});
