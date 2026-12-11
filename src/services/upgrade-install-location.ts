/**
 * How this copy of PPM was installed, decided by where its package sits on disk.
 *
 * The runtime cannot tell: `ppm`'s shebang is `#!/usr/bin/env bun`, so a copy installed with
 * `npm i -g` runs under bun too. Going by `process.execPath` called every npm install "bun", and
 * the upgrade then ran `bun install -g`, which put the new version in bun's global folder while
 * the systemd unit, the launchd plist and the `ppm` on PATH kept running npm's copy: "Upgraded",
 * a restart, the same old version, and the upgrade offered again forever.
 */
import { existsSync, realpathSync } from "node:fs";
import { dirname } from "node:path";

export type InstallMethod = "bun" | "npm" | "binary";

export interface InstallLocation {
  /** The folder holding this copy's package.json. */
  packageRoot: string;
  /** Where `bun install -g` puts PPM (`bunGlobalPackageRoot()`). */
  bunGlobalRoot: string;
  execPath: string;
  compiled: boolean;
  platform: NodeJS.Platform;
}

/** A path as compared here: real (when it exists), one separator, and case-folded on Windows. */
function comparable(p: string, platform: NodeJS.Platform): string {
  let real = p;
  try { real = realpathSync(p); } catch { /* compare as given */ }
  const slashed = real.replace(/[\\/]+/g, "/").replace(/\/$/, "");
  return platform === "win32" ? slashed.toLowerCase() : slashed;
}

/** The separator a path is written with, kept so a prefix comes back in the same spelling. */
function sepOf(p: string): string {
  return p.includes("\\") ? "\\" : "/";
}

/** The folder holding `node_modules/@scope/name` when `packageRoot` is such a package, else null. */
function nodeModulesParent(packageRoot: string): string | null {
  const parts = packageRoot.replace(/[\\/]+$/, "").split(/[\\/]+/);
  if (parts.length < 3) return null;
  const [nm, scope] = parts.slice(-3, -1);
  if (nm !== "node_modules" || !scope?.startsWith("@")) return null;
  const s = sepOf(packageRoot);
  return parts.slice(0, -3).join(s) || s;
}

export function detectInstallMethod(loc: InstallLocation): InstallMethod {
  if (loc.compiled) return "binary";
  if (comparable(loc.packageRoot, loc.platform) === comparable(loc.bunGlobalRoot, loc.platform)) return "bun";
  // Any other node_modules is a package manager's global folder, npm's in practice.
  if (nodeModulesParent(loc.packageRoot) !== null) return "npm";
  // A source checkout (`bun run src/index.ts`): only the runtime says anything here.
  return loc.execPath.includes("bun") ? "bun" : "npm";
}

/**
 * The npm prefix that holds `packageRoot`: `<prefix>/lib/node_modules/@hienlh/ppm` on Linux and
 * macOS, `<prefix>\node_modules\@hienlh\ppm` on Windows. Null for any other layout, and null
 * unless the `ppm` launcher `npm i -g` writes is in that prefix (`<prefix>/bin/ppm`,
 * `<prefix>\ppm.cmd`): a project dependency, a yarn global folder or a pnpm store has the same
 * shape, and installing with npm there would write launchers into a folder npm does not own.
 */
export function npmPrefixOf(
  packageRoot: string,
  platform: NodeJS.Platform,
  exists: (p: string) => boolean = existsSync,
): string | null {
  const parent = nodeModulesParent(packageRoot);
  if (parent === null) return null;
  const s = sepOf(packageRoot);
  let prefix: string | null;
  if (platform === "win32") prefix = parent;
  else {
    const parts = parent.split(/[\\/]+/);
    prefix = parts.at(-1) === "lib" ? parts.slice(0, -1).join(s) || s : null;
  }
  if (prefix === null) return null;
  const launcher = platform === "win32" ? `${prefix}${s}ppm.cmd` : `${prefix}${s}bin${s}ppm`;
  return exists(launcher) ? prefix : null;
}

/** npm inside that prefix (`<prefix>/bin/npm`, `<prefix>\npm.cmd`), when it is there. */
export function npmInPrefix(
  prefix: string,
  platform: NodeJS.Platform,
  exists: (p: string) => boolean = existsSync,
): string | null {
  const s = sepOf(prefix);
  const candidate = platform === "win32" ? `${prefix}${s}npm.cmd` : `${prefix}${s}bin${s}npm`;
  return exists(candidate) ? candidate : null;
}

/**
 * `PATH` with the installer's own folder first. A service started by systemd or launchd often has
 * neither npm's nor node's folder on PATH, and npm is a `#!/usr/bin/env node` script: with nvm or
 * an official Node install, node sits beside npm in `<prefix>/bin`.
 */
export function pathWithInstallerDir(installer: string, path: string | undefined, delimiter: string): string {
  const dir = dirname(installer);
  if (dir === "." || dir === "") return path ?? "";
  return path ? `${dir}${delimiter}${path}` : dir;
}
