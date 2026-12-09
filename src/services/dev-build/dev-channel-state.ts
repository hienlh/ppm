/**
 * What `ppm upgrade --rollback` returns to: the release this machine ran before its first dev
 * build, kept in `<ppm dir>/dev-channel.json`. Written before a dev build is installed (so a
 * half-finished install can still be rolled back) and kept across later dev builds, which must
 * not overwrite it with a dev build's own version. Removed once the release is back.
 */
import { existsSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";

export const DEV_CHANNEL_STATE_FILE = "dev-channel.json";

export interface DevChannelState {
  /** The published version to reinstall. */
  rollbackVersion: string;
  /** The database schema version that release knows, to tell whether the dev build migrated past it. */
  rollbackSchemaVersion: number | null;
  /** When the first dev build replaced it. */
  since: string;
  /**
   * The highest schema any dev build since then migrated the database to. The database never goes
   * back down by itself, so a later build or the release may run on a schema newer than it knows.
   */
  maxDevSchemaVersion: number | null;
}

/** A published version npm can install: `1.2.3` or `1.2.3-beta.4`. Nothing that could name a path or a tag. */
const VERSION = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.]+)?$/;

export function isInstallableVersion(v: unknown): v is string {
  return typeof v === "string" && VERSION.test(v);
}

function statePath(ppmDir: string): string {
  return resolve(ppmDir, DEV_CHANNEL_STATE_FILE);
}

export function readDevChannelState(ppmDir: string): DevChannelState | null {
  try {
    const raw = JSON.parse(readFileSync(statePath(ppmDir), "utf-8")) as Record<string, unknown>;
    if (!isInstallableVersion(raw.rollbackVersion)) return null;
    return {
      rollbackVersion: raw.rollbackVersion,
      rollbackSchemaVersion: typeof raw.rollbackSchemaVersion === "number" ? raw.rollbackSchemaVersion : null,
      since: typeof raw.since === "string" ? raw.since : "",
      maxDevSchemaVersion: typeof raw.maxDevSchemaVersion === "number" ? raw.maxDevSchemaVersion : null,
    };
  } catch {
    return null;
  }
}

export function writeDevChannelState(ppmDir: string, state: DevChannelState): void {
  writeFileSync(statePath(ppmDir), JSON.stringify(state, null, 2) + "\n");
}

export function clearDevChannelState(ppmDir: string): void {
  const p = statePath(ppmDir);
  if (existsSync(p)) rmSync(p, { force: true });
}

/**
 * The state to keep before installing a dev build. A release installed now is what to come back
 * to; a dev build installed now keeps the release recorded when the first one went in. A dev build
 * with no record has nothing to come back to by itself (`--rollback <version>` still works).
 */
export function nextDevChannelState(
  existing: DevChannelState | null,
  running: { version: string; isDevBuild: boolean; schemaVersion: number | null },
  now: Date = new Date(),
): DevChannelState | null {
  if (running.isDevBuild) return existing;
  if (!isInstallableVersion(running.version)) return existing;
  return { rollbackVersion: running.version, rollbackSchemaVersion: running.schemaVersion, since: now.toISOString(), maxDevSchemaVersion: null };
}
