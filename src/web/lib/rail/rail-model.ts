/**
 * Which rail items sit on the rail, which wait in "⋯ More", and which the user hid (p164).
 *
 * The rail had grown to 23 buttons. Now a default set of the everyday ones is pinned, the rest
 * live in More, and the user moves any item between the three places (right-click, or the pin in
 * More). Only the user's departures from the default are stored (`railPlacements`, a synced UI
 * pref), so an item a later build adds lands where that build's default puts it.
 *
 * On a window too short for every pinned item, the ones at the bottom of each group slide into
 * More until the rest fit (`fitRail`) — the way VS Code's activity bar overflows. Git and Port
 * Forwarding never do, nor the open section: those are the ones a click must always reach.
 *
 * Pure, so the decisions are unit-tested without a DOM (`tests/web/rail-model.test.ts`).
 */

export type RailPlacement = "rail" | "more" | "hidden";
/** The user's choices, keyed by item id; an item missing here takes its default. */
export type RailPlacements = Record<string, RailPlacement>;
/** Panels open in the sidebar; windows open a window, a popover or a tab of their own. */
export type RailGroup = "panel" | "window";

export interface RailEntry {
  id: string;
  group: RailGroup;
}

/** Ids of the rail's window items. Panels use their sidebar tab id (`history`, `ext:…`). */
export const RAIL_WINDOW_IDS = [
  "w:cloud", "w:files", "w:remote-desktop", "w:browser", "w:android",
  "w:assistant", "w:team", "w:schedules", "w:learning", "w:logs",
] as const;

/** Pinned until the user says otherwise: what is used many times a day. */
export const RAIL_DEFAULT_PINNED: ReadonlySet<string> = new Set([
  "history", "tasks", "specs", "explorer", "search", "git", "database", "tunnels",
  "w:assistant", "w:schedules", "w:browser",
]);

/** Never moved into More by a short window. Port Forwarding: "để ngoài tiện hơn" (anh). */
export const RAIL_NEVER_OVERFLOW: ReadonlySet<string> = new Set(["git", "tunnels"]);

const PLACEMENTS: ReadonlySet<string> = new Set(["rail", "more", "hidden"]);
/** Same bounds as the server's validator (`valid_ui_pref` in `ppm-server/src/api.rs`). */
export const MAX_RAIL_PLACEMENTS = 200;
const MAX_ID_LENGTH = 200;

export function defaultPlacement(id: string): RailPlacement {
  return RAIL_DEFAULT_PINNED.has(id) ? "rail" : "more";
}

export function placementOf(id: string, placements: RailPlacements): RailPlacement {
  return placements[id] ?? defaultPlacement(id);
}

/**
 * The map with `id` moved to `to`. A move back to the default deletes the entry, so the stored
 * map holds only departures; `null` resets the item.
 */
export function withPlacement(placements: RailPlacements, id: string, to: RailPlacement | null): RailPlacements {
  const next = { ...placements };
  if (to === null || to === defaultPlacement(id)) delete next[id];
  else next[id] = to;
  return next;
}

/** The pref read back from storage or the server; null when it is not a map at all. */
export function sanitizeRailPlacements(value: unknown): RailPlacements | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null;
  const out: RailPlacements = {};
  let n = 0;
  for (const [id, p] of Object.entries(value as Record<string, unknown>)) {
    if (n >= MAX_RAIL_PLACEMENTS) break;
    if (!id || id.length > MAX_ID_LENGTH || typeof p !== "string" || !PLACEMENTS.has(p)) continue;
    out[id] = p as RailPlacement;
    n++;
  }
  return out;
}

/**
 * Sort the available items into their three places, keeping their order. An id in `keep` (the open
 * section) stays on the rail whatever its placement says: hidden or moved while open, its button
 * would vanish and leave the section with nothing on the rail to close it. It goes once closed.
 */
export function splitRail<T extends RailEntry>(entries: readonly T[], placements: RailPlacements, keep?: ReadonlySet<string>) {
  const rail: T[] = [];
  const more: T[] = [];
  const hidden: T[] = [];
  for (const e of entries) {
    const p = keep?.has(e.id) ? "rail" : placementOf(e.id, placements);
    (p === "rail" ? rail : p === "more" ? more : hidden).push(e);
  }
  return { rail, more, hidden };
}

/**
 * Pixel sizes of the rail's parts, matching `nav-section-rail.tsx`: a panel button is 38 px with a
 * 3 px gap, a window button 32 px with a 2 px gap; `fixed` is everything that never moves (both
 * groups' padding, the divider, More, the bell and Settings).
 */
export const RAIL_SIZES = { panel: 41, window: 34, fixed: 16 + 41 + 17 + 34 + 34 + 4 } as const;

export interface FitOptions {
  /** The rail's height in px. */
  height: number;
  sizes?: { panel: number; window: number; fixed: number };
  /** Ids that must stay (the open section), on top of `RAIL_NEVER_OVERFLOW`. */
  keep?: ReadonlySet<string>;
}

/**
 * Which pinned items fit a rail `height` px tall. The rest overflow into More: panels first, from
 * the bottom up, then windows from the bottom up — panels are the larger buttons and the windows
 * left pinned are few. An item that must stay never overflows, so a rail shorter than what must
 * stay still shows all of it (the section scrolls).
 */
export function fitRail<T extends RailEntry>(pinned: readonly T[], opts: FitOptions): { shown: T[]; overflow: T[] } {
  const sizes = opts.sizes ?? RAIL_SIZES;
  const size = (e: T) => (e.group === "panel" ? sizes.panel : sizes.window);
  let total = sizes.fixed + pinned.reduce((sum, e) => sum + size(e), 0);
  if (total <= opts.height) return { shown: [...pinned], overflow: [] };
  const mustStay = (e: T) => RAIL_NEVER_OVERFLOW.has(e.id) || !!opts.keep?.has(e.id);
  const candidates = [
    ...pinned.filter((e) => e.group === "panel").reverse(),
    ...pinned.filter((e) => e.group === "window").reverse(),
  ].filter((e) => !mustStay(e));
  const out = new Set<T>();
  for (const e of candidates) {
    if (total <= opts.height) break;
    out.add(e);
    total -= size(e);
  }
  return { shown: pinned.filter((e) => !out.has(e)), overflow: pinned.filter((e) => out.has(e)) };
}

/** What More's own button shows: a red dot when an item inside it has something wrong or waiting. */
export function moreNeedsAttention(inside: readonly { alert?: number; dot?: boolean; dotTone?: "accent" | "error" }[]): boolean {
  return inside.some((e) => (e.alert ?? 0) > 0 || (e.dot === true && e.dotTone === "error"));
}
