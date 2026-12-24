/**
 * Usage caps on an account card: the chip saying the router holds the account back, the line
 * under the bars saying why and until when, and (in Settings) the row naming the caps with its
 * Edit button. Shared by the Claude and Codex cards so the two say it the same way.
 *
 * Everything shown comes from the server's `capState`: the card never works out a cap itself,
 * so it cannot disagree with the account the next turn actually gets.
 */

import { Gauge } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import {
  capChipText, capHeldBackText, capSummary, capTodayText, capUncheckedLines, type CapState, type CapWindow, type UsageCaps,
} from "../../../../shared/account-usage-caps";
import { AccountHint } from "./account-hint";

/**
 * "Cap reached · 95%" beside the name while the account is held back, or "Cap not checked" when a
 * cap has no usage figure to be checked against (the account keeps serving).
 */
export function CapReachedChip({ state }: { state?: CapState | null }) {
  const block = state?.blocked ?? state?.fableBlocked ?? null;
  const unchecked = capUncheckedLines(state);
  if (!block && unchecked.length > 0) {
    return (
      <AccountHint
        className="shrink-0 rounded-full border border-warning/40 bg-warning/10 px-1.5 py-px text-[10px] font-medium text-warning"
        hint={unchecked.join(" ")}
      >
        <span data-testid="cap-unchecked-chip">Cap not checked</span>
      </AccountHint>
    );
  }
  if (!block) return null;
  const fableOnly = !state?.blocked;
  return (
    <AccountHint
      className="shrink-0 rounded-full border border-error/40 bg-error/10 px-1.5 py-px text-[10px] font-medium text-error"
      hint={block.message}
    >
      <span data-testid="cap-reached-chip">{fableOnly ? `Fable ${capChipText(block)}` : capChipText(block)}</span>
    </AccountHint>
  );
}

/**
 * Under the bars: why the account is held back (when it is), then the caps and Edit. `onEdit`
 * absent (the chat's account view) leaves only the held-back line.
 */
export function AccountUsageCapsRow({ caps, state, windows, onEdit }: {
  caps?: UsageCaps | null;
  state?: CapState | null;
  /** The windows this account has, in display order. */
  windows: CapWindow[];
  onEdit?: () => void;
}) {
  const block = state?.blocked ?? state?.fableBlocked ?? null;
  const unchecked = capUncheckedLines(state);
  const summary = capSummary(caps, windows);
  const todayText = capTodayText(state);
  if (!block && unchecked.length === 0 && !onEdit) return null;
  return (
    <div className="space-y-1" data-testid="account-usage-caps">
      {block && (
        <p className="text-xs leading-snug text-error" data-testid="cap-held-back">
          {capHeldBackText(block, !state?.blocked)}
        </p>
      )}
      {unchecked.map((line) => (
        <p key={line} className="text-xs leading-snug text-warning" data-testid="cap-unchecked">
          {line}
        </p>
      ))}
      {todayText && (
        <p className="text-xs text-text-secondary" data-testid="cap-daily-used">{todayText}</p>
      )}
      {onEdit && (
        <div className="flex min-w-0 items-center gap-2">
          <Gauge className="size-3.5 shrink-0 text-text-subtle" aria-hidden />
          <span className={`min-w-0 flex-1 truncate text-xs ${summary ? "text-text-secondary" : "text-text-subtle"}`}>
            {summary ? <>Usage caps <span className="tabular-nums">{summary}</span></> : "No usage caps"}
          </span>
          <Button type="button" variant="outline" className={`${TEXT_BUTTON} shrink-0 cursor-pointer`} onClick={onEdit}>
            {summary ? "Edit" : "Set caps"}
          </Button>
        </div>
      )}
    </div>
  );
}
