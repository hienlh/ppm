/**
 * Which columns the accounts table shows at a given width, as the Settings → Accounts design lays
 * it out (designs/settings-accounts-va-ai-provider, variant A and its 1024 / 900 px frames).
 *
 * Sized by the table's own width, not the screen's: the Settings window can be far narrower than
 * the screen it sits on. Pure, so the breakpoints are tested without a browser.
 *
 * | tier   | table width | what changes                                                    |
 * |--------|-------------|-----------------------------------------------------------------|
 * | wide   | ≥ 900 px    | every column (a 1200 px window or wider)                        |
 * | mid    | ≥ 720 px    | Fable weekly moves into the opened row; Chats becomes a chip    |
 * | narrow | ≥ 560 px    | as mid, and Free resets becomes a chip too                      |
 * | phone  | < 560 px    | the two-line phone list, details in a bottom sheet              |
 */
import type { AccountProvider, AccountRow } from "@/lib/accounts-view/account-row-model";

export type TableTier = "wide" | "mid" | "narrow" | "phone";
export type ColumnKey = "rank" | "account" | "5h" | "week" | "fable" | "resets" | "chats" | "on" | "more";

export interface TableLayout {
  tier: TableTier;
  columns: ColumnKey[];
  /** CSS grid-template-columns for the header and every row. */
  template: string;
  /** Chats shown as a chip beside the name instead of a column. */
  chatsAsChip: boolean;
  /** Free resets shown as a chip beside the name instead of a column. */
  resetsAsChip: boolean;
}

export function tableTier(width: number): TableTier {
  if (width >= 900) return "wide";
  if (width >= 720) return "mid";
  if (width >= 560) return "narrow";
  return "phone";
}

const WIDTH: Record<TableTier, Partial<Record<ColumnKey, string>>> = {
  wide: { "5h": "132px", week: "132px", fable: "108px", resets: "112px" },
  mid: { "5h": "128px", week: "128px", resets: "104px" },
  narrow: { "5h": "120px", week: "120px" },
  phone: {},
};
const FIXED: Partial<Record<ColumnKey, string>> = { rank: "22px", account: "minmax(0,1fr)", chats: "40px", on: "36px", more: "26px" };

/** Header text of a window column, by provider: Antigravity's leading windows are its Gemini group's. */
export function windowHeader(provider: AccountProvider, key: "5h" | "week" | "fable"): string {
  if (key === "fable") return "Fable weekly";
  if (provider === "antigravity") return key === "5h" ? "Gemini 5-hour" : "Gemini weekly";
  return key === "5h" ? "5-hour" : "Weekly";
}

/**
 * The layout for `rows` of one provider at `width`. A column nobody needs is left out: # only when
 * the provider has priorities, Fable only when an account reports a Fable limit, Free resets only
 * when the provider has them.
 */
export function tableLayout(width: number, provider: AccountProvider, rows: AccountRow[]): TableLayout {
  const tier = tableTier(width);
  const hasRank = rows.some((r) => r.rank !== undefined);
  const hasFable = rows.some((r) => r.windows.some((w) => w.key === "fable"));
  const hasResets = provider !== "antigravity";
  const columns: ColumnKey[] = [];
  if (hasRank) columns.push("rank");
  columns.push("account", "5h", "week");
  if (tier === "wide" && hasFable) columns.push("fable");
  const resetsAsChip = hasResets && (tier === "narrow" || tier === "phone");
  if (hasResets && !resetsAsChip) columns.push("resets");
  const chatsAsChip = tier !== "wide";
  if (!chatsAsChip) columns.push("chats");
  columns.push("on", "more");
  const template = columns.map((c) => WIDTH[tier][c] ?? FIXED[c] ?? "auto").join(" ");
  return { tier, columns, template, chatsAsChip, resetsAsChip };
}
