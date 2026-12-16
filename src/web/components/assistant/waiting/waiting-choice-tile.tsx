import type { ReactNode } from "react";
import { ArrowRight } from "@/lib/icons";
import { cn } from "@/lib/utils";

/**
 * One answer as a large tile: its number (the key that picks it), the choice in bold, what it does
 * under it, and an arrow. A tile is as tall as its words need, never under 48px, so it is easy to
 * hit with a thumb; it is not one of the app's text buttons (28px) and does not pretend to be.
 */
export function WaitingChoiceTile({ index, label, description, selected, disabled, onSelect, children }: {
  index: number; label: ReactNode; description?: ReactNode; selected: boolean; disabled?: boolean; onSelect: () => void; children?: ReactNode;
}) {
  return (
    <button
      type="button"
      onClick={onSelect}
      disabled={disabled}
      aria-pressed={selected}
      data-question-option={index}
      className={cn(
        "group flex min-h-12 w-full items-center gap-2.5 rounded-xl border py-2 pl-2.5 pr-3 text-left transition-[background-color,border-color,transform] active:scale-[0.98] disabled:opacity-60 max-md:min-h-[52px]",
        selected ? "border-accent-wash-border bg-accent-wash" : "border-border bg-panel-2 can-hover:hover:border-accent-wash-border can-hover:hover:bg-accent-wash",
      )}
    >
      <span aria-hidden className={cn("inline-grid h-[18px] min-w-[18px] place-items-center rounded-[5px] border border-b-2 px-1 font-mono text-[10px] font-semibold leading-none", selected ? "border-accent-wash-border text-primary" : "border-border bg-panel text-text-secondary can-hover:group-hover:border-accent-wash-border can-hover:group-hover:text-primary")}>{index + 1}</span>
      <span className="flex min-w-0 flex-1 flex-col gap-px">
        <span className="break-words text-[13px] font-semibold leading-[18px] text-text">{label}</span>
        {description && <span className="break-words text-[11.5px] leading-4 text-text-secondary">{description}</span>}
        {children}
      </span>
      <ArrowRight className="size-3.5 shrink-0 text-text-secondary transition-[transform,color] can-hover:group-hover:translate-x-0.5 can-hover:group-hover:text-primary" />
    </button>
  );
}
