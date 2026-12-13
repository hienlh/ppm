/**
 * Which way the agent chart is drawn. Pure, so the window, the phone and the palette commands
 * agree, and so it is testable without a DOM.
 *
 * - `horizontal`: children side by side under their parent (the classic org chart). On a phone,
 *   where a horizontal tree cannot fit, it means the level-by-level list instead.
 * - `vertical`: children under their parent, indented, read top to bottom.
 * - `auto` (the default): vertical once the chart is crowded, horizontal while it is small. A
 *   phone draws `auto` vertically.
 */
import type { OrgNode, OrgTreeModel } from "./org-tree";

export type OrgLayoutPref = "auto" | "horizontal" | "vertical";
export type OrgLayoutView = "horizontal" | "vertical" | "levels";

export const ORG_LAYOUT_PREFS: readonly OrgLayoutPref[] = ["auto", "horizontal", "vertical"];
/** Where the choice is remembered: per device (per browser), like the project filter. */
export const ORG_LAYOUT_STORAGE_KEY = "ppm:org-chart-layout";

/** A parent with this many reports side by side is wide enough to read better as a list. */
export const CROWDED_SIBLINGS = 5;
/** A chart with more members than this is crowded however they are spread. */
export const CROWDED_MEMBERS = 12;

export const isOrgLayoutPref = (v: unknown): v is OrgLayoutPref => (ORG_LAYOUT_PREFS as readonly unknown[]).includes(v);

/** Whether the chart is too wide to read side by side: many siblings under one parent, or many members. */
export function isCrowded(model: OrgTreeModel): boolean {
  let members = 0;
  let widest = 0;
  const walk = (n: OrgNode) => {
    widest = Math.max(widest, n.reports.length);
    for (const r of n.reports) {
      members += 1;
      walk(r);
    }
  };
  walk(model.root);
  return widest >= CROWDED_SIBLINGS || members > CROWDED_MEMBERS;
}

/** The view a preference gives on this device for this chart. */
export function resolveOrgLayout(pref: OrgLayoutPref, model: OrgTreeModel, phone: boolean): OrgLayoutView {
  if (phone) return pref === "horizontal" ? "levels" : "vertical";
  if (pref === "auto") return isCrowded(model) ? "vertical" : "horizontal";
  return pref;
}

/** The remembered preference; `auto` when none, when it is unreadable, or when storage is blocked. */
export function readOrgLayoutPref(): OrgLayoutPref {
  try {
    const v = typeof localStorage === "undefined" ? null : localStorage.getItem(ORG_LAYOUT_STORAGE_KEY);
    return isOrgLayoutPref(v) ? v : "auto";
  } catch {
    return "auto";
  }
}

export function writeOrgLayoutPref(pref: OrgLayoutPref): void {
  try {
    if (typeof localStorage === "undefined") return;
    if (pref === "auto") localStorage.removeItem(ORG_LAYOUT_STORAGE_KEY);
    else localStorage.setItem(ORG_LAYOUT_STORAGE_KEY, pref);
  } catch { /* storage blocked: the choice lasts for this page only */ }
}

/**
 * Which nodes a vertical tree opens with: the root, and every node with agents under it, so the
 * team shows at once while each node's chats wait for a tap.
 */
export function defaultExpanded(model: OrgTreeModel): Set<string> {
  const out = new Set<string>([model.root.id]);
  for (const n of model.nodes.values()) if (n.kind !== "chat" && n.reports.length > 0) out.add(n.id);
  return out;
}
