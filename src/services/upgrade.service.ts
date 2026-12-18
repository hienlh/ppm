/**
 * Upgrade service — asks the npm registry which version this machine's update channel follows,
 * compares it with the local version, detects the install method, runs the install command.
 */
import { resolve, dirname, delimiter } from "node:path";
import { readFileSync, writeFileSync, existsSync } from "node:fs";
import { VERSION } from "../version.ts";
import { isCompiledBinary } from "./autostart-generator.ts";
import { getPpmDir } from "./ppm-dir.ts";
import { applyBinaryUpgrade } from "./binary-upgrade-apply.ts";
import { bunGlobalPackageRoot, PACKAGE_ROOT } from "./dev-build/dev-build-marker.ts";
import {
  detectInstallMethod,
  npmInPrefix,
  npmPrefixOf,
  pathWithInstallerDir,
  type InstallLocation,
  type InstallMethod,
} from "./upgrade-install-location.ts";
import { createLogger } from "./logger.ts";
import {
  versionInstallableHere,
  logNotOffered,
  readInstalledPackage,
  missingPlatformPackage,
  sameVersion,
  type InstalledPackage,
} from "./upgrade-platform-support.ts";
import { getConfigValue } from "./db.service.ts";
import { compareSemver } from "../shared/semver.ts";
import { channelAllows, channelTarget, parseUpdateChannel, type DistTags, type UpdateChannel } from "../shared/update-channel.ts";

export { compareSemver };

const log = createLogger("upgrade");

/** Every dist-tag in one small answer (`{"latest":"0.26.51","next":"0.27.0-beta.1"}`). */
const NPM_DIST_TAGS_URL = "https://registry.npmjs.org/-/package/@hienlh/ppm/dist-tags";
const FETCH_TIMEOUT_MS = 10_000;

/**
 * This machine's update channel, read from the database on every call rather than from
 * `configService`: the supervisor holds no loaded config, and `ppm config set update_channel`
 * or Settings may have changed it from another process a moment ago. An unreadable value means
 * stable, so a broken read can never put a machine on betas.
 */
export function readUpdateChannel(): UpdateChannel {
  try {
    const raw = getConfigValue("update_channel");
    return parseUpdateChannel(raw === null ? null : JSON.parse(raw));
  } catch {
    return "stable";
  }
}

export interface UpdateCheck {
  available: boolean;
  current: string;
  /** The newest version this machine's channel follows (not necessarily dist-tag `latest`). */
  latest: string | null;
  channel: UpdateChannel;
  /** Set when the channel's newest version exists but this machine cannot install it: which, and why. */
  notOffered?: { version: string; reason: string };
}

export type { InstallMethod };

/** Where this copy runs from, as `detectInstallMethod` reads it. */
export function currentInstallLocation(): InstallLocation {
  return {
    packageRoot: PACKAGE_ROOT,
    bunGlobalRoot: bunGlobalPackageRoot(),
    execPath: process.execPath,
    compiled: isCompiledBinary(),
    platform: process.platform,
  };
}

/** How PPM was installed: by where its package sits, not by the runtime (`upgrade-install-location.ts`). */
export function getInstallMethod(loc: InstallLocation = currentInstallLocation()): InstallMethod {
  return detectInstallMethod(loc);
}

/**
 * Ask the npm registry for the version this machine's channel follows, and offer it only when this
 * machine can install it (`upgrade-platform-support.ts`). A version it cannot take is reported as
 * `available: false, latest: null` with `notOffered` saying why: every caller reads `latest` as
 * "what to install", so it must never name a version that would not install.
 */
export async function checkForUpdate(opts?: {
  channel?: UpdateChannel;
  fetchFn?: typeof fetch;
  /** Tests stand in for the machine: its install method, platform and CPU. */
  installMethod?: InstallMethod;
  platform?: NodeJS.Platform;
  arch?: string;
}): Promise<UpdateCheck> {
  const channel = opts?.channel ?? readUpdateChannel();
  const fetchFn = opts?.fetchFn ?? fetch;
  let httpStatus: number | null = null;
  try {
    const res = await fetchFn(NPM_DIST_TAGS_URL, {
      signal: AbortSignal.timeout(FETCH_TIMEOUT_MS),
    });
    if (!res.ok) httpStatus = res.status;
    const tags = (await res.json()) as DistTags;
    if (typeof tags?.latest !== "string") throw new Error("registry answer has no latest dist-tag");
    const target = channelTarget(channel, tags);
    noteRegistryCheck(null);
    // A beta machine whose `next` has no build for it still follows `latest`.
    const candidates = [target];
    if (channel === "beta" && tags.latest !== target && channelAllows(channel, tags.latest)) candidates.push(tags.latest);

    let notOffered: UpdateCheck["notOffered"];
    for (const version of candidates) {
      if (!version || compareSemver(VERSION, version) >= 0) continue;
      const verdict = await versionInstallableHere({
        version,
        method: opts?.installMethod ?? getInstallMethod(),
        platform: opts?.platform ?? process.platform,
        arch: opts?.arch ?? process.arch,
        fetchFn,
      });
      if (verdict.ok) return { available: true, current: VERSION, latest: version, channel };
      logNotOffered(version, verdict.reason, VERSION);
      notOffered ??= { version, reason: verdict.reason };
    }
    if (notOffered) return { available: false, current: VERSION, latest: null, channel, notOffered };
    return { available: false, current: VERSION, latest: target, channel };
  } catch (e) {
    // A 429/5xx body has no version, so it fails here too — name the status, not the parse.
    noteRegistryCheck(httpStatus !== null ? `HTTP ${httpStatus}` : e instanceof Error ? e.message : String(e));
    return { available: false, current: VERSION, latest: null, channel };
  }
}

/**
 * A failed check is reported as "no update", so without a line here an offline or
 * rate-limited machine looks up to date. Offline, every check fails the same way: warn when
 * that starts, not on each one.
 */
let registryFailing = false;
function noteRegistryCheck(failure: string | null): void {
  if (failure === null) {
    if (registryFailing) log.info("npm registry check succeeded again");
    registryFailing = false;
    return;
  }
  if (registryFailing) log.debug(`npm registry check failed: ${failure}`);
  else log.warn(`npm registry check failed: ${failure} — treated as no update until it answers`);
  registryFailing = true;
}

const LATEST_VERSION_CACHE_MS = 300_000; // 5min

/**
 * A cached registry check; `force` skips the TTL and asks the registry now. `channel` is the
 * channel to answer for: an answer cached for another channel is never reused, so a switch to
 * beta (or back) shows at the next poll rather than five minutes later.
 */
export type LatestVersionCheck = (opts?: { force?: boolean; channel?: UpdateChannel }) => Promise<string | null>;

/**
 * Build a cached, in-flight-deduped "what is the newest published version"
 * check. Every open UI polls the upgrade status once a minute, so an uncached
 * check would turn into one registry request per client per minute.
 *
 * The TTL throttles *attempts*, not just successes: a machine that is offline
 * or being rate-limited would otherwise re-enter a doomed 10s fetch on every
 * poll. A failed attempt keeps the last known good version rather than
 * forgetting it.
 *
 * `force` exists because the TTL is a cost control, not a correctness rule: a
 * cached answer taken seconds before a release is published would otherwise
 * withhold that release for up to the full TTL. A user-initiated check (opening
 * the upgrade popover) is rare and must see the registry as it is right now.
 */
export function createLatestVersionCheck(
  checkFn: (opts?: { channel?: UpdateChannel }) => Promise<Pick<UpdateCheck, "latest" | "notOffered">> = checkForUpdate,
  ttlMs = LATEST_VERSION_CACHE_MS,
): LatestVersionCheck {
  let cache: { at: number; version: string | null; channel: UpdateChannel | undefined } | null = null;
  let inflight: { channel: UpdateChannel | undefined; promise: Promise<string | null> } | null = null;

  const remember = (version: string | null, channel: UpdateChannel | undefined, answered = false) => {
    // A failed attempt keeps the last good version, but only one found for the same channel. A
    // registry that answered "newest is not installable here" is not a failure: an older offer kept
    // from before would be one that Apply then refuses.
    const kept = !answered && cache && cache.channel === channel ? cache.version : null;
    cache = { at: Date.now(), version: version ?? kept, channel };
    return cache.version;
  };

  return function getLatestVersion(opts) {
    const channel = opts?.channel;
    if (!opts?.force && cache && cache.channel === channel && Date.now() - cache.at < ttlMs) {
      return Promise.resolve(cache.version);
    }
    // A forced check still joins a request already on the wire — that request
    // is itself live, so waiting for it is fresher than starting a second one.
    if (inflight && inflight.channel === channel) return inflight.promise;
    const promise = checkFn(channel ? { channel } : undefined)
      .then((r) => remember(r.latest, channel, r.notOffered !== undefined))
      .catch(() => remember(null, channel))
      .finally(() => { if (inflight?.promise === promise) inflight = null; });
    inflight = { channel, promise };
    return promise;
  };
}

/** Newest published version — shared cache for the upgrade status endpoint. */
export const getLatestPublishedVersion = createLatestVersionCheck();

/** Resolve npm binary next to the running node runtime, falling back to bare "npm".
 *  Same rationale as bun: autostart may not have npm's bin dir on $PATH. */
function resolveNpmBin(): string {
  const binDir = dirname(process.execPath);
  const candidate = resolve(binDir, process.platform === "win32" ? "npm.cmd" : "npm");
  return existsSync(candidate) ? candidate : (Bun.which("npm") ?? "npm");
}

let upgradeInProgress = false;

/** Build the global-install command. Absolute runtime path (not a bare
 *  "bun"/"npm") because autostart (launchd/systemd) may not have the runtime's
 *  bin dir on $PATH, where a bare name fails with "Executable not found".
 *
 *  bun gets `--no-cache`: it resolves versions from a cached package manifest
 *  and, right after a release, that manifest predates the version the update
 *  check just found — `bun install -g pkg@new` then fails with "No version
 *  matching … (but package exists)" until the cache happens to expire.
 *
 *  npm installs into the prefix this copy runs from, with that prefix's own npm when it has one:
 *  the unit and the `ppm` on PATH point there, and another npm found first on PATH (or its
 *  configured prefix) would put the new version beside it instead. The prefix goes in through
 *  the environment (`upgradeSpawnEnv`), never as `--prefix <path>`: on Windows Bun runs
 *  `npm.cmd` through cmd.exe, and a quoted `.cmd` path plus a quoted argument that both hold a
 *  space (`C:\Users\Games Room\AppData\Roaming\npm`) split the command line apart. */
export function buildUpgradeCommand(
  method: "bun" | "npm",
  pkg: string,
  opts?: { packageRoot?: string; platform?: NodeJS.Platform; exists?: (p: string) => boolean },
): string[] {
  if (method === "bun") return [process.execPath, "install", "-g", "--no-cache", pkg];
  const platform = opts?.platform ?? process.platform;
  const prefix = npmPrefixOf(opts?.packageRoot ?? PACKAGE_ROOT, platform, opts?.exists);
  const npm = prefix === null ? null : npmInPrefix(prefix, platform, opts?.exists);
  return [npm ?? resolveNpmBin(), "install", "-g", pkg];
}

/** The environment the install runs in: the installer's folder first on PATH, under the key the
 *  environment already uses, and for npm `npm_config_prefix` naming the prefix to install into. */
export function upgradeSpawnEnv(
  installer: string,
  npmPrefix: string | null = null,
  env: NodeJS.ProcessEnv = process.env,
): Record<string, string | undefined> {
  const key = Object.keys(env).find((k) => k.toUpperCase() === "PATH") ?? "PATH";
  const out: Record<string, string | undefined> = { ...env, [key]: pathWithInstallerDir(installer, env[key], delimiter) };
  if (npmPrefix !== null) out.npm_config_prefix = npmPrefix;
  return out;
}

/** What the user is told when the install fails: the end of npm's or bun's output (warnings come
 *  first and push the error out of the head), and for a permission refusal what to run instead. */
export function describeInstallFailure(
  exitCode: number,
  stderr: string,
  pkg: string,
  method: "bun" | "npm",
  npmPrefix: string | null,
): string {
  const tail = stderr.trim().slice(-300);
  const denied = /\b(EACCES|EPERM)\b/.test(stderr);
  const hint = denied
    ? ` — PPM cannot write to ${npmPrefix ?? "the install folder"}. Upgrade by hand with \`${method} install -g ${pkg}\`, as the user (or with the rights) that first installed PPM, then restart it.`
    : "";
  return `Install failed (exit ${exitCode}): ${tail}${hint}`;
}

/**
 * Why an install that exited 0 did not install `target`, or null when it did. An unreadable
 * package.json only warns (a layout this code does not know is not proof of a skipped install);
 * a folder with no package.json at all, a different version, or a platform package that did not
 * land is.
 */
function installSkipped(
  installed: InstalledPackage,
  root: string,
  method: "bun" | "npm",
  target: string,
  platform: NodeJS.Platform,
): string | null {
  const stay = `Staying on v${VERSION}.`;
  if (installed.state === "unreadable") {
    log.warn(`Could not read the installed package at ${root} after the ${method} install; taking it as installed`);
    return null;
  }
  if (installed.state === "missing") {
    return `Install skipped: ${method} finished without an error but there is no package at ${root}. ${stay}`;
  }
  if (!sameVersion(installed.version, target)) {
    return `Install skipped: ${method} finished without an error but ${root} holds v${installed.version}, not v${target} — v${target} may have no build for this machine, or the install went to another folder. ${stay}`;
  }
  const absent = missingPlatformPackage(root, installed.optionalDependencies, platform, process.arch);
  if (absent !== null) {
    return `Install skipped: ${method} installed v${target} without ${absent}, the package that holds PPM for this machine. ${stay}`;
  }
  return null;
}

/** Install the latest version. bun/npm reinstall globally; binary installs
 *  swap the on-disk file + web dir (see applyBinaryUpgrade). Deps are
 *  injectable for tests; production calls pass none. */
export async function applyUpgrade(deps?: {
  checkFn?: () => Promise<Pick<UpdateCheck, "available" | "current" | "latest">>;
  spawnFn?: typeof Bun.spawn;
  /** Where this copy is installed; tests stand one up in a temporary folder. */
  location?: InstallLocation;
  /** What the install folder at `root` holds after the install (`readInstalledPackage`). */
  readInstalled?: (root: string) => InstalledPackage;
}): Promise<{
  success: boolean;
  error?: string;
  newVersion?: string;
}> {
  if (upgradeInProgress) {
    return { success: false, error: "Upgrade already in progress" };
  }

  const checkFn = deps?.checkFn ?? (() => checkForUpdate());
  const spawnFn = deps?.spawnFn ?? Bun.spawn;
  const location = deps?.location ?? currentInstallLocation();
  const method = getInstallMethod(location);

  // Held from here, before the check: the check is now up to three registry calls, and two Apply
  // presses inside that window would run two installs into one prefix.
  upgradeInProgress = true;
  try {
    if (method === "binary") return await applyBinaryUpgrade({ checkFn });

    const update = await checkFn();
    if (!update.available || !update.latest) {
      return { success: false, error: "Already on latest version" };
    }

    const pkg = `@hienlh/ppm@${update.latest}`;
    const cmd = buildUpgradeCommand(method, pkg, { packageRoot: location.packageRoot, platform: location.platform });
    const npmPrefix = method === "npm" ? npmPrefixOf(location.packageRoot, location.platform) : null;
    const startedAt = Date.now();
    const proc = spawnFn({ cmd, stdout: "pipe", stderr: "pipe", env: upgradeSpawnEnv(cmd[0]!, npmPrefix) });
    const exitCode = await proc.exited;
    if (exitCode !== 0) {
      const stderr = proc.stderr ? await new Response(proc.stderr).text() : "";
      const where = npmPrefix ? ` (npm_config_prefix=${npmPrefix})` : "";
      log.warn(`Upgrade install via ${method} failed (exit ${exitCode}): ${cmd.join(" ")}${where}\n${stderr}`);
      return { success: false, error: describeInstallFailure(exitCode, stderr, pkg, method, npmPrefix) };
    }
    // bun (and npm for a package it cannot place) can exit 0 without installing anything: the
    // restart would then run the old version and the same upgrade would be offered again.
    const root = method === "bun" ? location.bunGlobalRoot : location.packageRoot;
    const skipped = installSkipped(
      (deps?.readInstalled ?? readInstalledPackage)(root), root, method, update.latest, location.platform,
    );
    if (skipped !== null) {
      log.warn(skipped);
      return { success: false, error: skipped };
    }
    log.info(`Upgrade installed via ${method}: v${VERSION} → v${update.latest} in ${Date.now() - startedAt}ms`);
    return { success: true, newVersion: update.latest };
  } catch (e) {
    return { success: false, error: (e as Error).message };
  } finally {
    upgradeInProgress = false;
  }
}

/** Signal supervisor to trigger self-replace after upgrade.
 *  Unix: SIGUSR1. Windows: command file (supervisor polls every 1s). */
export function signalSupervisorUpgrade(requestedBy?: string): { sent: boolean; error?: string } {
  try {
    const data = JSON.parse(readFileSync(resolve(getPpmDir(), "status.json"), "utf-8"));
    const pid = data.supervisorPid;
    if (!pid) return { sent: false, error: "No supervisor PID" };
    process.kill(pid, 0); // check alive

    if (process.platform === "win32") {
      const cmdFile = resolve(getPpmDir(), ".supervisor-cmd");
      writeFileSync(cmdFile, JSON.stringify({ action: "upgrade", ...(requestedBy ? { requestedBy } : {}) }));
    } else {
      process.kill(pid, "SIGUSR1");
    }
    return { sent: true };
  } catch (e) {
    return { sent: false, error: (e as Error).message };
  }
}
