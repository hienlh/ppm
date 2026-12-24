/**
 * A dev build: PPM installed from a local checkout by `ppm upgrade --from-local <path>` instead of
 * from the npm registry. The build writes `dev-build.json` into the installed platform package,
 * beside the binary (ppm-rs `ops/dev_build.rs`), so it can say which commit it runs; a release
 * never carries the file.
 *
 * Shared by the server (which reads the marker from its own package root and reports it on
 * `/api/upgrade`) and the status-bar version chip (which shows "dev <commit>").
 */

/** File name of the marker, at the package root next to `package.json`. */
export const DEV_BUILD_FILE = "dev-build.json";

export interface DevBuild {
  /** Full commit hash the build was made from. */
  commit: string;
  /** Branch checked out when it was built (`HEAD` for a detached checkout). */
  branch: string;
  /** ISO time of the build. */
  builtAt: string;
  /** `version` in the checkout's package.json: the release this build sits on top of. */
  baseVersion: string;
  /** The database schema version the build migrates to (`CURRENT_SCHEMA_VERSION`). */
  schemaVersion: number | null;
}

const HASH = /^[0-9a-f]{7,64}$/;

/** A stored marker read back, or null when it is missing or not one. */
export function parseDevBuild(value: unknown): DevBuild | null {
  if (!value || typeof value !== "object") return null;
  const v = value as Record<string, unknown>;
  if (typeof v.commit !== "string" || !HASH.test(v.commit)) return null;
  if (typeof v.branch !== "string" || !v.branch) return null;
  if (typeof v.builtAt !== "string" || Number.isNaN(Date.parse(v.builtAt))) return null;
  if (typeof v.baseVersion !== "string" || !v.baseVersion) return null;
  const schemaVersion = typeof v.schemaVersion === "number" && Number.isInteger(v.schemaVersion) ? v.schemaVersion : null;
  return { commit: v.commit, branch: v.branch, builtAt: v.builtAt, baseVersion: v.baseVersion, schemaVersion };
}

/** The short form shown in the UI and the CLI. */
export function shortCommit(build: Pick<DevBuild, "commit">): string {
  return build.commit.slice(0, 9);
}
