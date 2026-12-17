import { forwardRef, type ReactNode } from "react";
import { cn } from "@/lib/utils";
import { TEXT_BUTTON } from "@/lib/control-size";
import { Kbd } from "./waiting-kbd";

/**
 * The Send button that appears under the answers once one is selected (by a press or a number key): the only thing besides
 * Enter that sends it. It takes the focus when a press selects, so Enter on the keyboard sends as well.
 */
export const SendSelectedButton = forwardRef<HTMLButtonElement, { label: ReactNode; busy: boolean; onSend: () => void; ticked?: { count: number; ready: boolean } }>(function SendSelectedButton({ label, busy, onSend, ticked }, ref) {
  return (
    <div className="flex">
      <button ref={ref} type="button" disabled={busy || (ticked !== undefined && !ticked.ready)} onClick={onSend}
        // A multi-select's button is the window's "send the answers" one (Enter and Ctrl+Enter find it by this name).
        data-waiting-act={ticked ? "send-answers" : "send-selected"} data-ticked-count={ticked?.count} aria-keyshortcuts="Enter"
        className={cn(TEXT_BUTTON, "inline-flex max-w-full items-center bg-primary font-medium text-primary-foreground shadow-sm disabled:opacity-50")}>
        <span className="min-w-0 truncate">{ticked ? `Send (${ticked.count})` : <>Send “{label}”</>}</span>
        <Kbd onPrimary className="@max-[40rem]/win:hidden">↵</Kbd>
      </button>
    </div>
  );
});
