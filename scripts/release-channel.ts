/**
 * The release script's channel decisions, kept in TypeScript so they share `src/shared/semver.ts`
 * with the upgrade check: a version's channel, its npm dist-tag, and whether publishing it would
 * move a dist-tag backwards.
 *
 *   bun scripts/release-channel.ts plan <version> [latest] [next]
 *
 * Prints shell assignments for `eval` (CHANNEL, DIST_TAG, PRERELEASE, TAG_GUARD) and exits 2 for a
 * version PPM does not release. Policy: plans/261201-0757-release-channels/policy.md.
 */
import { compareSemver } from "../src/shared/semver.ts";

export type ReleaseChannel = "stable" | "beta";

const STABLE_RE = /^\d+\.\d+\.\d+$/;
const BETA_RE = /^\d+\.\d+\.\d+-beta\.[1-9]\d*$/;

export interface ReleasePlan {
  channel: ReleaseChannel;
  distTag: "latest" | "next";
  /** Mark the GitHub release as a pre-release. */
  prerelease: boolean;
  /** Why publishing would move the dist-tag backwards, or null when it is safe. */
  tagGuard: string | null;
}

/** Null for a version PPM does not release: only `X.Y.Z` and `X.Y.Z-beta.N` (N from 1). */
export function releaseChannelOf(version: string): ReleaseChannel | null {
  if (STABLE_RE.test(version)) return "stable";
  if (BETA_RE.test(version)) return "beta";
  return null;
}

/**
 * `currentTag` is what the dist-tag this version goes to names now (`latest` for a stable,
 * `next` for a beta). Publishing an older version there would hand every machine on that channel
 * a downgrade target, so it is refused; the same version is allowed (an interrupted release
 * re-run skips the publish anyway).
 */
export function planRelease(version: string, tags: { latest?: string | null; next?: string | null }): ReleasePlan | null {
  const channel = releaseChannelOf(version);
  if (!channel) return null;
  const distTag = channel === "stable" ? "latest" : "next";
  const currentTag = channel === "stable" ? tags.latest : tags.next;
  const tagGuard = currentTag && compareSemver(version, currentTag) < 0
    ? `npm dist-tag ${distTag} is ${currentTag}, newer than ${version}; publishing would move it backwards.`
    : null;
  return { channel, distTag, prerelease: channel === "beta", tagGuard };
}

const shellQuote = (s: string) => `'${s.replace(/'/g, `'\\''`)}'`;

if (import.meta.main) {
  const [cmd, version = "", latest = "", next = ""] = process.argv.slice(2);
  if (cmd !== "plan") {
    console.error("usage: bun scripts/release-channel.ts plan <version> [latest] [next]");
    process.exit(64);
  }
  const plan = planRelease(version, { latest: latest || null, next: next || null });
  if (!plan) {
    console.error(`"${version}" is not a PPM release version: use X.Y.Z (stable) or X.Y.Z-beta.N (beta, N from 1).`);
    process.exit(2);
  }
  console.log([
    `CHANNEL=${plan.channel}`,
    `DIST_TAG=${plan.distTag}`,
    `PRERELEASE=${plan.prerelease ? 1 : 0}`,
    `TAG_GUARD=${shellQuote(plan.tagGuard ?? "")}`,
  ].join("\n"));
}
