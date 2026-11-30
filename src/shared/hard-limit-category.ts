/**
 * The four kinds of call that always ask, in every mode including Bypass (Smart approvals): messages
 * to other people, production (deploy, production database writes, releases), deleting data that is
 * hard to recover, and spending money or reading secrets (two categories, so a waiver names which).
 * Every one except messages to people may be waived for one project by an "Allow & remember" rule;
 * a message always shows its card, with the exact draft.
 */
export type HardLimitCategory = "message" | "production" | "destructive" | "money" | "secrets";

export const HARD_LIMIT_CATEGORIES: readonly HardLimitCategory[] = ["message", "production", "destructive", "money", "secrets"];

export interface HardLimitHit {
  category: HardLimitCategory;
  /** A short English reason, for the card and the log. */
  reason: string;
}

export const HARD_LIMIT_LABELS: Record<HardLimitCategory, string> = {
  message: "Message to other people",
  production: "Production",
  destructive: "Deletes data that is hard to get back",
  money: "Spends money",
  secrets: "Reads secrets",
};

/** Whether an "Allow & remember" rule may waive this kind for one project. */
export const isWaivableHardLimit = (category: HardLimitCategory): boolean => category !== "message";

export const isHardLimitCategory = (v: unknown): v is HardLimitCategory =>
  typeof v === "string" && (HARD_LIMIT_CATEGORIES as readonly string[]).includes(v);
