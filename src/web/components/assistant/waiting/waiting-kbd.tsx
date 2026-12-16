import { cn } from "@/lib/utils";

/**
 * A key written as a key cap. Only drawn where there is a keyboard to press it (callers hide it below `md`).
 * `onPrimary`: inside a filled button the cap is an outline in the button's own text colour, on no fill of
 * its own, so it reads exactly as well as the button's label in light and dark (a light or dark cap fill
 * would sit under the label's colour and lose it).
 *
 * A cap beside a button's label is decoration for the eyes: it is `aria-hidden`, so the button's accessible
 * name is exactly its label ("Approve change", not "Approve change A") and the key goes on the button as
 * `aria-keyshortcuts`. Only a cap that is itself the information (the hint line under the list) is `readable`.
 */
export function Kbd({ children, className, onPrimary = false, readable = false }: { children: string; className?: string; onPrimary?: boolean; readable?: boolean }) {
  return (
    <kbd aria-hidden={readable ? undefined : true} className={cn(
      "inline-grid h-[18px] min-w-[18px] place-items-center rounded-[5px] border border-b-2 px-1 font-sans text-[10px] font-semibold leading-none",
      onPrimary ? "border-current/60 bg-transparent text-inherit" : "border-border bg-panel-2 text-text-secondary",
      className,
    )}>{children}</kbd>
  );
}
