import { hasManagerRow } from "../org-rules/org-rules-manager-columns.ts";
import { readProjectRules, writeOrgRules, type OrgRulesValues } from "../org-rules/org-rules-store.ts";

/**
 * A project's manager rules, kept as five values:
 * - `approved`: what the user approved — their own edit, an approved change, or the template seed;
 * - `accepted`: the rules in force — `approved` plus additions PPM let through; the file on disk
 *   is kept equal to this;
 * - `proposed` + `pendingHash`: a held change, kept off disk until the user decides.
 * Every write that settles a held change is compare-and-set on the hash, so the first answer wins.
 *
 * They live in two places, the project's `manager_chats` row (columns from migration 64) and the
 * `project/<projectKey>` layer of the org rules. Every write here goes to both in one transaction
 * through `writeOrgRules`; a read answers the org layer while the agent org chart is on and the
 * columns while it is off (`readProjectRules`), so turning the chart off puts the manager back on
 * exactly what it read before.
 */
export type ManagerRules = OrgRulesValues;

/** The project's rules in force; null when the project has no manager chat. */
export function getManagerRules(projectKey: string): ManagerRules | null {
  if (!hasManagerRow(projectKey)) return null;
  return readProjectRules(projectKey);
}

const scopeOf = (projectKey: string) => ({ kind: "project" as const, id: projectKey });

/** First rules for a project: only while none were ever set. False when some already were. */
export function seedManagerRules(projectKey: string, template: string, held: { text: string; hash: string } | null, now: number): boolean {
  if (!hasManagerRow(projectKey)) return false;
  return writeOrgRules({
    scope: scopeOf(projectKey), change: "imported", actor: "ppm", now,
    next: (cur) => cur.approved !== null ? null : {
      approved: template, accepted: template, proposed: held?.text ?? null, pendingHash: held?.hash ?? null, approvedAt: now,
    },
  }) !== null;
}

/** The manager's additions, let through: the rules in force grow, the approved ones stay. */
export function acceptManagerRules(projectKey: string, accepted: string): void {
  if (!hasManagerRow(projectKey)) return;
  writeOrgRules({ scope: scopeOf(projectKey), change: "ai_added", actor: "manager", next: (cur) => ({ ...cur, accepted }) });
}

/** A change held for the user, replacing any change held before it. */
export function holdManagerRules(projectKey: string, proposed: string, hash: string): void {
  if (!hasManagerRow(projectKey)) return;
  writeOrgRules({
    scope: scopeOf(projectKey), change: "ai_proposed", actor: "manager",
    next: (cur) => ({ ...cur, proposed, pendingHash: hash }),
  });
}

/** Drops the held change named by `hash`. False when that is not the change held now. */
export function clearHeldManagerRules(projectKey: string, hash: string): boolean {
  if (!hasManagerRow(projectKey)) return false;
  return writeOrgRules({
    scope: scopeOf(projectKey), change: "declined", actor: "user",
    next: (cur) => cur.pendingHash === hash ? { ...cur, proposed: null, pendingHash: null } : null,
  }) !== null;
}

/** The held change named by `hash` becomes the approved rules. Null when that is not the change held now. */
export function approveHeldManagerRules(projectKey: string, hash: string, now: number): string | null {
  if (!hasManagerRow(projectKey)) return null;
  const stored = writeOrgRules({
    scope: scopeOf(projectKey), change: "approved", actor: "user", now,
    next: (cur) => cur.pendingHash === hash && cur.proposed !== null
      ? { approved: cur.proposed, accepted: cur.proposed, proposed: null, pendingHash: null, approvedAt: now }
      : null,
  });
  return stored?.approved ?? null;
}

/** The user's own text: approved and in force at once; a held change is dropped with it. */
export function setManagerRulesByUser(projectKey: string, text: string, now: number): boolean {
  if (!hasManagerRow(projectKey)) return false;
  return writeOrgRules({
    scope: scopeOf(projectKey), change: "user_edit", actor: "user", now,
    next: () => ({ approved: text, accepted: text, proposed: null, pendingHash: null, approvedAt: now }),
  }) !== null;
}
