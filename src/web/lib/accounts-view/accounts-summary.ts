/**
 * The four-cell answer line at the top of a provider's accounts:
 * Usable now · Next reset · Free resets · Needs you.
 * Pure, from `AccountRow`s, so the Accounts page and the AI Provider callout say the same thing.
 */
import type { AccountRow } from "./account-row-model";
import { isUsable, needsUser } from "./account-state";

export interface AccountsSummary {
  usable: { n: number; of: number; near: number };
  /** The soonest reset still ahead on an account that is switched on. */
  nextReset: { at: string; accountId: string; account: string; window: string } | null;
  freeResets: { count: number; accounts: number; firstEndsAt?: string } | null;
  needsYou: { accountId: string; name: string; reason: string }[];
}

function needReason(r: AccountRow): string {
  return r.state === "relogin" ? "sign-in" : "usage";
}

export function summarizeAccounts(rows: AccountRow[], now = Date.now()): AccountsSummary {
  const usable = rows.filter((r) => isUsable(r.state));
  let nextReset: AccountsSummary["nextReset"] = null;
  for (const r of rows) {
    if (!r.on) continue;
    for (const w of r.windows) {
      // A window with nothing used has no reset worth waiting for.
      if (!w.resetsAt || !w.usedPct) continue;
      const at = Date.parse(w.resetsAt);
      if (!(at > now)) continue;
      if (!nextReset || at < Date.parse(nextReset.at)) nextReset = { at: w.resetsAt, accountId: r.id, account: r.name, window: w.label };
    }
  }
  const holders = rows.filter((r) => r.freeResets.length > 0);
  const ends = holders.flatMap((r) => r.freeResets.map((f) => f.endsAt)).filter((e): e is string => !!e).sort();
  return {
    usable: { n: usable.length, of: rows.length, near: usable.filter((r) => r.state === "near").length },
    nextReset,
    freeResets: holders.length
      ? { count: holders.reduce((n, r) => n + r.freeResets.reduce((m, f) => m + f.left, 0), 0), accounts: holders.length, firstEndsAt: ends[0] }
      : null,
    needsYou: rows.filter((r) => r.on && needsUser(r.state)).map((r) => ({ accountId: r.id, name: r.name, reason: needReason(r) })),
  };
}
