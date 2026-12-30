/**
 * One provider-neutral shape for an account as Settings → Accounts draws it.
 *
 * Claude, Codex and Antigravity answer with different records; the adapters next to this file
 * turn each into `AccountRow`, so the table (and any later layout, such as tiles with a side
 * drawer) draws every provider the same way and never reads a provider record for display.
 * Everything here is data only: no React, no requests.
 */

export type AccountProvider = "claude" | "codex" | "antigravity";

export const PROVIDER_NAME: Record<AccountProvider, string> = { claude: "Claude", codex: "Codex", antigravity: "Antigravity" };

/**
 * What the account can do for a chat right now, most urgent first when several apply:
 * `off` (switched off), `relogin` (its sign-in is refused), `held` (at a limit or cap until a
 * time), `unknown` (usage could not be read), `near` (close to a limit), `ready`.
 */
export type AccountState = "ready" | "near" | "held" | "off" | "relogin" | "unknown";

/** Which quota window a bar shows. Antigravity windows carry their model group in the key. */
export type UsageWindowKey = "5h" | "week" | "opus" | "sonnet" | "fable" | `group:${string}`;

export interface UsageWindow {
  key: UsageWindowKey;
  /** "5-hour", "Weekly", "Fable weekly", "Claude and GPT · Weekly". */
  label: string;
  /** 0–100 used; null when nothing was read for it. */
  usedPct: number | null;
  /** Absolute ISO time the window refills; null when unknown or not started. */
  resetsAt: string | null;
  /** The account's cap on this window when one below 100 is set. */
  capPct?: number;
}

/** A free reset the account holds (Claude grant, Codex credit). */
export interface FreeReset {
  /** "Full reset", "Weekly reset", "Fable reset", "5-hour reset", or the provider's own title. */
  kind: string;
  left: number;
  /** ISO time it lapses, when it does. */
  endsAt?: string;
  /** The provider would accept it right now. */
  usableNow: boolean;
  /** What spending it needs: Claude names the grant; Codex spends its soonest credit. */
  grantId?: string;
}

export interface AccountCapabilities {
  rename: boolean;
  /** Removing it here (the local ~/.gemini sign-in belongs to Antigravity itself). */
  remove: boolean;
  /** Signing in again from here (an API key or the local ~/.gemini sign-in cannot). */
  signIn: boolean;
  priority: boolean;
  export: boolean;
  tokenTest: boolean;
  profile: boolean;
  caps: boolean;
  dailyGuard: boolean;
  refreshOne: boolean;
}

export interface AccountRow {
  provider: AccountProvider;
  id: string;
  name: string;
  email?: string;
  /** The organization the login belongs to, when the provider says. */
  org?: string;
  /** Plan or tier as the provider names it ("Max 20x", "Business", "API key"). */
  plan?: string;
  /** Claude only: the order chats try accounts in, 1 first; equal priority shares a number. */
  rank?: number;
  /** Claude only: the stored priority (−100..100). */
  priority?: number;
  on: boolean;
  state: AccountState;
  /** The next turn would run on this account. */
  isNext: boolean;
  windows: UsageWindow[];
  /** ISO time a limit or cap holds the account until, when held. */
  holdUntil?: string;
  holdReason?: string;
  /** Set when the caps block or the credit line already says why it is held. */
  heldBy?: "cap" | "credit";
  freeResets: FreeReset[];
  dailyGuardEnabled?: boolean;
  /** ISO time the sign-in stops working, and whether that is close enough to warn. */
  signInEndsAt?: string;
  signInWarn?: boolean;
  /** ISO time usage was last read. */
  usageReadAt?: string;
  /** Why the last usage read failed, while none has succeeded since. */
  usageError?: string;
  /** Other accounts that are the same provider login. */
  sameAs?: string[];
  capabilities: AccountCapabilities;
  /** Why the on/off switch cannot be used now (a Claude account parked after a limit comes back by itself). */
  switchLocked?: string;
  /**
   * Projects this account may serve. Left undefined until per-project allowed accounts exist;
   * undefined means every project, as today.
   */
  allowedIn?: string[];
}

/** What every provider can do; adapters switch off what theirs cannot. */
export const ALL_CAPABILITIES: AccountCapabilities = {
  rename: true, remove: true, signIn: true, priority: true, export: true, tokenTest: true, profile: true, caps: true, dailyGuard: true, refreshOne: true,
};

/** A 0–1 utilization as whole percent, or null when absent or not a number. */
export function toPct(utilization: number | null | undefined): number | null {
  return typeof utilization === "number" && Number.isFinite(utilization) ? Math.round(utilization * 100) : null;
}

/** Unix seconds as ISO, or undefined. */
export function secondsToIso(sec: number | null | undefined): string | undefined {
  return typeof sec === "number" && Number.isFinite(sec) && sec > 0 ? new Date(sec * 1000).toISOString() : undefined;
}
