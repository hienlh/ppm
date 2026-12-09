/**
 * Semver comparison shared by the server, the CLI, the supervisor, the release script and the
 * browser. Prereleases follow semver's precedence rules, because PPM's beta channel ships
 * `0.27.0-beta.N` before `0.27.0`: a comparison that drops the prerelease part would call
 * `0.27.0-beta.2` and `0.27.0` equal, and a beta machine would never be offered the stable.
 *
 * Tolerant on purpose: a leading `v`, missing minor/patch parts and build metadata are accepted,
 * and a part that is not a number counts as 0, so a malformed version never throws.
 */

export interface ParsedSemver {
  major: number;
  minor: number;
  patch: number;
  /** Dot-separated prerelease identifiers (`["beta", "2"]`); empty for a release. */
  prerelease: string[];
}

export function parseSemver(version: string): ParsedSemver {
  const noBuild = version.trim().replace(/^v/i, "").split("+")[0] ?? "";
  const dash = noBuild.indexOf("-");
  const core = dash === -1 ? noBuild : noBuild.slice(0, dash);
  const pre = dash === -1 ? "" : noBuild.slice(dash + 1);
  const [major = 0, minor = 0, patch = 0] = core.split(".").map((n) => {
    const v = Number.parseInt(n, 10);
    return Number.isFinite(v) ? v : 0;
  });
  return { major, minor, patch, prerelease: pre ? pre.split(".") : [] };
}

/** True for a version carrying a prerelease part (`0.27.0-beta.1`). */
export function isPrerelease(version: string): boolean {
  return parseSemver(version).prerelease.length > 0;
}

const NUMERIC = /^\d+$/;

function compareIdentifiers(a: string, b: string): number {
  const an = NUMERIC.test(a);
  const bn = NUMERIC.test(b);
  if (an && bn) return Math.sign(Number(a) - Number(b));
  // A numeric identifier always ranks below an alphanumeric one.
  if (an) return -1;
  if (bn) return 1;
  return a < b ? -1 : a > b ? 1 : 0;
}

/** -1 when a < b, 0 when equal, 1 when a > b, by semver precedence (build metadata ignored). */
export function compareSemver(a: string, b: string): -1 | 0 | 1 {
  const pa = parseSemver(a);
  const pb = parseSemver(b);
  for (const key of ["major", "minor", "patch"] as const) {
    if (pa[key] !== pb[key]) return pa[key] < pb[key] ? -1 : 1;
  }
  // A release outranks every prerelease of the same version.
  if (pa.prerelease.length === 0 || pb.prerelease.length === 0) {
    if (pa.prerelease.length === pb.prerelease.length) return 0;
    return pa.prerelease.length === 0 ? 1 : -1;
  }
  const n = Math.max(pa.prerelease.length, pb.prerelease.length);
  for (let i = 0; i < n; i++) {
    const x = pa.prerelease[i];
    const y = pb.prerelease[i];
    // The shorter list of otherwise equal identifiers ranks lower.
    if (x === undefined) return -1;
    if (y === undefined) return 1;
    const d = compareIdentifiers(x, y);
    if (d !== 0) return d < 0 ? -1 : 1;
  }
  return 0;
}
