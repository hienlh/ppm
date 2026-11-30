/**
 * The kinds of call that always ask, in every mode including Bypass (Smart approvals): messages
 * to other people, production (deploy, production database writes, releases), deleting data that is
 * hard to recover, spending money, reading secrets, and changing what an AI may do (a chat's mode,
 * a project's approval settings, the approval routes). Every one except messages to people and
 * permission changes may be waived for one project by an "Allow & remember" rule; those two always
 * show their card, a message with its exact draft.
 */
export type HardLimitCategory = "message" | "production" | "destructive" | "money" | "secrets" | "permissions";

export const HARD_LIMIT_CATEGORIES: readonly HardLimitCategory[] = ["message", "production", "destructive", "money", "secrets", "permissions"];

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
  permissions: "Changes what an AI may do",
};

/** Whether an "Allow & remember" rule may waive this kind for one project. */
export const isWaivableHardLimit = (category: HardLimitCategory): boolean => category !== "message" && category !== "permissions";

export const isHardLimitCategory = (v: unknown): v is HardLimitCategory =>
  typeof v === "string" && (HARD_LIMIT_CATEGORIES as readonly string[]).includes(v);
