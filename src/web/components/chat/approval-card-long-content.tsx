/**
 * The two parts that keep a long approval card answerable. A card can be many screens tall: a
 * 150-line script schedule, a long SQL change, a long message or task, its description and facts.
 *
 * - `ApprovalActions` holds the answer buttons and sticks them to the bottom of whatever scrolls the
 *   card (the transcript, the bar of waiting cards above the composer, the history overlay, the
 *   Assistant's card slot), so Allow and Deny stay on screen however far the card reaches.
 * - `CappedBlock` gives a long text a height of its own that scrolls inside, plus a button that
 *   lifts the cap so the whole text reads in place. Nothing is cut or hidden: a capped text still
 *   scrolls to its last line, and the full text is one press away.
 *
 * Sticky needs every element between the card and its scroller to be free of `overflow: hidden`
 * (that makes a scroll container of its own, so the row would stick to a box that never scrolls);
 * a wrapper that only rounds the card's corners uses `overflow-clip`.
 */
import { createContext, useContext, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { TEXT_BUTTON } from "@/lib/control-size";
import { cn } from "@/lib/utils";

/**
 * Opaque backgrounds matching each card's translucent tint over the page, so text scrolling under
 * the sticky row does not show through it.
 */
const ACTIONS_TONE = {
  warning: "border-warning/25 bg-[color-mix(in_srgb,var(--color-warning)_10%,var(--color-background))]",
  primary: "border-primary/20 bg-[color-mix(in_srgb,var(--color-primary)_5%,var(--color-background))]",
} as const;

/**
 * False inside a card whose own frame already sticks a row to the same scroller's bottom (an
 * Assistant card answering a question in place): two rows stuck to one edge would cover each other.
 */
export const ApprovalActionsStickyContext = createContext(true);

/**
 * The answer row of an approval card, kept in view at the bottom of the nearest scroller. It
 * reaches out over the card's `p-3` padding so it covers the card's full inner width and its
 * bottom edge; the card's 2px border keeps the outer corners, hence the 6px inner radius.
 */
export function ApprovalActions({ children, tone = "warning", className }: {
  children: ReactNode;
  tone?: keyof typeof ACTIONS_TONE;
  className?: string;
}) {
  const sticky = useContext(ApprovalActionsStickyContext);
  return (
    <div
      data-approval-actions={sticky ? "sticky" : ""}
      className={cn(
        "-mx-3 -mb-3 space-y-2 rounded-b-[6px] border-t px-3 pt-2 pb-3",
        sticky && "sticky bottom-0 z-[1]",
        ACTIONS_TONE[tone],
        className,
      )}
    >
      {children}
    </div>
  );
}

/** "Show all 152 lines" when the text has several lines, else "Show all". */
function showAllLabel(text: string | undefined): string {
  const lines = text ? text.replace(/\n$/, "").split("\n").length : 0;
  return lines > 1 ? `Show all ${lines.toLocaleString("en-US")} lines` : "Show all";
}

/**
 * Dispatched (bubbling) by a block about to grow because the reader asked to read it. The
 * transcript follows its bottom and would answer the growth by jumping to the text's last line;
 * it hears this and stops following instead, so the first line stays in front of the reader.
 */
export const READER_EXPANDS_EVENT = "ppm:reader-expands";

/**
 * A long text with a height of its own: capped and scrolling inside until the reader asks for all
 * of it, then at its full height in the card (the card's own scroller takes over). The button only
 * appears when the text is taller than the cap.
 *
 * `text` is what the block shows, used to re-measure when it changes and to count its lines.
 */
export function CappedBlock({ as = "pre", text, className, capClassName, children }: {
  as?: "pre" | "div";
  text?: string;
  className?: string;
  /** The cap and its inner scrolling, dropped while expanded, e.g. `max-h-80 overflow-y-auto`. */
  capClassName: string;
  children: ReactNode;
}) {
  const ref = useRef<HTMLElement | null>(null);
  const [open, setOpen] = useState(false);
  const [overflows, setOverflows] = useState(false);

  useLayoutEffect(() => {
    const el = ref.current;
    if (!el || open) return;
    const measure = () => setOverflows(el.scrollHeight > el.clientHeight + 1);
    measure();
    // A narrower card wraps more lines into the same cap.
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [open, text]);

  const toggle = () => {
    const el = ref.current;
    if (open) {
      setOpen(false);
      // Collapsing a text many screens tall would leave the reader far below the card's own place.
      requestAnimationFrame(() => ref.current?.scrollIntoView({ block: "nearest" }));
      return;
    }
    el?.dispatchEvent(new CustomEvent(READER_EXPANDS_EVENT, { bubbles: true }));
    setOpen(true);
  };

  const Tag = as;
  return (
    <div className="space-y-1">
      <Tag
        ref={ref as never}
        data-capped-block={open ? "open" : "capped"}
        className={cn(className, !open && capClassName)}
      >
        {children}
      </Tag>
      {(overflows || open) && (
        <button
          type="button"
          aria-expanded={open}
          data-capped-block-toggle=""
          onClick={toggle}
          className={cn(
            TEXT_BUTTON,
            "inline-flex shrink-0 items-center border border-border font-medium text-text-secondary transition-colors can-hover:hover:bg-panel-2",
          )}
        >
          {open ? "Collapse" : showAllLabel(text)}
        </button>
      )}
    </div>
  );
}
