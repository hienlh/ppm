import { Hono } from "hono";
import { resolve } from "node:path";
import { readFileSync, existsSync } from "node:fs";
import { VERSION } from "../../version.ts";
import {
  getInstallMethod,
  compareSemver,
  applyUpgrade,
  signalSupervisorUpgrade,
  getLatestPublishedVersion,
  readUpdateChannel,
  type LatestVersionCheck,
} from "../../services/upgrade.service.ts";
import { channelAllows, isUpdateChannel, UPDATE_CHANNELS, type UpdateChannel } from "../../shared/update-channel.ts";
import { configService } from "../../services/config.service.ts";
import { ok, err } from "../../types/api.ts";
import { getPpmDir } from "../../services/ppm-dir.ts";
import { createLogger } from "../../services/logger.ts";
import { RUNNING_DEV_BUILD } from "../../services/dev-build/dev-build-marker.ts";

const log = createLogger("upgrade");

export const upgradeRoutes = new Hono();

/** Last version the supervisor's periodic check recorded, if any. */
function readRecordedVersion(): string | null {
  try {
    const path = resolve(getPpmDir(), "status.json");
    if (!existsSync(path)) return null;
    return JSON.parse(readFileSync(path, "utf-8")).availableVersion ?? null;
  } catch {
    return null;
  }
}

/** Newer of two versions, tolerating either being absent. */
function newerOf(a: string | null, b: string | null): string | null {
  if (!a) return b;
  if (!b) return a;
  return compareSemver(a, b) < 0 ? b : a;
}

/**
 * Check the registry directly rather than only reading what the supervisor
 * recorded: that record is written 5min after startup and every 15min after,
 * so a UI opened inside that window would see no update and offer no upgrade.
 *
 * Take the newer of the two signals rather than "registry, else record". They
 * are produced by different processes on different clocks — the supervisor
 * checks the registry uncached every 15min, the server answers from a cache —
 * so either one can be the fresher of the pair, and preferring the registry
 * answer unconditionally withheld an update the supervisor had already found.
 *
 * `force` bypasses the server's cache for user-initiated checks.
 */
export async function resolveAvailableVersion(
  getLatest: LatestVersionCheck = getLatestPublishedVersion,
  opts?: { force?: boolean; channel?: UpdateChannel; recorded?: string | null },
): Promise<string | null> {
  const channel = opts?.channel ?? readUpdateChannel();
  // The supervisor's record was taken for whichever channel was set at the time, so a machine
  // just moved back to stable may still hold a beta there: never let that through.
  const recordedRaw = opts?.recorded !== undefined ? opts.recorded : readRecordedVersion();
  const recorded = recordedRaw && channelAllows(channel, recordedRaw) ? recordedRaw : null;
  const candidate = newerOf(await getLatest({ force: opts?.force, channel }), recorded);
  // Only report if actually newer than current version, and only what this channel may take.
  return candidate && channelAllows(channel, candidate) && compareSemver(VERSION, candidate) < 0 ? candidate : null;
}

/** GET / — upgrade status (current version, available version, install method, channel).
 *  `?refresh=1` forces a live registry check, bypassing the status cache. */
upgradeRoutes.get("/", async (c) => {
  const force = c.req.query("refresh") === "1";
  const channel = readUpdateChannel();
  const availableVersion = await resolveAvailableVersion(getLatestPublishedVersion, { force, channel });

  return c.json(ok({
    currentVersion: VERSION,
    availableVersion,
    installMethod: getInstallMethod(),
    channel,
    // Set only on a build installed by `ppm upgrade --from-local`: which commit runs.
    devBuild: RUNNING_DEV_BUILD,
  }));
});

/** PUT /channel `{ channel }` — this machine's update channel (Settings → General → Updates). */
upgradeRoutes.put("/channel", async (c) => {
  const body = await c.req.json<{ channel?: unknown }>().catch(() => ({} as { channel?: unknown }));
  if (!isUpdateChannel(body.channel)) return c.json(err(`channel must be one of: ${UPDATE_CHANNELS.join(", ")}`), 400);
  configService.set("update_channel", body.channel);
  log.info(`Update channel set to ${body.channel}`);
  const availableVersion = await resolveAvailableVersion(getLatestPublishedVersion, { force: true, channel: body.channel });
  return c.json(ok({ channel: body.channel, availableVersion }));
});

/** POST /apply — install latest version + signal supervisor to self-replace */
upgradeRoutes.post("/apply", async (c) => {
  const result = await applyUpgrade();
  if (!result.success) {
    return c.json(err(result.error ?? "Upgrade failed"), 500);
  }

  // Signal supervisor to self-replace; named so its log line does not read as an unknown sender.
  const signal = signalSupervisorUpgrade(`the upgrade route of the PPM server (pid ${process.pid})`);
  if (!signal.sent) {
    log.warn(`Supervisor signal failed after upgrade to v${result.newVersion} (was v${VERSION}, method=${getInstallMethod()}): ${signal.error ?? "unknown"} — needs a manual restart`);
    return c.json(ok({
      success: true,
      newVersion: result.newVersion,
      restart: false,
      message: `Upgraded to v${result.newVersion}. Restart manually: ppm restart (signal failed: ${signal.error ?? "unknown"})`,
    }));
  }

  log.info(`Upgrade to v${result.newVersion} (was v${VERSION}, method=${getInstallMethod()}) — supervisor signalled to restart`);
  return c.json(ok({
    success: true,
    newVersion: result.newVersion,
    restart: true,
  }));
});
