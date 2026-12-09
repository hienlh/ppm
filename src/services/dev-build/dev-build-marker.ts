/**
 * Which dev build this copy of PPM is, read from the `dev-build.json` its package carries.
 * A release has no such file, and neither does a compiled binary (its package root is the
 * virtual `$bunfs`), so both read back null.
 */
import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { resolve } from "node:path";
import { DEV_BUILD_FILE, parseDevBuild, type DevBuild } from "../../shared/dev-build.ts";

/** The root of the package this code runs from (the folder holding its package.json). */
export const PACKAGE_ROOT = resolve(import.meta.dir, "../../..");

/**
 * Where `bun install -g` puts PPM: `$BUN_INSTALL_GLOBAL_DIR`, else `$BUN_INSTALL/install/global`,
 * else `~/.bun/install/global` (bun's own order). Not this code's own root: the first dev build is
 * installed by running the checkout's CLI, whose own root is the checkout.
 */
export function bunGlobalPackageRoot(env: NodeJS.ProcessEnv = process.env): string {
  const globalDir = env.BUN_INSTALL_GLOBAL_DIR
    || resolve(env.BUN_INSTALL || resolve(homedir(), ".bun"), "install", "global");
  return resolve(globalDir, "node_modules", "@hienlh", "ppm");
}

/** The marker at `packageRoot`, read from disk now; null for a release. */
export function readDevBuildMarker(packageRoot: string = PACKAGE_ROOT): DevBuild | null {
  try {
    return parseDevBuild(JSON.parse(readFileSync(resolve(packageRoot, DEV_BUILD_FILE), "utf-8")));
  } catch {
    return null;
  }
}

/** `version` in the package.json at `packageRoot`, read from disk now (not the imported copy). */
export function readPackageVersion(packageRoot: string = PACKAGE_ROOT): string | null {
  try {
    const v = JSON.parse(readFileSync(resolve(packageRoot, "package.json"), "utf-8")).version;
    return typeof v === "string" ? v : null;
  } catch {
    return null;
  }
}

/**
 * The dev build this process started as. Read once: `ppm upgrade --from-local` replaces the files
 * under a running server, which keeps running the code it loaded until the supervisor restarts it,
 * so it must keep reporting the build it actually runs.
 */
export const RUNNING_DEV_BUILD: DevBuild | null = readDevBuildMarker();
