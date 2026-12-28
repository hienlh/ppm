/**
 * A provider's accounts as cards, the look the page had before the table: everything about an account
 * in the open, nothing to unfold. The other face of `AccountsTable`, with the same props, so both show
 * the same rows and call the same handlers; Settings → Accounts picks one (`accountsView`).
 *
 * The cards wrap into as many columns as fit, one full-width column on a phone (the phone list and its
 * sheet belong to the table).
 */
import { useEffect, useRef } from "react";
import { Eye } from "@/lib/icons";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { PROVIDER_NAME, type AccountProvider, type AccountRow } from "@/lib/accounts-view/account-row-model";
import { daysLeft, formatDay, formatResetDateTime } from "@/lib/accounts-view/reset-date-time";
import { AccountCard } from "./account-card";
import { AccountUsageBar } from "./account-bucket-row";
import { AccountChatsChip } from "./account-chats-chip";
import { AccountStatePill } from "./account-row-chips";
import { AccountPriorityRow } from "./account-priority";
import { AccountCardRow } from "./accounts-pane-header";
import { revealAccountCard } from "./account-focus";
import type { AccountRowActions } from "./account-row-actions";
import type { RunningChat } from "./use-running-chats";

/** Who the usage is read from, as the cards have always named it. */
const USAGE_SOURCE: Record<AccountProvider, string> = { claude: "Anthropic", codex: "Codex", antigravity: "Antigravity" };

export function AccountsCards({ provider, rows, openId, onOpenChange, actions, chatsOf, flashIds }: {
  provider: AccountProvider;
  rows: AccountRow[];
  /** An account to show: its card is scrolled into view and ringed (a card has nothing to open). */
  openId: string | null;
  onOpenChange: (id: string | null) => void;
  actions: AccountRowActions;
  chatsOf: (provider: AccountProvider, accountId: string) => RunningChat[];
  flashIds?: Set<string>;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!openId) return;
    revealAccountCard(() => ref.current, openId);
    onOpenChange(null); // so asking for the same account again shows it again
  }, [openId, onOpenChange]);

  return (
    <div ref={ref} data-testid="accounts-cards" data-provider={provider}>
      <AccountCardRow>
        {rows.map((row) => (
          <OneCard key={row.id} row={row} actions={actions} chats={chatsOf(provider, row.id)} flash={flashIds?.has(row.id)} />
        ))}
      </AccountCardRow>
    </div>
  );
}

function OneCard({ row, actions, chats, flash }: { row: AccountRow; actions: AccountRowActions; chats: RunningChat[]; flash?: boolean }) {
  const can = row.capabilities;
  const isApiKey = row.plan === "API key";
  return (
    <AccountCard
      layout="wrap"
      entry={{
        accountId: row.id,
        accountLabel: row.name,
        accountStatus: !row.on ? "disabled" : row.switchLocked ? "cooldown" : "active",
        isOAuth: !isApiKey,
        usage: { lastFetchedAt: row.usageReadAt },
      }}
      isActive={row.isNext}
      planLabel={isApiKey ? null : row.plan}
      usageSourceName={USAGE_SOURCE[row.provider]}
      flash={flash}
      onToggle={() => actions.toggle(row)}
      toggling={actions.togglingId === row.id}
      reauthHint={row.state === "relogin" ? `${PROVIDER_NAME[row.provider]} refused this account's sign-in, so no turn can run on it until you sign in again.` : undefined}
      onReauth={can.signIn && actions.signIn ? () => actions.signIn?.(row) : undefined}
      onRename={can.rename && actions.rename ? () => actions.rename?.(row) : undefined}
      onExport={can.export && actions.export ? () => actions.export?.(row) : undefined}
      onDelete={can.remove ? () => actions.remove(row) : undefined}
      onRefreshUsage={can.refreshOne && actions.refreshUsage ? () => actions.refreshUsage?.(row) : undefined}
      refreshingUsage={actions.refreshingId === row.id}
      resetCreditAction={actions.renderResets?.(row)}
      extraActions={can.profile && actions.profile ? <ProfileButton onClick={() => actions.profile?.(row)} /> : undefined}
      body={<CardBody row={row} actions={actions} chats={chats} isApiKey={isApiKey} />}
    />
  );
}

function ProfileButton({ onClick }: { onClick: () => void }) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <button className="p-2 rounded cursor-pointer text-text-subtle hover:text-foreground hover:bg-surface-elevated transition-colors" onClick={onClick} aria-label="View profile">
          <Eye className="size-4" />
        </button>
      </TooltipTrigger>
      <TooltipContent side="top">View profile</TooltipContent>
    </Tooltip>
  );
}

/** Between the card's name row and its foot: chips, bars, why it is held, caps, priority, Daily guard, the login. */
function CardBody({ row, actions, chats, isApiKey }: { row: AccountRow; actions: AccountRowActions; chats: RunningChat[]; isApiKey: boolean }) {
  const days = daysLeft(row.signInEndsAt);
  const login = [row.email !== row.name ? row.email : undefined, row.org].filter(Boolean).join(" / ");
  return (
    <>
      <div className="flex flex-wrap items-center gap-1.5 empty:hidden">
        {/* "Sign in again" and "Active" are already on the name row. */}
        {(row.state === "held" || row.state === "near") && <AccountStatePill row={row} />}
        {actions.renderRowChips?.(row)}
        <AccountChatsChip row={row} chats={chats} asPill />
      </div>
      {row.windows.length > 0 ? (
        <div className="space-y-2">
          {row.windows.map((w) => <AccountUsageBar key={w.key} label={w.label} pct={w.usedPct} resetsAt={w.resetsAt} cap={w.capPct} />)}
        </div>
      ) : (
        <p className="text-xs text-text-subtle">{isApiKey ? "Usage tracking not available for API keys" : "Usage unknown - fallback under lowest-usage rotation"}</p>
      )}
      {row.usageError && <p className="text-[11px] leading-snug text-warning" data-testid="usage-read-error">{row.usageError}</p>}
      {/* A cap or a credit hold says so itself, below. */}
      {row.state === "held" && row.holdUntil && !row.heldBy && (
        <p className="text-xs text-warning" data-testid="account-hold">
          On hold until {formatResetDateTime(row.holdUntil)}: {row.holdReason || "usage limit reached"}. Chats skip this account until then.
        </p>
      )}
      {row.capabilities.caps && actions.renderCaps?.(row)}
      {row.capabilities.priority && actions.setPriority && <AccountPriorityRow priority={row.priority ?? 0} onEdit={() => actions.setPriority?.(row)} />}
      {actions.renderDailyGuard?.(row)}
      {actions.renderExtra?.(row)}
      {login && <p className="text-xs text-muted-foreground break-all">{login}</p>}
      {row.sameAs?.map((other) => <p key={other} className="text-xs text-muted-foreground">Same {PROVIDER_NAME[row.provider]} account as {other}</p>)}
      {days != null && row.state !== "relogin" && (
        <p className={`text-xs ${row.signInWarn ? "text-warning" : "text-text-subtle"}`} data-testid="account-sign-in-ends">
          Sign-in ends {formatDay(row.signInEndsAt)}{days >= 0 ? ` (${days} day${days === 1 ? "" : "s"} left)` : ""}
        </p>
      )}
    </>
  );
}
