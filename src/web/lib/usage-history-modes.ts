/**
 * What the usage-pattern chart can plot from an account's history: the 5-hour and weekly windows, plus one
 * weekly series per model that has its own cap (Claude's "Fable"), named as the provider names it and found by
 * reading the stored rows, so a new model shows up without a code change.
 */
import { deserializeUsageExtra } from "../../shared/usage-extra";
import type { UsageSnapshot } from "./api-settings";

/** "5h", "weekly", or `scoped:<model name>`. */
export type UsageViewMode = string;

const SCOPED = "scoped:";

export const scopedMode = (label: string): UsageViewMode => `${SCOPED}${label}`;

/** The model a mode names, or null for the two fixed windows. */
export const scopedModeLabel = (mode: UsageViewMode): string | null =>
  mode.startsWith(SCOPED) ? mode.slice(SCOPED.length) : null;

const parsed = new WeakMap<UsageSnapshot, Map<string, number>>();

/** A row's per-model weekly utilizations (0–1), by model name. Read once per row: a mode switch re-asks every row. */
function scopedOf(snap: UsageSnapshot): Map<string, number> {
  let out = parsed.get(snap);
  if (!out) {
    out = new Map();
    for (const b of deserializeUsageExtra(snap.extra_json).weeklyScoped ?? []) out.set(b.label, b.utilization);
    parsed.set(snap, out);
  }
  return out;
}

/** The utilization one row holds for a mode, or null when the row has none (older rows, other models). */
export function snapshotValue(snap: UsageSnapshot, mode: UsageViewMode): number | null {
  const label = scopedModeLabel(mode);
  if (label != null) return scopedOf(snap).get(label) ?? null;
  return (mode === "5h" ? snap.five_hour_util : snap.weekly_util) ?? null;
}

/** Every model named in the history, in the order first seen. */
export function scopedLabels(snapshots: UsageSnapshot[]): string[] {
  const seen = new Set<string>();
  for (const snap of snapshots) for (const label of scopedOf(snap).keys()) seen.add(label);
  return [...seen];
}
