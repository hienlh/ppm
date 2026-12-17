/**
 * The label/value rows of an approval card, laid out by the card's OWN width (a container query), never by the window's. A
 * floating panel 1000px wide can hold a card in a 300px slot, and a viewport rule would not know.
 *
 * - Wide enough: two columns. The label column is as wide as its longest label up to 11rem (`fit-content`), and a label that is one
 *   long unbroken word (a setting's path such as `ai.codex.account_pool.limit`) breaks anywhere rather than widening the column;
 *   the value column never takes less than 10rem, so it cannot be squeezed to a character a line.
 * - Narrower: one column, each label above its value, both wrapping normally.
 */
import type { ReactNode } from "react";
import { cn } from "@/lib/utils";

export interface FactListRow {
  key: string;
  label: string;
  value: ReactNode;
  /** Appended to the value's classes (a warning tone). */
  valueClassName?: string;
}

export function ApprovalFactList({ rows, labelClassName = "text-text-secondary", valueClassName = "text-text-primary" }: {
  rows: readonly FactListRow[];
  labelClassName?: string;
  valueClassName?: string;
}) {
  return (
    <div className="@container min-w-0" data-approval-facts="">
      <dl className="grid min-w-0 grid-cols-1 text-xs @[26rem]:grid-cols-[fit-content(11rem)_minmax(10rem,1fr)] @[26rem]:gap-x-3 @[26rem]:gap-y-1">
        {rows.map((r) => (
          <div key={r.key} className="contents">
            <dt className={cn("min-w-0 [overflow-wrap:anywhere]", labelClassName)} data-fact-label="">{r.label}</dt>
            <dd className={cn("mb-1.5 min-w-0 break-words @[26rem]:mb-0", valueClassName, r.valueClassName)} data-fact-value="">{r.value}</dd>
          </div>
        ))}
      </dl>
    </div>
  );
}

