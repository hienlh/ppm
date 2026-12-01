/**
 * Which published versions a machine is offered. Each machine picks a channel with the
 * `update_channel` config key (Settings → General → Updates, or `ppm config set update_channel beta`):
 *
 * - `stable` (the default): npm dist-tag `latest`, and never a prerelease, whatever the registry,
 *   the supervisor's record or the changelog say.
 * - `beta`: npm dist-tag `next` while it is newer than `latest`, else `latest`. A stable that
 *   catches up with or passes the beta line (`0.27.0` after `0.27.0-beta.4`) wins on its own.
 *
 * Release policy: plans/261201-0757-release-channels/policy.md.
 */
import { compareSemver, isPrerelease } from "./semver.ts";

export type UpdateChannel = "stable" | "beta";

export const UPDATE_CHANNELS: readonly UpdateChannel[] = ["stable", "beta"];
export const DEFAULT_UPDATE_CHANNEL: UpdateChannel = "stable";

/** The npm dist-tag each channel follows first. */
export const CHANNEL_DIST_TAG: Readonly<Record<UpdateChannel, "latest" | "next">> = { stable: "latest", beta: "next" };

export function isUpdateChannel(value: unknown): value is UpdateChannel {
  return value === "stable" || value === "beta";
}

/** A stored value read back as a channel; anything unknown or missing is stable. */
export function parseUpdateChannel(value: unknown): UpdateChannel {
  return isUpdateChannel(value) ? value : DEFAULT_UPDATE_CHANNEL;
}

/** Whether `version` may ever be offered to a machine on `channel`. */
export function channelAllows(channel: UpdateChannel, version: string): boolean {
  return channel === "beta" || !isPrerelease(version);
}

export interface DistTags {
  latest?: string | null;
  next?: string | null;
}

/**
 * The newest version `channel` follows, or null when the registry named none it may take.
 * `latest` is checked too: a prerelease published to `latest` by mistake is still never offered
 * to a stable machine.
 */
export function channelTarget(channel: UpdateChannel, tags: DistTags): string | null {
  const latest = tags.latest && channelAllows(channel, tags.latest) ? tags.latest : null;
  if (channel === "stable") return latest;
  const next = tags.next || null;
  if (!next) return latest;
  if (!latest) return next;
  return compareSemver(next, latest) > 0 ? next : latest;
}
