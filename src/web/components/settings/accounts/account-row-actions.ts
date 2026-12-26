/**
 * What a provider's accounts pane lets its table do. The table, its rows and the detail body only
 * call these; every request and dialog stays in the provider's section. An action a provider does
 * not have is left out, and the row hides its button (see also `AccountRow.capabilities`).
 */
import type { ReactNode } from "react";
import type { AccountRow } from "@/lib/accounts-view/account-row-model";

export interface AccountRowActions {
  toggle: (row: AccountRow) => void;
  /** Which row's switch is waiting on the server. */
  togglingId?: string | null;
  rename?: (row: AccountRow) => void;
  editCaps?: (row: AccountRow) => void;
  toggleDailyGuard?: (row: AccountRow) => void;
  /** Move one rank nearer the front (`up`) or the back. Absent when the provider has no priorities. */
  move?: (row: AccountRow, direction: "up" | "down") => void;
  /** Type a priority number (the old dialog). */
  setPriority?: (row: AccountRow) => void;
  export?: (row: AccountRow) => void;
  testToken?: (row: AccountRow) => void;
  profile?: (row: AccountRow) => void;
  remove: (row: AccountRow) => void;
  signIn?: (row: AccountRow) => void;
  refreshUsage?: (row: AccountRow) => void;
  refreshingId?: string | null;
  /** The provider's own free-reset control for this account (list, confirm, spend), drawn in the opened row. */
  renderResets?: (row: AccountRow) => ReactNode;
  /** Anything else only this provider shows in the opened row (Codex reserve, credit hold, usage pattern…). */
  renderExtra?: (row: AccountRow) => ReactNode;
  /** The provider's own Daily guard block for this account, when it has one to show. */
  renderDailyGuard?: (row: AccountRow) => ReactNode;
  /** The provider's caps block (held-back line, unchecked caps, today's share, Edit). Without it a one-line summary shows. */
  renderCaps?: (row: AccountRow) => ReactNode;
  /** Extra chips beside the name (e.g. "Cap reached · 95%", "Fable cap reached"). */
  renderRowChips?: (row: AccountRow) => ReactNode;
}
