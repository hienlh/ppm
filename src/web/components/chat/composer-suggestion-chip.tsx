/**
 * The next-message suggestion on a phone: one chip in the footer's context row, where a desktop
 * draws ghost text in the box instead (a phone keyboard has no Tab).
 *
 * A tap puts the text in the box; it does not send. A long press opens the adaptive menu's
 * bottom sheet with one item, "Turn off suggestions" — the menu holds the press timer, and
 * disarms it on `touchcancel` as well, so a finger scrolling the row never opens it.
 *
 * Sized as a button with text (28px, 26px on a phone: `TEXT_CONTROL_HEIGHT`), with no invisible
 * `::after` press area (docs/design-guidelines.md, rule 3).
 */
import { useState } from "react";
import { toast } from "sonner";
import { Sparkles } from "@/lib/icons";
import { api } from "@/lib/api-client";
import { cn } from "@/lib/utils";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import {
  ContextMenu, ContextMenuContent, ContextMenuItem, ContextMenuLabel, ContextMenuTrigger,
} from "@/components/ui/adaptive-context-menu";
import { NEXT_MESSAGE_SUGGESTIONS_PATH } from "@/lib/next-message-suggestion";

const SUGGESTION_CHIP =
  `${TEXT_CONTROL_HEIGHT} inline-flex min-w-0 max-w-[16rem] shrink items-center gap-1.5 select-none rounded-full border border-dashed ` +
  "border-border-soft bg-panel-2 px-2.5 text-[11.5px] text-text-2 max-md:px-[5px] " +
  "transition-[background-color,color,border-color,transform] duration-150 motion-safe:active:scale-[0.97] " +
  "can-hover:hover:border-border can-hover:hover:text-text [&_svg]:size-3.5 [&_svg]:shrink-0";

export function ComposerSuggestionChip({ text, onUse, onTurnedOff }: {
  text: string;
  /** Put the suggestion in the composer's box. */
  onUse: () => void;
  /** Suggestions were switched off from the menu: stop showing this one. */
  onTurnedOff: () => void;
}) {
  const [turningOff, setTurningOff] = useState(false);

  const turnOff = async () => {
    if (turningOff) return;
    setTurningOff(true);
    try {
      await api.put(NEXT_MESSAGE_SUGGESTIONS_PATH, { enabled: false });
      onTurnedOff();
      toast.success("Suggestions turned off", { description: "Turn them back on in Settings → AI Provider." });
    } catch (e) {
      toast.error("Could not turn off suggestions", { description: (e as Error).message });
    } finally {
      setTurningOff(false);
    }
  };

  return (
    <ContextMenu>
      <ContextMenuTrigger asChild>
        <button
          type="button"
          data-suggestion-chip=""
          onClick={onUse}
          className={cn(SUGGESTION_CHIP, "footer-fade-in")}
          aria-label={`Use suggestion: ${text}`}
          title={text}
        >
          <Sparkles />
          <span className="min-w-0 truncate">{text}</span>
        </button>
      </ContextMenuTrigger>
      <ContextMenuContent>
        <ContextMenuLabel>Suggested next message</ContextMenuLabel>
        <ContextMenuItem disabled={turningOff} onClick={() => { void turnOff(); }}>
          Turn off suggestions
        </ContextMenuItem>
      </ContextMenuContent>
    </ContextMenu>
  );
}
