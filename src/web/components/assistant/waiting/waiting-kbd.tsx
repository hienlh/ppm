import { cn } from "@/lib/utils";

/**
 * A key written as a key cap. Only drawn where there is a keyboard to press it (callers hide it below `md`).
 * `onPrimary`: inside a filled button the cap is an outline in the button's own text colour, on no fill of
 * its own, so it reads exactly as well as the button's label in light and dark (a light or dark cap fill
 * would sit under the label's colour and lose it).
 */
export function Kbd({ children, className, onPrimary = false }: { children: string; className?: string; onPrimary?: boolean }) {
  return (
    <kbd className={cn(
      "inline-grid h-[18px] min-w-[18px] place-items-center rounded-[5px] border border-b-2 px-1 font-sans text-[10px] font-semibold leading-none",
      onPrimary ? "border-current/60 bg-transparent text-inherit" : "border-border bg-panel-2 text-text-secondary",
      className,
    )}>{children}</kbd>
  );
}
