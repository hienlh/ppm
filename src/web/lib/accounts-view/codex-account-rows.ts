/**
 * Codex accounts (`GET /api/codex-accounts` + `GET /api/codex-accounts/usage`) as `AccountRow`s.
 *
 * A Business plan reports the weekly window alone; a read that returned nothing keeps both rows
 * (shown as "no reading"), so an unread account does not look like one with no limits.
 * Codex has no rename and no priority.
 */
import type { CodexAccount, Usage } from "../../components/settings/accounts/use-codex-accounts";
import type { LimitBucket } from "../../../types/chat";
import { capOf } from "../../../shared/account-usage-caps";
import { codexPlanLabel } from "../../../shared/codex-plan-label";
import { ALL_CAPABILITIES, secondsToIso, toPct, type AccountRow, type FreeReset, type UsageWindow } from "./account-row-model";
import { accountState, fullWindowResetsAt, settleWindow } from "./account-state";

/** The usage map's entries also carry the read time, which the hook's type leaves out. */
export type CodexUsage = Usage & { lastFetchedAt?: string };

function win(key: "5h" | "week", label: string, pct: number | undefined, b: LimitBucket | undefined, cap: number): UsageWindow {
  const resetsAt = b?.resetsAt && Number.isFinite(Date.parse(b.resetsAt)) ? b.resetsAt : null;
  return { key, label, usedPct: toPct(pct ?? b?.utilization), resetsAt, ...(cap < 100 ? { capPct: cap } : {}) };
}

export function codexWindows(a: CodexAccount, u?: CodexUsage): UsageWindow[] {
  const unread = !u || (u.session == null && u.weekly == null && u.fiveHour == null && u.sevenDay == null);
  const out: UsageWindow[] = [];
  if (unread || u?.session != null || u?.fiveHour != null) out.push(win("5h", "5-hour", u?.fiveHour, u?.session, capOf(a.usageCaps, "session")));
  if (unread || u?.weekly != null || u?.sevenDay != null) out.push(win("week", "Weekly", u?.sevenDay, u?.weekly, capOf(a.usageCaps, "weekly")));
  return out;
}

export function codexFreeResets(u?: CodexUsage): FreeReset[] {
  const c = u?.resetCredits;
  if (!c || c.available <= 0) return [];
  // Codex spends its soonest-expiring credit; the row shows that one and how many are left.
  return [{ kind: c.title ?? "Reset credit", left: c.available, endsAt: c.nextExpiresAt, usableNow: true, grantId: c.nextCreditId }];
}

export function codexRows(
  accounts: CodexAccount[],
  usages: Record<string, CodexUsage>,
  nextAccountId: string | null,
  now = Date.now(),
): AccountRow[] {
  return accounts.map((a) => {
    const u = usages[a.id];
    const windows = codexWindows(a, u).map((w) => settleWindow(w, now));
    const blocked = a.capState?.blocked ?? null;
    // A credit hold counts while not cleared and not past its end (no end = until cleared), as the chat's switcher reads it.
    const hold = a.creditHold && !a.creditHold.clearedAt && (a.creditHold.until == null || a.creditHold.until * 1000 > now) ? a.creditHold : undefined;
    const holdUntil = blocked?.resetsAt ?? secondsToIso(hold?.until) ?? fullWindowResetsAt(windows, now);
    const on = a.status !== "disabled";
    const relogin = !!a.signedOut;
    // An API key has no rate-limit windows to read, so an empty reading is normal for it, not something to fix.
    const isApiKey = a.type !== "chatgpt";
    const usageUnknown = !isApiKey && windows.every((w) => w.usedPct == null);
    return {
      provider: "codex",
      id: a.id,
      name: a.label || a.id,
      plan: isApiKey ? "API key" : codexPlanLabel(a.planType) ?? undefined,
      on,
      state: accountState({ on, relogin, holdUntil, capBlocked: !!blocked || !!hold, usageUnknown, blocking: windows, watched: windows }, now),
      isNext: a.id === nextAccountId,
      windows,
      holdUntil,
      holdReason: blocked?.message ?? hold?.reason,
      heldBy: blocked ? "cap" : hold ? "credit" : undefined,
      freeResets: codexFreeResets(u),
      dailyGuardEnabled: !!a.dailyGuardEnabled,
      usageReadAt: u?.lastFetchedAt,
      capabilities: { ...ALL_CAPABILITIES, rename: false, priority: false, tokenTest: false, profile: false, export: false, refreshOne: false, signIn: !isApiKey },
    };
  });
}
