import { cn } from "@/lib/utils";

/** One line a rules change adds or removes. */
export type Change = { op: "add" | "remove"; line: string };

/**
 * One line of a change, as a review shows it: a tinted row with the mark in its own coloured gutter
 * and the rule's text in the ordinary colour, so a rule that starts with "- " never reads as removed.
 */
export function ChangeLine({ change }: { change: Change }) {
  const removed = change.op === "remove";
  return (
    <span className={cn("flex gap-2 px-3", removed ? "bg-error/10" : "bg-success/10")} data-diff-op={change.op}>
      <span aria-hidden className={cn("w-3 shrink-0 select-none text-center font-semibold", removed ? "text-error" : "text-success")}>{removed ? "−" : "+"}</span>
      <span className="sr-only">{removed ? "Removed: " : "Added: "}</span>
      <span className={cn("min-w-0 text-text-primary", removed && "line-through decoration-error/60")}>{change.line}</span>
    </span>
  );
}
