/**
 * Can this machine install a given PPM version? Asked before a version is offered, so a machine is
 * never told about an upgrade it cannot take.
 *
 * Why it matters: a later release may ship fewer platforms than the one running (the main package
 * lists `os`, and one `@hienlh/ppm-<os>-<cpu>` package per platform in `optionalDependencies`).
 * `bun install -g` skips a package whose `os` excludes this machine and still exits 0, so an
 * upgrade "succeeds", the restart runs the same old version, and the same upgrade is offered again
 * for ever. The answer comes from the registry's own data, not a hard-coded list, so the day a
 * platform package is published the machine is offered the version on its own.
 *
 * A failed check is never read as "supported": network errors and unexpected answers mean "not
 * offered now", and the next check asks again.
 */
import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { createLogger } from "./logger.ts";
import { getBinaryArtifact, buildAssetUrl, buildSha256SumsUrl } from "./binary-upgrade-artifact.ts";
import { headCheckAsset } from "./binary-upgrade-download.ts";
import { parseSha256Sums } from "./binary-upgrade-verify.ts";
import type { InstallMethod } from "./upgrade-install-location.ts";

const log = createLogger("upgrade");

const MAIN_PACKAGE = "@hienlh/ppm";
const REGISTRY_BASE = "https://registry.npmjs.org";
const MANIFEST_TIMEOUT_MS = 10_000;
/**
 * The name npm gives one platform's package: `@hienlh/ppm-linux-x64`, `@hienlh/ppm-win32-x64`.
 * Spelled out with npm's own os and cpu names, so a future optional dependency that is not a
 * platform package (`@hienlh/ppm-foo-bar`) never makes every machine look unsupported.
 */
const PLATFORM_PACKAGE =
  /^@hienlh\/ppm-(aix|android|darwin|freebsd|linux|openbsd|sunos|win32)-(arm|arm64|ia32|loong64|ppc64|riscv64|s390x|x64)$/;
/** A version as the registry stores it (no range, no build metadata). */
const EXACT_VERSION = /^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/;

/** The fields of a package's registry entry that decide where it installs. */
interface PackageManifest {
  os?: string[] | string;
  cpu?: string[] | string;
  optionalDependencies?: Record<string, string>;
}

export type SupportVerdict = { ok: true } | { ok: false; reason: string };

export interface SupportQuery {
  version: string;
  method: InstallMethod;
  platform: NodeJS.Platform;
  arch: string;
  fetchFn?: typeof fetch;
}

/**
 * npm's rule for an `os` or `cpu` list: absent or empty allows everything; `!name` forbids that
 * value; otherwise the value must be among the names listed.
 */
export function listAllows(raw: string[] | string | undefined, value: string): boolean {
  // npm reads `"os": "linux"` as `["linux"]`.
  const list = typeof raw === "string" ? [raw] : raw;
  if (!Array.isArray(list) || list.length === 0) return true;
  if (list.includes(`!${value}`)) return false;
  const positive = list.filter((v) => !v.startsWith("!"));
  return positive.length === 0 || positive.includes(value);
}

const manifestAllows = (m: PackageManifest, platform: string, arch: string): boolean =>
  listAllows(m.os, platform) && listAllows(m.cpu, arch);

type ManifestAnswer =
  | { kind: "found"; manifest: PackageManifest }
  | { kind: "missing" }
  | { kind: "error"; message: string };

async function fetchManifest(name: string, version: string, fetchFn: typeof fetch): Promise<ManifestAnswer> {
  const url = `${REGISTRY_BASE}/${name.replace("/", "%2f")}/${version}`;
  try {
    const res = await fetchFn(url, { signal: AbortSignal.timeout(MANIFEST_TIMEOUT_MS) });
    if (res.status === 404) return { kind: "missing" };
    if (!res.ok) return { kind: "error", message: `HTTP ${res.status}` };
    const body = (await res.json()) as unknown;
    if (!body || typeof body !== "object") return { kind: "error", message: "registry answer is not a package" };
    return { kind: "found", manifest: body as PackageManifest };
  } catch (e) {
    return { kind: "error", message: e instanceof Error ? e.message : String(e) };
  }
}

/** npm and bun installs: the main package's `os`/`cpu`, then this machine's platform package. */
async function packageSupport(q: SupportQuery, fetchFn: typeof fetch): Promise<SupportVerdict> {
  const key = `${q.platform}-${q.arch}`;
  const unknown = (message: string): SupportVerdict => ({
    ok: false,
    reason: `could not check whether v${q.version} has a build for ${key} (${message})`,
  });

  const main = await fetchManifest(MAIN_PACKAGE, q.version, fetchFn);
  if (main.kind === "error") return unknown(main.message);
  if (main.kind === "missing") return unknown(`v${q.version} is not on the registry`);
  if (!manifestAllows(main.manifest, q.platform, q.arch)) {
    return { ok: false, reason: `v${q.version} has no build for ${key}` };
  }

  // Older packages carry no platform packages and are judged by `os`/`cpu` alone.
  const platformPackages = Object.keys(main.manifest.optionalDependencies ?? {}).filter((n) => PLATFORM_PACKAGE.test(n));
  if (platformPackages.length === 0) return { ok: true };

  const mine = `${MAIN_PACKAGE}-${key}`;
  if (!platformPackages.includes(mine)) {
    return { ok: false, reason: `v${q.version} has no build for ${key} yet` };
  }
  // The platform package is pinned to the release's own version; a range here is read as that.
  const pin = main.manifest.optionalDependencies?.[mine];
  const platformEntry = await fetchManifest(mine, pin && EXACT_VERSION.test(pin) ? pin : q.version, fetchFn);
  if (platformEntry.kind === "error") return unknown(platformEntry.message);
  if (platformEntry.kind === "missing" || !manifestAllows(platformEntry.manifest, q.platform, q.arch)) {
    return { ok: false, reason: `v${q.version} has no build for ${key} yet` };
  }
  return { ok: true };
}

/**
 * Binary installs: the release must hold this machine's archive and a `SHA256SUMS` that lists it,
 * the two things `applyBinaryUpgrade` downloads (a missing entry aborts the upgrade there).
 */
async function binarySupport(q: SupportQuery, fetchFn: typeof fetch): Promise<SupportVerdict> {
  const key = `${q.platform}-${q.arch}`;
  let artifact: { artifact: string; ext: string };
  try {
    artifact = getBinaryArtifact(q.platform, q.arch);
  } catch {
    return { ok: false, reason: `v${q.version} has no build for ${key}` };
  }
  const file = `${artifact.artifact}.${artifact.ext}`;
  if (!(await headCheckAsset(buildAssetUrl(q.version, artifact.artifact, artifact.ext), fetchFn))) {
    return { ok: false, reason: `v${q.version} has no ${file} download yet` };
  }
  try {
    const res = await fetchFn(buildSha256SumsUrl(q.version), { signal: AbortSignal.timeout(MANIFEST_TIMEOUT_MS) });
    if (res.ok && parseSha256Sums(await res.text(), file) !== null) return { ok: true };
  } catch (e) {
    log.warn(`SHA256SUMS check for v${q.version} failed: ${e instanceof Error ? e.message : e}`);
  }
  return { ok: false, reason: `v${q.version} has no checksum for ${file} yet` };
}

/** Whether `version` can be installed here, by this machine's install method. */
export async function versionInstallableHere(q: SupportQuery): Promise<SupportVerdict> {
  const fetchFn = q.fetchFn ?? fetch;
  return q.method === "binary" ? binarySupport(q, fetchFn) : packageSupport(q, fetchFn);
}

/** What an install folder holds, as `readInstalledPackage` finds it. */
export type InstalledPackage =
  | { state: "found"; version: string; optionalDependencies?: Record<string, string> }
  | { state: "missing" }
  | { state: "unreadable" };

/** `<root>/package.json`: found, absent (the folder is gone or empty), or present but unreadable. */
export function readInstalledPackage(root: string): InstalledPackage {
  const file = resolve(root, "package.json");
  if (!existsSync(file)) return { state: "missing" };
  try {
    const json = JSON.parse(readFileSync(file, "utf-8")) as { version?: unknown; optionalDependencies?: unknown };
    if (typeof json.version !== "string") return { state: "unreadable" };
    const deps = json.optionalDependencies;
    return {
      state: "found",
      version: json.version,
      ...(deps && typeof deps === "object" ? { optionalDependencies: deps as Record<string, string> } : {}),
    };
  } catch {
    return { state: "unreadable" };
  }
}

/** The registry drops build metadata (`0.28.0+sha`), and an installed package.json may keep it. */
export const sameVersion = (a: string, b: string): boolean => a.split("+")[0] === b.split("+")[0];

/**
 * The platform package an install should hold for this machine but does not, or null. npm and bun
 * treat an optional dependency that fails to install (a dropped download, or an npm running under
 * a different CPU than bun) as a warning and exit 0, which leaves a launcher with no binary: so
 * the main package's version alone does not prove the install. npm nests the package under the
 * main one, bun puts it beside it.
 */
export function missingPlatformPackage(
  root: string,
  optionalDependencies: Record<string, string> | undefined,
  platform: string,
  arch: string,
): string | null {
  const name = `${MAIN_PACKAGE}-${platform}-${arch}`;
  // A package with no platform packages at all (every 0.27.x) is a TS-only one: nothing to find.
  const listed = Object.keys(optionalDependencies ?? {}).filter((n) => PLATFORM_PACKAGE.test(n));
  if (listed.length === 0) return null;
  // Platform packages listed, none of them this machine's: a release cut without a build for it
  // (npm's `os` check lets such a machine through), so no binary can be there.
  if (!PLATFORM_PACKAGE.test(name) || !listed.includes(name)) return name;
  const folder = name.split("/")[1]!; // "ppm-linux-x64", under the `@hienlh` scope folder
  const places = [resolve(root, "node_modules", "@hienlh", folder), resolve(root, "..", folder)];
  return places.some((p) => existsSync(resolve(p, "package.json"))) ? null : name;
}

/** One line per (version, reason): a machine that stays on 0.27.x is checked every few minutes. */
const loggedReasons = new Set<string>();
export function logNotOffered(version: string, reason: string, current: string): void {
  const line = `not offering v${version}: ${reason}; staying on v${current}`;
  if (loggedReasons.has(line)) return;
  loggedReasons.add(line);
  log.info(line);
}
