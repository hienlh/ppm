/**
 * The quota rows of a Codex account card.
 *
 * Split out so the wiring is testable on its own: the reset clock is the part that keeps
 * getting dropped, because the percentages render fine without it.
 *
 * Which rows appear follows what the account reports, because not every plan has the same
 * windows. A Plus account has a 5-hour quota and a weekly one; a ChatGPT Business account
 * has the weekly quota alone, and drawing an empty "5-Hour" row for it claimed a limit that
 * does not exist.
 *
 * A read that returned nothing at all is a different thing, and still shows both rows with
 * an em dash: a card that silently loses all its height reads as a broken account rather
 * than as missing data.
 */

import { AccountUsageBar } from "./account-bucket-row";
import { codexCreditLines } from "../../../../shared/codex-credit-status";
import { formatResetTime } from "./account-usage-format";
import type { Usage } from "./use-codex-accounts";
import { capOf, type UsageCaps } from "../../../../shared/account-usage-caps";

/** Usage arrives as a 0-1 fraction; the shared bar wants whole percent. */
function toPct(v?: number): number | null { return v != null ? Math.round(v * 100) : null; }

export function CodexUsageRows({ usage, caps }: { usage: Usage; caps?: UsageCaps | null }) {
  // Nothing was read — show the shape of the answer rather than an empty card.
  const unread = usage.session == null && usage.weekly == null;
  const details = codexCreditLines(usage.codexRateLimits);
  return (
    <div className="space-y-2">
      {(unread || usage.session != null) && (
        <AccountUsageBar label="5-Hour Session" pct={toPct(usage.fiveHour)} reset={formatResetTime(usage.session)} resetsAt={usage.session?.resetsAt} cap={capOf(caps, "session")} />
      )}
      {(unread || usage.weekly != null) && (
        <AccountUsageBar label="Weekly" pct={toPct(usage.sevenDay)} reset={formatResetTime(usage.weekly)} resetsAt={usage.weekly?.resetsAt} cap={capOf(caps, "weekly")} />
      )}
      {details.length === 1 && <p className="text-[10px] text-text-secondary tabular-nums">{details[0]}</p>}
      {details.length > 1 && <details className="text-[10px] text-text-secondary tabular-nums">
        <summary className="cursor-pointer">{details[0]}</summary>
        {details.slice(1).map((line,i) => <p key={i}>{line}</p>)}
      </details>}
    </div>
  );
}
