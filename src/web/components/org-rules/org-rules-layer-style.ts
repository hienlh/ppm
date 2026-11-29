/**
 * What the Rules screen shows of a layer apart from its text: the colour bar that marks which
 * layer a line came from, and the words for history entries. Colours are the app's own tokens, so
 * every theme draws the five layers apart.
 */
import type { OrgRuleChange, OrgRuleScopeKind } from "../../../shared/org";

export const LAYER_SWATCH: Record<OrgRuleScopeKind, string> = {
  global: "var(--accent-2)",
  project: "var(--accent)",
  dept: "var(--info)",
  reports: "var(--warning)",
  self: "var(--success)",
};

/** The short name of a layer kind, for the chips and the section headings. */
export const LAYER_KIND_NAME: Record<OrgRuleScopeKind, string> = {
  global: "Global",
  project: "Project",
  dept: "Department",
  reports: "From superior",
  self: "Own",
};

export const CHANGE_LABEL: Record<OrgRuleChange, string> = {
  user_edit: "Edited by you",
  ai_added: "Line added by an AI",
  ai_proposed: "Change proposed by an AI",
  approved: "Change approved",
  declined: "Change kept out",
  reverted: "Reverted",
  imported: "Imported",
};

/** `12:18` today, else `3 Nov 12:18`: enough to tell a recent change from an old one. */
export function shortTime(at: number, now = Date.now()): string {
  const d = new Date(at);
  const time = d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  const sameDay = new Date(now).toDateString() === d.toDateString();
  return sameDay ? time : `${d.toLocaleDateString([], { day: "numeric", month: "short" })} ${time}`;
}
