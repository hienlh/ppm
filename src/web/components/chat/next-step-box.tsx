/**
 * The next-step box (ppm/155): under the last answer, the AI's short recap, the one question it leaves the person, and
 * one to three reply buttons, the first being its recommendation. A button sends its label as the person's message;
 * Ctrl+Enter (⌘+Enter on a Mac) presses the first one while the composer is empty, which its hint says on a desktop.
 * Typing anything else still works: the next message, whatever it is, makes the server withdraw the box.
 *
 * Chips are sized as buttons with text (`TEXT_CONTROL_HEIGHT`); the row wraps on a phone.
 */
import { Sparkles } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { isMac } from "@/lib/commands/format-shortcut";
import type { NextStepBox as Box } from "@/lib/next-step";

const CHIP =
  `${TEXT_CONTROL_HEIGHT} inline-flex min-w-0 max-w-full shrink-0 items-center gap-1.5 select-none rounded-full border px-3 ` +
  "text-[12px] font-medium transition-[background-color,color,border-color,transform] duration-150 motion-safe:active:scale-[0.97] " +
  "disabled:opacity-50 max-md:px-2.5 [&_svg]:size-3.5 [&_svg]:shrink-0";
const PRIMARY = "border-primary bg-primary text-primary-foreground can-hover:hover:bg-primary/90";
const SECONDARY = "border-border bg-background text-text-primary can-hover:hover:bg-surface";

export function NextStepBox({ box, onReply, disabled }: {
  /** Null hides the box; the chat passes it only while idle. */
  box: Box | null;
  /** Send the label as the person's message. */
  onReply: (label: string) => void;
  disabled?: boolean;
}) {
  if (!box) return null;
  const shortcut = isMac ? "⌘" : "Ctrl";
  return (
    <section
      aria-label="Next step"
      data-testid="next-step-box"
      data-next-step-source={box.source}
      className="mx-2 mb-1.5 shrink-0 rounded-lg border border-border bg-panel-2 px-3 py-2.5 md:mx-3 footer-fade-in"
    >
      {box.recap && <p className="mb-1.5 line-clamp-3 text-[12.5px] leading-snug text-text-secondary max-md:line-clamp-4">{box.recap}</p>}
      <p className="flex items-start gap-1.5 text-[13px] font-medium leading-snug text-text-primary">
        <Sparkles className="mt-[2px] size-3.5 shrink-0 text-primary" />
        <span className="min-w-0 break-words">{box.ask}</span>
      </p>
      <div role="group" aria-label="Suggested replies" className="mt-2 flex flex-wrap gap-1.5">
        {box.replies.map((label, i) => (
          <button
            key={label}
            type="button"
            disabled={disabled}
            data-next-step-reply={i}
            className={cn(CHIP, i === 0 ? PRIMARY : SECONDARY)}
            onClick={() => onReply(label)}
            {...(i === 0 && { "aria-keyshortcuts": isMac ? "Meta+Enter" : "Control+Enter" })}
          >
            <span className="truncate">{label}</span>
            {i === 0 && (
              <kbd data-next-step-hint="" className="font-sans text-[10.5px] font-normal opacity-75 max-md:hidden">
                {shortcut}↩
              </kbd>
            )}
          </button>
        ))}
      </div>
    </section>
  );
}
