import { forwardRef, type ReactNode } from "react";
import { cn } from "@/lib/utils";
import { TEXT_BUTTON } from "@/lib/control-size";
import { Kbd } from "./waiting-kbd";

/**
 * The Send button that appears under the answers once one is selected (by a press or a number key): the only thing besides
 * Enter that sends it. It takes the focus when a press selects, so Enter on the keyboard sends as well.
 */
export const SendSelectedButton = forwardRef<HTMLButtonElement, { label: ReactNode; busy: boolean; onSend: () => void }>(function SendSelectedButton({ label, busy, onSend }, ref) {
  return (
    <div className="flex">
      <button ref={ref} type="button" disabled={busy} onClick={onSend} data-waiting-act="send-selected" aria-keyshortcuts="Enter"
        className={cn(TEXT_BUTTON, "inline-flex max-w-full items-center bg-primary font-medium text-primary-foreground shadow-sm disabled:opacity-50")}>
        <span className="min-w-0 truncate">Send “{label}”</span>
        <Kbd onPrimary className="@max-[40rem]/win:hidden">↵</Kbd>
      </button>
    </div>
  );
});
