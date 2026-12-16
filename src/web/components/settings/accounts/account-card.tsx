/**
 * One account: name, badges, per-account controls, its rate-limit buckets, and a footer of
 * token facts.
 *
 * Three layouts, because the two callers want opposite things. Settings manages accounts one
 * at a time, so `list` gives each card the full width. The chat panel is for comparing them
 * at a glance, so `strip` makes fixed-width cards that scroll sideways and `grid` fills a
 * cell of the fullscreen view — stacked vertically, comparing two accounts meant scrolling
 * past the one above.
 *
 * An expired account (past `expiresAt` AND no refresh token) is dimmed and loses every
 * control except delete — toggling or exporting a token the server can no longer renew only
 * produces confusing failures.
 *
 * The footer states what the user can act on and nothing else. It deliberately no longer
 * counts down the access token: that number renews itself every few hours, no one can do
 * anything about it, and it is what made two revoked accounts look healthy for six days
 * while every turn on them failed. The sign-in deadline replaced it.
 */

import { CircleHelp, Download, Eye, KeyRound, Pencil, RefreshCw, Trash2 } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { Switch } from "@/components/ui/switch";
import type { AccountInfo, AccountUsageEntry, OAuthProfileData } from "../../../lib/api-settings";
import { AccountBucketRow } from "./account-bucket-row";
import { AccountHint } from "./account-hint";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { AccountCardShell } from "./accounts-pane-header";
import { formatExpiry, formatLastUpdated, tokenStatus } from "./account-usage-format";
import type { DailyGuardState } from "../../../../shared/codex-daily-guard.ts";
import type { ReactNode } from "react";
import type { ResetCredits } from "../../../../types/chat";
import { ResetCreditsChip, ScopedBucketRows } from "./account-usage-extras";
import { AccountUsageCapsRow, CapReachedChip } from "./account-usage-caps";
import { capOf, claudeCapWindows, type CapState, type CapWindow, type UsageCaps } from "../../../../shared/account-usage-caps";

export interface AccountCardProps {
  entry: AccountUsageEntry;
  isActive: boolean;
  accountInfo?: AccountInfo;
  onToggle?: (id: string, status: string) => void;
  toggling?: boolean;
  onDelete?: (id: string, display: string) => void;
  /** Give the account a name of its own. Only Settings passes it. */
  onRename?: (id: string, current: string) => void;
  onExport?: (id: string) => void;
  onViewProfile?: (profile: OAuthProfileData, accountId: string) => void;
  /** Brief highlight when this account's usage numbers just changed. */
  flash?: boolean;
  /**
   * Move the current chat session onto this account. Omitted in Settings, where a card
   * manages an account rather than routing a conversation to it — leaving it out is what
   * keeps that screen behaving exactly as before.
   */
  onSelect?: (id: string) => void;
  /** Why this account cannot be selected. Present means the choice is refused, and says so. */
  unselectableReason?: string | null;
  /** A selection is in flight for this card. */
  selecting?: boolean;
  /** `list` fills the width, `strip` is a fixed-width card in a sideways scroller, `grid`
   *  fills a cell of the fullscreen grid, `wrap` fills a cell of Settings' wrapping row. */
  layout?: "list" | "strip" | "grid" | "wrap";
  /** The subscription tier this account is on, when the provider reports one. Codex names
   *  a plan ("plus", "team") and that decides which quota windows the account even has, so
   *  it belongs on the card; Claude reports none and the badge simply does not appear. */
  planLabel?: string | null;
  /** Optional pacing control for Codex accounts that expose only a weekly quota. */
  dailyGuard?: { enabled: boolean; state: DailyGuardState };
  onDailyGuardToggle?: () => void;
  dailyGuardToggling?: boolean;
  /**
   * The server has seen this account refused for a revoked or expired login, explained in
   * the provider's own terms. For accounts with no `accountInfo` to carry `reauthRequired`
   * (Codex): its usage bars still show the last reading, so without this the card looked
   * healthy while every turn on it failed.
   */
  reauthHint?: string;
  /** Start signing this account in again. Makes the "Sign in again"/"Expired" chip a button. */
  onReauth?: (id: string) => void;
  onRefreshUsage?: () => void;
  refreshingUsage?: boolean;
  /** Codex's free rate-limit resets for this account, shown in the footer. */
  resetCredits?: ResetCredits;
  /** The account's free resets, a section of their own at the bottom of the card. */
  resetCreditAction?: ReactNode;
  /** Shown right under the usage bars (Claude: what a Fable reset gives back, under the Fable bar). */
  afterBuckets?: ReactNode;
  /** Who the usage is read from, named in the last-read hint. */
  usageSourceName?: string;
  /** Set when the last reading is too old to trust, explaining why; the last-read time then
   *  shows as a warning. Without it an old reading looks exactly like a fresh one. */
  staleUsageHint?: string | null;
  /** The usage rows, when the provider lays its quota out its own way (Antigravity). */
  bucketRows?: ReactNode;
  /** The account's usage caps: drawn as ticks on the bars and named under them. */
  usageCaps?: UsageCaps | null;
  /** What the server says holds the account back now; shows the "Cap reached" chip. */
  capState?: CapState | null;
  /** Edit the caps. Only Settings passes it. */
  onEditCaps?: () => void;
}

/** `usage.source` of a reading taken from a message's rate-limit headers (`claude_usage.rs`). */
const HEADERS_SOURCE = "rateLimitHeaders";

// Fixed widths so a row scrolls instead of squeezing. Two of them: a read-only card holds a
// name and its bars, but a card that also carries view/export/toggle/delete needs room for
// five controls beside the name, and at the read-only width that header wraps.
const STRIP_WIDTH = { readOnly: "min-w-[220px]", withActions: "min-w-[330px]" } as const;

export function AccountCard({
  entry, isActive, accountInfo, onToggle, toggling, onDelete, onRename, onExport, onViewProfile, flash,
  onSelect, unselectableReason, selecting, planLabel, dailyGuard, onDailyGuardToggle, dailyGuardToggling,
  reauthHint, onReauth, onRefreshUsage, refreshingUsage, resetCredits, resetCreditAction, afterBuckets, layout = "list",
  usageSourceName = "Anthropic", staleUsageHint, bucketRows, usageCaps, capState, onEditCaps,
}: AccountCardProps) {
  const { usage } = entry;
  const hasBuckets = usage.session || usage.weekly || usage.weeklyOpus || usage.weeklySonnet || usage.weeklyScoped?.length;
  const status = accountInfo?.status ?? entry.accountStatus;
  const isExpired = !!(
    accountInfo && !accountInfo.hasRefreshToken && accountInfo.expiresAt
    && accountInfo.expiresAt < Math.floor(Date.now() / 1000)
  );
  const ts = tokenStatus(accountInfo);
  // Distinct from isExpired: this account still holds a refresh token, it is just one the
  // server will not honour. Dim it like an expired card, but keep every control — signing
  // in again goes through the same add flow, and delete has to stay reachable.
  const needsReauth = !!accountInfo?.reauthRequired || !!reauthHint;
  // A sign-in dies on a fixed schedule regardless of use, so the warning has to lead the
  // last stretch of it rather than appear once it is already too late.
  const grantExpiresAtMs = accountInfo?.grantExpiresAt ? accountInfo.grantExpiresAt * 1000 : null;
  const grantEndingSoon = !!grantExpiresAtMs && grantExpiresAtMs - Date.now() < 5 * 86_400_000;
  // The header already badges Expired, Sign in again and API key, and "long-lived" only
  // restates what the sign-in chip beside it implies. That leaves the two states nothing
  // else announces: a temporary token with no way to renew, and one that has lapsed but
  // still has a refresh token behind it.
  //
  // Gated on there being an `accountInfo` at all. Without one `tokenStatus` reports
  // "unknown", which reads as a warning about this account's token — and a Codex card has
  // no token to warn about, because its credentials live in a CODEX_HOME the server
  // authenticates against rather than in a grant with an expiry.
  const showTokenStatus = !!accountInfo && (ts.label === "temp" || ts.label === "unknown"
    || (ts.label === "expired" && !isExpired && !needsReauth));
  const grantExpiresOn = grantExpiresAtMs
    ? new Date(grantExpiresAtMs).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" })
    : null;
  const hasActions = Boolean(onToggle || onDelete || onRename || onExport || onViewProfile);
  // Every state that already dims this card also refuses the chat to it. `needsReauth` is
  // the one worth naming separately: the token is present and unexpired, so nothing else
  // here looks wrong, but the server has rejected it and no turn can run on it.
  const refusedReason = isExpired
    ? "Token expired — sign in again"
    : needsReauth
      ? "Sign in again to use this account"
      : unselectableReason ?? null;
  // The windows a cap can be set on: the ones this account reports, Fable when it has a Fable bar or a Fable cap.
  const capWindows: CapWindow[] = claudeCapWindows(usage, usageCaps);

  const layoutClass = layout === "list"
    ? ""
    : layout === "wrap"
      // A column, so the resets section sits at the bottom and cards side by side line up.
      ? "flex flex-col min-w-0"
      : layout === "grid"
      // The cell owns the height, so the card spreads its rows into it.
      ? "flex flex-col justify-evenly overflow-hidden min-h-0"
      // A column, so the resets section can sit at the bottom: cards side by side then line up
      // whether or not they hold a reset.
      : `flex flex-col shrink-0 snap-start ${hasActions ? STRIP_WIDTH.withActions : STRIP_WIDTH.readOnly}`;

  return (
    <AccountCardShell
      active={isActive}
      flash={flash}
      dense={layout !== "list"}
      className={[layoutClass, isExpired || needsReauth ? "opacity-50" : ""].filter(Boolean).join(" ") || undefined}
      data-testid="account-card"
      data-account-id={entry.accountId}
    >
      <div className="flex items-center gap-2">
        <span className="text-sm font-medium truncate flex-1 min-w-0">
          {entry.accountLabel ?? entry.accountId.slice(0, 8)}
        </span>
        {isActive && (
          <AccountHint className="text-[10px] text-primary shrink-0 font-medium" hint="The next turn will run on this account.">
            Active
          </AccountHint>
        )}
        {/* Occupies the slot the "Active" badge would, so a card is the same height whether
            it is the one serving or one you could switch to. A row of its own below cost
            every card that height, including the ones whose button did nothing. */}
        {onSelect && !isActive && (
          // Shown even when the account cannot serve, and clicking it then reports why.
          // Hiding it instead left a blank where the other cards have a control, which reads
          // as a missing feature rather than as a refusal with a reason behind it.
          <Tooltip>
            <TooltipTrigger asChild>
              <button
                type="button"
                onClick={() => onSelect(entry.accountId)}
                disabled={selecting}
                className={[
                  "shrink-0 rounded px-1.5 py-0.5 text-[10px] font-medium transition-colors cursor-pointer disabled:cursor-wait",
                  refusedReason
                    ? "text-text-subtle hover:text-error hover:bg-error/10"
                    : "text-text-secondary hover:text-foreground hover:bg-surface-elevated",
                ].join(" ")}
              >
                {selecting ? "Switching…" : "Use"}
              </button>
            </TooltipTrigger>
            <TooltipContent side="top">{refusedReason ?? "Use this account for this chat"}</TooltipContent>
          </Tooltip>
        )}
        {isExpired && (
          <AccountHint
            className="text-[10px] text-error shrink-0 font-medium"
            hint="This token has expired and carries no refresh token, so nothing can renew it. Sign in again to replace it."
            onClick={onReauth ? () => onReauth(entry.accountId) : undefined}
          >
            Expired
          </AccountHint>
        )}
        {needsReauth && !isExpired && (
          <AccountHint
            className="text-[10px] text-error shrink-0 font-medium"
            hint={reauthHint ?? "Anthropic rejected this account's refresh token, so no turn can run on it. Signing in again is the only thing that restores it."}
            onClick={onReauth ? () => onReauth(entry.accountId) : undefined}
          >
            Sign in again
          </AccountHint>
        )}
        {!entry.isOAuth && !isExpired && (
          <AccountHint
            className="text-[10px] text-text-subtle shrink-0"
            hint="A static API key rather than a sign-in: nothing to expire and nothing to renew."
          >
            API key
          </AccountHint>
        )}
        <CapReachedChip state={capState} />
        {planLabel && (
          <AccountHint
            className="text-[10px] uppercase tracking-wide text-text-subtle shrink-0"
            hint="The subscription this account is on. It decides which quota windows the account has — some plans have a weekly limit and no shorter one."
          >
            {planLabel}
          </AccountHint>
        )}

        <div className="flex items-center gap-0.5 shrink-0">
          {onRename && (
            <Tooltip>
              <TooltipTrigger asChild>
                <button
                  className="p-2 rounded cursor-pointer text-text-subtle hover:text-foreground hover:bg-surface-elevated transition-colors"
                  onClick={() => onRename(entry.accountId, entry.accountLabel ?? "")}
                  aria-label="Rename account"
                >
                  <Pencil className="size-4" />
                </button>
              </TooltipTrigger>
              <TooltipContent side="top">Rename account</TooltipContent>
            </Tooltip>
          )}
          {!isExpired && onViewProfile && accountInfo?.profileData && (
            <Tooltip>
              <TooltipTrigger asChild>
                <button
                  className="p-2 rounded cursor-pointer text-text-subtle hover:text-foreground hover:bg-surface-elevated transition-colors"
                  onClick={() => onViewProfile(accountInfo.profileData!, entry.accountId)}
                  aria-label="View profile"
                >
                  <Eye className="size-4" />
                </button>
              </TooltipTrigger>
              <TooltipContent side="top">View profile</TooltipContent>
            </Tooltip>
          )}
          {!isExpired && onExport && entry.isOAuth && (
            <Tooltip>
              <TooltipTrigger asChild>
                <button
                  className="p-2 rounded cursor-pointer text-text-subtle hover:text-primary hover:bg-surface-elevated transition-colors"
                  onClick={() => onExport(entry.accountId)}
                  aria-label="Export this account"
                >
                  <Download className="size-4" />
                </button>
              </TooltipTrigger>
              <TooltipContent side="top">Export this account</TooltipContent>
            </Tooltip>
          )}
          {!isExpired && onToggle && (
            // The track is 36x20, under the 44px minimum, and padding a wrapper around it
            // changes nothing — only the button itself takes the tap. The pseudo-element is
            // the target: 44px tall, and 40px wide rather than 44 because the extra would
            // reach past the 2px gap into the delete button beside it.
            <Switch
              checked={status !== "disabled"}
              onCheckedChange={() => onToggle(entry.accountId, status)}
              disabled={toggling || status === "cooldown"}
              aria-label={status === "disabled" ? "Enable account" : "Disable account"}
              className="cursor-pointer relative before:absolute before:content-[''] before:-inset-y-3 before:-inset-x-0.5"
            />
          )}
          {onDelete && (
            <Tooltip>
              <TooltipTrigger asChild>
                <button
                  className="p-2 rounded cursor-pointer text-text-subtle hover:text-error hover:bg-surface-elevated transition-colors"
                  onClick={() => onDelete(entry.accountId, entry.accountLabel ?? entry.accountId.slice(0, 8))}
                  aria-label="Remove account"
                >
                  <Trash2 className="size-4" />
                </button>
              </TooltipTrigger>
              <TooltipContent side="top">Remove account</TooltipContent>
            </Tooltip>
          )}
        </div>
      </div>

      {hasBuckets ? (
        <div className="space-y-2">
          {bucketRows ?? (
            <>
              <AccountBucketRow label="5-Hour Session" bucket={usage.session} cap={capOf(usageCaps, "session")} />
              <AccountBucketRow label="Weekly" bucket={usage.weekly} cap={capOf(usageCaps, "weekly")} />
              <AccountBucketRow label="Weekly (Opus)" bucket={usage.weeklyOpus} />
              <AccountBucketRow label="Weekly (Sonnet)" bucket={usage.weeklySonnet} />
              <ScopedBucketRows buckets={usage.weeklyScoped} fableCap={capOf(usageCaps, "fable")} />
            </>
          )}
          {afterBuckets}
          {usage.source === HEADERS_SOURCE && (
            <AccountHint
              className="block text-[11px] leading-snug text-text-subtle"
              hint="This token (a 1-year `claude setup-token` token) may not read Anthropic's usage endpoint, so PPM reads the 5-hour and weekly figures from the headers of a one-token Haiku message instead. That spends a tiny part of the account at each read (every 5 minutes, and when you refresh). Fable, per-model limits and free limit resets cannot be read this way."
            >
              <span data-testid="usage-from-headers">1-year token: only 5-hour and weekly usage can be read. No Fable figure.</span>
            </AccountHint>
          )}
          {entry.usageError && (
            <p className="text-[11px] leading-snug text-warning" data-testid="usage-read-error">
              Last usage read failed: {entry.usageError.message}
            </p>
          )}
        </div>
      ) : entry.usageError ? (
        <p className="text-xs leading-snug text-warning" data-testid="usage-read-error">
          Usage could not be read: {entry.usageError.message}
        </p>
      ) : (
        <p className="text-xs text-text-subtle">
          {entry.isOAuth ? "Usage unknown - fallback under lowest-usage rotation" : "Usage tracking not available for API keys"}
        </p>
      )}

      {!hasBuckets && entry.isOAuth && entry.usageError && <p className="text-xs text-text-subtle">Usage unknown - fallback under lowest-usage rotation</p>}
      <AccountUsageCapsRow caps={usageCaps} state={capState} windows={capWindows} onEdit={onEditCaps} />

      {dailyGuard && (
        <div className={`flex min-h-12 items-center justify-between gap-3 rounded-md border px-2.5 py-1.5 ${
          dailyGuard.enabled && dailyGuard.state.blocked ? "border-error/40 bg-error/5" : "border-border/50 bg-surface/40"
        }`}>
          <div className="min-w-0 space-y-0.5">
            <div className={`flex items-center gap-1.5 text-xs font-medium ${dailyGuard.enabled && dailyGuard.state.blocked ? "text-error" : "text-text-secondary"}`}>
              <span>Daily guard</span>
              <Tooltip>
                <TooltipTrigger asChild>
                  <button type="button" aria-label="About Daily guard" className="text-text-subtle hover:text-text-primary cursor-help">
                    <CircleHelp className="size-3.5" />
                  </button>
                </TooltipTrigger>
                <TooltipContent side="top" className="max-w-64 text-xs leading-relaxed">
                  Spreads the weekly quota across five weekdays, adding 20% per weekday. Weekend slots keep the previous cap; unused allowance carries forward. Daily slots start at the reset time and use UTC weekdays.
                </TooltipContent>
              </Tooltip>
            </div>
            <p className={`text-[10px] tabular-nums ${dailyGuard.enabled && dailyGuard.state.blocked ? "text-error" : "text-text-subtle"}`}>
              {dailyGuard.enabled && dailyGuard.state.blocked
                ? `${Math.round(dailyGuard.state.used * 100)}% used / ${Math.round(dailyGuard.state.cap * 100)}% daily cap. New turns paused.`
                : `Weekday ${dailyGuard.state.day}/5, ${Math.round(dailyGuard.state.cap * 100)}% daily cap`}
            </p>
          </div>
          {onDailyGuardToggle && (
            <Switch
              checked={dailyGuard.enabled}
              onCheckedChange={onDailyGuardToggle}
              disabled={dailyGuardToggling}
              aria-label={dailyGuard.enabled ? "Disable Daily guard" : "Enable Daily guard"}
              className="cursor-pointer shrink-0"
            />
          )}
        </div>
      )}

      {(accountInfo?.email || accountInfo?.profileData?.organization?.name) && <p className="text-xs text-muted-foreground break-all">{[accountInfo?.email, accountInfo?.profileData?.organization?.name].filter(Boolean).join(" / ")}</p>}
      {accountInfo?.sameAccountAs?.map((other) => <p key={other.id} className="text-xs text-muted-foreground">Same Claude account as {other.label ?? other.id}</p>)}
      {!!accountInfo?.limitUntil && accountInfo.limitUntil * 1000 > Date.now() && <p className="text-xs text-warning">On hold until {new Date(accountInfo.limitUntil * 1000).toLocaleString()}: {accountInfo.limitReason || "usage limit reached"}. Chats skip this account until then.</p>}
      {!!accountInfo?.usageCooldownSeconds &&<p className="text-xs text-warning">{accountInfo.usageCooldownSource === "usage_endpoint" ? "Usage reads are rate-limited; this does not mean chat quota is exhausted." : accountInfo.usageCooldownSource === "message_probe" ? "The usage check sent a message and was rate-limited; this may be the account’s real usage limit." : "Usage refresh is temporarily rate-limited; quota availability is unknown."} {accountInfo.usageEarlyRetryAvailable ? "Reset time passed: Refresh can try once now." : <>Retry in {Math.ceil(accountInfo.usageCooldownSeconds / 60)} min.</>}</p>}
      {onRefreshUsage && <Button variant="outline" className={TEXT_BUTTON} onClick={onRefreshUsage} disabled={refreshingUsage} title="Read this account now. Scope-limited tokens use a one-token Haiku request.">
        <RefreshCw className={`size-3.5 ${refreshingUsage ? "animate-spin" : ""}`} />
        {refreshingUsage ? "Reading usage..." : "Refresh usage"}
      </Button>}

      {resetCreditAction && <div className="mt-auto">{resetCreditAction}</div>}

      <div className="flex items-center gap-2 text-[10px] text-text-subtle flex-wrap">
        <ResetCreditsChip credits={resetCredits} />
        {usage.lastFetchedAt && (
          <AccountHint
            className={["inline-flex items-center gap-1", staleUsageHint ? "text-warning" : ""].filter(Boolean).join(" ")}
            hint={`Usage last read from ${usageSourceName} on ${new Date(usage.lastFetchedAt).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" })}. ${staleUsageHint ?? "The bars above are only as current as this."}`}
          >
            <RefreshCw className="size-3 shrink-0" aria-hidden />
            {formatLastUpdated(new Date(usage.lastFetchedAt).getTime())}
          </AccountHint>
        )}
        {grantExpiresAtMs && !needsReauth && (
          <AccountHint
            className={["inline-flex items-center gap-1", grantEndingSoon ? "text-warning" : ""].filter(Boolean).join(" ")}
            hint={`Sign-in stops working on ${grantExpiresOn}. Anthropic ends every sign-in on a fixed schedule from the day it was made, whether or not the account gets used — refreshing does not extend it. After that the account fails until you sign in again.`}
          >
            <KeyRound className="size-3 shrink-0" aria-hidden />
            sign-in {formatExpiry(grantExpiresAtMs)}
          </AccountHint>
        )}
        {showTokenStatus && (
          <AccountHint className={ts.color} hint={ts.tip}>© {ts.label}</AccountHint>
        )}
      </div>

    </AccountCardShell>
  );
}
