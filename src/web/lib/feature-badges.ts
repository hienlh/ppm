/**
 * Single source of truth for "new" / "beta" feature tags shown in the UI.
 *
 * Add a feature here to tag it everywhere it is rendered with <FeatureBadge id>;
 * delete the line to retire the tag. Nothing else in the codebase hardcodes
 * these labels, so this file is the whole answer to "what is tagged right now?".
 */
export type FeatureBadgeKind = "new" | "beta";

export const FEATURE_BADGES = {
  /** Multi-agent group chat (Teams sidebar tab). */
  teams: "beta",
  /** PPM Assistant — the global chat that runs each project's manager chat. */
  assistant: "new",
  /** Remote Desktop — stream + control the host desktop in a floating window. */
  "remote-desktop": "beta",
  /** Design mode (Designs sidebar tab): design chat beside a live canvas, shipped in 0.23.0. */
  designs: "new",
  /** Android emulator — start an AVD and control its screen from the browser. */
  android: "beta",
  /** PPM's own browser: a Chrome on the host, streamed into a window or a phone tab. */
  "web-browser": "beta",
} as const satisfies Record<string, FeatureBadgeKind>;

export type FeatureBadgeId = keyof typeof FEATURE_BADGES;

/** Returns the tag kind for a feature, or undefined when the feature is untagged. */
export function getFeatureBadge(id: FeatureBadgeId | undefined): FeatureBadgeKind | undefined {
  return id ? FEATURE_BADGES[id] : undefined;
}

/** True for a feature id this build tags. An id from a newer or older build is not one. */
export function isFeatureBadgeId(id: unknown): id is FeatureBadgeId {
  return typeof id === "string" && Object.prototype.hasOwnProperty.call(FEATURE_BADGES, id);
}

/**
 * The tags already seen, read back from storage or the server: known ids only, each once.
 * Null when the value is not a list at all, so a caller can tell "nothing seen" from "nothing read".
 */
export function sanitizeSeenFeatureBadges(value: unknown): FeatureBadgeId[] | null {
  if (!Array.isArray(value)) return null;
  return [...new Set(value.filter(isFeatureBadgeId))];
}
