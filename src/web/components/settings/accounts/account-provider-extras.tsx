/**
 * The lines only one provider has, drawn in an opened account row (and its phone sheet), kept as
 * the old account cards worded them:
 * - Claude: what a Fable reset gives back, the 1-year-token note, usage reads being rate-limited
 *   (and "Refresh can try once now"), and a token that is temporary or lapsed-but-renewable.
 * - Codex: its credit lines (included usage paused, credits left, spend limits) and why a credit
 *   hold holds the account.
 */
import type { AccountInfo, AccountUsageEntry } from "@/lib/api-settings";
import { codexCreditLines, type CodexCreditHold } from "../../../../shared/codex-credit-status";
import { AccountHint } from "./account-hint";
import { ClaudeFableUsageLine } from "./claude-fable-usage-line";
import { tokenStatus } from "./account-usage-format";
import type { Usage } from "./use-codex-accounts";

/** `usage.source` of a reading taken from a message's rate-limit headers (`claude_usage.rs`). */
const HEADERS_SOURCE = "rateLimitHeaders";

function cooldownText(info: AccountInfo): string {
  const why = info.usageCooldownSource === "usage_endpoint"
    ? "Usage reads are rate-limited; this does not mean chat quota is exhausted."
    : info.usageCooldownSource === "message_probe"
      ? "The usage check sent a message and was rate-limited; this may be the account’s real usage limit."
      : "Usage refresh is temporarily rate-limited; quota availability is unknown.";
  const next = info.usageEarlyRetryAvailable ? "Reset time passed: Refresh can try once now." : `Retry in ${Math.ceil((info.usageCooldownSeconds ?? 0) / 60)} min.`;
  return `${why} ${next}`;
}

export function ClaudeAccountExtras({ entry, info }: { entry?: AccountUsageEntry; info?: AccountInfo }) {
  const ts = tokenStatus(info);
  // Only the two token states nothing else on the row announces (see `account-card.tsx`).
  const showToken = !!info && !info.reauthRequired && (ts.label === "temp" || (ts.label === "expired" && info.hasRefreshToken));
  return (
    <div className="space-y-1.5 text-[11px] leading-snug">
      {entry && <ClaudeFableUsageLine usage={entry.usage} />}
      {entry?.usage.source === HEADERS_SOURCE && (
        <AccountHint className="block text-text-subtle" hint="This token (a 1-year `claude setup-token` token) may not read Anthropic's usage endpoint, so PPM reads the 5-hour and weekly figures from the headers of a one-token Haiku message instead. That spends a tiny part of the account at each read (every 5 minutes, and when you refresh). Fable, per-model limits and free limit resets cannot be read this way.">
          <span data-testid="usage-from-headers">1-year token: only 5-hour and weekly usage can be read. No Fable figure.</span>
        </AccountHint>
      )}
      {!!info?.usageCooldownSeconds && <p className="text-warning" data-testid="usage-cooldown">{cooldownText(info)}</p>}
      {showToken && <AccountHint className={ts.color} hint={ts.tip}><span data-testid="token-status">Token: {ts.label}</span></AccountHint>}
    </div>
  );
}

/** A credit hold that still holds: not cleared, and not past its end (no end = until cleared). */
export function activeCreditHold(hold: CodexCreditHold | undefined, now = Date.now()): CodexCreditHold | undefined {
  return hold && !hold.clearedAt && (hold.until == null || hold.until * 1000 > now) ? hold : undefined;
}

export function CodexAccountExtras({ usage, creditHold }: { usage?: Usage; creditHold?: CodexCreditHold }) {
  const lines = codexCreditLines(usage?.codexRateLimits);
  const hold = activeCreditHold(creditHold);
  if (!lines.length && !hold) return null;
  return (
    <div className="space-y-1 text-[11px] leading-snug tabular-nums text-text-secondary">
      {hold && (
        <p className="text-error" data-testid="codex-credit-hold">
          On hold: {hold.reason.toLowerCase().includes("workspace") ? "workspace credits used up" : "usage limit reached"}
          {hold.until ? ` · until ${new Date(hold.until * 1000).toLocaleString(undefined, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" })}` : " · until cleared"}
        </p>
      )}
      {lines.map((line, i) => <p key={i} data-testid="codex-credit-line">{line}</p>)}
    </div>
  );
}
