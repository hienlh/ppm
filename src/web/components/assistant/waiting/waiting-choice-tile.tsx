import type { ReactNode } from "react";
import { ArrowRight, Check } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { useKeySelection } from "./waiting-key-selection";

/**
 * One answer as a tile: its number (the key that picks it), the choice in bold, what it does under
 * it, and at the end an arrow (pressing it answers) or, when several can be ticked (`multi`), a
 * check box that fills with a tick. Its height is its words': no fixed minimum, which would be a new
 * touch minimum the app does not have. It is not one of the 28px text buttons either.
 */
export function WaitingChoiceTile({ index, label, description, selected, disabled, multi = false, sends = false, onSelect, children }: {
  index: number; label: ReactNode; description?: ReactNode; selected: boolean; disabled?: boolean; multi?: boolean;
  /** Pressing this tile answers at once (a single choice). A digit key then only selects it; Enter sends. A tile that only ticks or picks is pressed by its digit as is. */
  sends?: boolean;
  onSelect: () => void; children?: ReactNode;
}) {
  const keySelection = useKeySelection();
  const keySelected = sends && keySelection?.kind === "choice" && keySelection.index === index;
  return (
    <button
      type="button"
      onClick={onSelect}
      disabled={disabled}
      aria-pressed={selected}
      data-question-option={index}
      data-sends={sends ? "" : undefined}
      data-key-selected={keySelected ? "" : undefined}
      className={cn(
        "group flex w-full items-center gap-2.5 rounded-xl border py-2.5 pl-2.5 pr-3 text-left transition-[background-color,border-color,transform] active:scale-[0.98] disabled:opacity-60",
        // The window's one secondary surface; a picked tile only takes the primary colour on its border.
        selected ? "border-primary bg-panel" : "border-border bg-panel can-hover:hover:border-accent-wash-border",
        // Selected with a key, not sent yet: a solid ring in the primary colour, readable in light and dark.
        keySelected && "border-primary ring-2 ring-primary",
      )}
    >
      <span aria-hidden className={cn("inline-grid h-[18px] min-w-[18px] place-items-center rounded-[5px] border border-b-2 px-1 font-mono text-[10px] font-semibold leading-none", selected ? "border-primary text-primary" : "border-border bg-bg text-text-secondary can-hover:group-hover:border-accent-wash-border can-hover:group-hover:text-primary")}>{index + 1}</span>
      <span className="flex min-w-0 flex-1 flex-col gap-px">
        <span className="break-words text-[13px] font-semibold leading-[18px] text-text">{label}</span>
        {description && <span className="break-words text-[11.5px] leading-4 text-text-secondary @max-[40rem]/win:text-[13px] @max-[40rem]/win:leading-[18px]">{description}</span>}
        {children}
      </span>
      {multi
        ? <span aria-hidden data-tile-check={selected ? "on" : "off"} className={cn("grid size-[18px] shrink-0 place-items-center rounded-[5px] border", selected ? "border-primary bg-primary text-primary-foreground" : "border-border bg-bg")}>{selected && <Check className="size-3" />}</span>
        : <ArrowRight className="size-3.5 shrink-0 text-text-secondary transition-[transform,color] can-hover:group-hover:translate-x-0.5 can-hover:group-hover:text-primary" />}
    </button>
  );
}
