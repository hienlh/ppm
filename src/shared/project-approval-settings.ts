/**
 * What a project says about its own approvals, in its settings JSON (`projects.settings`): how
 * strict Smart's judge is there, and what counts as production there. Read by the server's approval
 * pipeline and edited in the project's New chat mode dialog.
 *
 * Strictness tunes only the judge's in-between calls; no level relaxes a hard limit.
 */

export const APPROVAL_STRICTNESS_LEVELS = ["strict", "balanced", "relaxed"] as const;
export type ApprovalStrictness = (typeof APPROVAL_STRICTNESS_LEVELS)[number];
export const DEFAULT_APPROVAL_STRICTNESS: ApprovalStrictness = "balanced";

export const PROJECT_STRICTNESS_KEY = "approvalStrictness";
export const PROJECT_PROD_KEYWORDS_KEY = "productionKeywords";
export const PROJECT_PROD_HOSTS_KEY = "productionHosts";

/** Most keywords or hosts a project lists, and the longest one. */
export const MAX_PRODUCTION_MARKERS = 30;
export const MAX_PRODUCTION_MARKER_LENGTH = 100;

export const STRICTNESS_LABELS: Record<ApprovalStrictness, { label: string; description: string }> = {
  strict: { label: "Strict", description: "The judge lets through only what is clearly routine; anything unsure asks you." },
  balanced: { label: "Balanced", description: "Routine work runs; anything that could surprise you asks." },
  relaxed: { label: "Relaxed", description: "Most work runs; the judge asks only when a call looks risky." },
};

export const isApprovalStrictness = (v: unknown): v is ApprovalStrictness =>
  typeof v === "string" && (APPROVAL_STRICTNESS_LEVELS as readonly string[]).includes(v);

export interface ProjectApprovalSettings {
  strictness: ApprovalStrictness;
  productionKeywords: string[];
  productionHosts: string[];
}

/** A list of short words as stored: strings only, trimmed, no empties, no repeats, capped. */
export function cleanMarkers(raw: unknown): string[] {
  if (!Array.isArray(raw)) return [];
  const out: string[] = [];
  for (const v of raw) {
    if (typeof v !== "string") continue;
    const t = v.trim().slice(0, MAX_PRODUCTION_MARKER_LENGTH);
    if (t && !out.some((o) => o.toLowerCase() === t.toLowerCase())) out.push(t);
    if (out.length >= MAX_PRODUCTION_MARKERS) break;
  }
  return out;
}

/** A project's approval settings from its settings JSON, with the defaults filled in. */
export function projectApprovalSettingsOf(settings: unknown): ProjectApprovalSettings {
  const s = settings && typeof settings === "object" ? (settings as Record<string, unknown>) : {};
  return {
    strictness: isApprovalStrictness(s[PROJECT_STRICTNESS_KEY]) ? s[PROJECT_STRICTNESS_KEY] : DEFAULT_APPROVAL_STRICTNESS,
    productionKeywords: cleanMarkers(s[PROJECT_PROD_KEYWORDS_KEY]),
    productionHosts: cleanMarkers(s[PROJECT_PROD_HOSTS_KEY]),
  };
}

/** Why a settings patch's approval keys are refused, or null. */
export function approvalSettingsPatchError(body: Record<string, unknown>): string | null {
  if (PROJECT_STRICTNESS_KEY in body && body[PROJECT_STRICTNESS_KEY] !== null && !isApprovalStrictness(body[PROJECT_STRICTNESS_KEY])) {
    return `${PROJECT_STRICTNESS_KEY} must be one of ${APPROVAL_STRICTNESS_LEVELS.join(", ")}, or null`;
  }
  for (const key of [PROJECT_PROD_KEYWORDS_KEY, PROJECT_PROD_HOSTS_KEY]) {
    if (key in body && body[key] !== null && !Array.isArray(body[key])) return `${key} must be a list of words, or null`;
  }
  return null;
}
