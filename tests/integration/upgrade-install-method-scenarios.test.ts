/**
 * An upgrade lands in the copy that is running, whether npm or bun installed it.
 *
 * `ppm` runs under bun either way (`#!/usr/bin/env bun`), so before this the npm copy was taken
 * for a bun one, `bun install -g` put the new version in bun's global folder, and the npm copy the
 * systemd unit runs never moved. The npm case runs a stand-in npm for real, in a prefix laid out
 * the way `npm i -g` lays it out, and reads the version back from the copy PPM runs from.
 */
import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import "../../tests/test-setup.ts";
import { applyUpgrade, getInstallMethod } from "../../src/services/upgrade.service.ts";
import type { InstallLocation } from "../../src/services/upgrade-install-location.ts";

const OLD = "0.27.2";
const NEW = "0.27.3";
const newer = async () => ({ available: true, current: OLD, latest: NEW });
const win = process.platform === "win32";

let root: string;
beforeAll(() => { root = mkdtempSync(join(tmpdir(), "ppm-upgrade-layout-")); });
afterAll(() => { rmSync(root, { recursive: true, force: true }); });

function writePackage(dir: string, version: string): void {
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "package.json"), JSON.stringify({ name: "@hienlh/ppm", version }));
}

const versionAt = (dir: string) => JSON.parse(readFileSync(join(dir, "package.json"), "utf-8")).version;

/**
 * An npm prefix laid out the way `npm i -g` lays it out, in a folder whose name has a space (a
 * Windows user called "Games Room"), with a stand-in npm that does to the package what
 * `npm i -g @hienlh/ppm@V` does under `npm_config_prefix`, and records how it was called. With
 * `refuse`, it fails the way npm does on a prefix the user cannot write to.
 */
function npmMachine(name: string, opts: { refuse?: boolean } = {}) {
  const prefix = join(root, "Games Room", name);
  const packageRoot = win ? join(prefix, "node_modules", "@hienlh", "ppm") : join(prefix, "lib", "node_modules", "@hienlh", "ppm");
  writePackage(packageRoot, OLD);
  // The launcher npm -g writes, which is what marks this prefix as npm's.
  const launcher = win ? join(prefix, "ppm.cmd") : join(prefix, "bin", "ppm");
  mkdirSync(join(launcher, ".."), { recursive: true });
  writeFileSync(launcher, "");

  const record = join(prefix, "npm-call.json");
  const script = join(prefix, "fake-npm.ts");
  writeFileSync(script, `
    import { mkdirSync, writeFileSync } from "node:fs";
    import { join } from "node:path";
    const args = process.argv.slice(2);
    const prefix = process.env.npm_config_prefix ?? "";
    const path = Object.entries(process.env).find(([k]) => k.toUpperCase() === "PATH")?.[1] ?? "";
    writeFileSync(${JSON.stringify(record)}, JSON.stringify({ args, prefix, path }));
    if (${!!opts.refuse}) {
      console.error("npm warn deprecated something-old@1.0.0: no longer maintained");
      console.error("npm error code EACCES");
      console.error("npm error syscall mkdir");
      console.error("npm error path " + prefix);
      process.exit(243);
    }
    const version = args.at(-1).split("@").at(-1);
    const pkg = ${win} ? join(prefix, "node_modules", "@hienlh", "ppm") : join(prefix, "lib", "node_modules", "@hienlh", "ppm");
    mkdirSync(pkg, { recursive: true });
    writeFileSync(join(pkg, "package.json"), JSON.stringify({ name: "@hienlh/ppm", version }));
  `);
  const npm = win ? join(prefix, "npm.cmd") : join(prefix, "bin", "npm");
  if (win) writeFileSync(npm, `@"${process.execPath}" "${script}" %*\r\n`);
  else { writeFileSync(npm, `#!/bin/sh\nexec "${process.execPath}" "${script}" "$@"\n`); chmodSync(npm, 0o755); }

  const location: InstallLocation = {
    packageRoot,
    // Bun's global folder holds nothing: that is where the old code would have installed to.
    bunGlobalRoot: join(root, "bun-home", "install", "global", "node_modules", "@hienlh", "ppm"),
    execPath: process.execPath,
    compiled: false,
    platform: process.platform,
  };
  const call = () => JSON.parse(readFileSync(record, "utf-8")) as { args: string[]; prefix: string; path: string };
  return { prefix, packageRoot, npm, location, call };
}

describe("a machine where npm installed PPM", () => {
  it("upgrades the npm copy it runs from, with that prefix's own npm, in a path with a space", async () => {
    const m = npmMachine("npm-prefix");
    expect(getInstallMethod(m.location)).toBe("npm");

    const result = await applyUpgrade({ checkFn: newer, location: m.location });
    expect(result).toEqual({ success: true, newVersion: NEW });

    const call = m.call();
    // No path on the command line: cmd.exe splits a spaced .cmd path plus a spaced argument.
    expect(call.args).toEqual(["install", "-g", `@hienlh/ppm@${NEW}`]);
    expect(call.prefix).toBe(m.prefix);
    expect(call.path.split(win ? ";" : ":")[0]!.toLowerCase()).toBe(join(m.npm, "..").toLowerCase());
    expect(versionAt(m.packageRoot)).toBe(NEW);
  });

  it("says what to run by hand when npm may not write to the prefix", async () => {
    const m = npmMachine("root-owned", { refuse: true });
    const result = await applyUpgrade({ checkFn: newer, location: m.location });
    expect(result.success).toBe(false);
    // The error code survives the warnings npm prints before it.
    expect(result.error).toContain("EACCES");
    expect(result.error).toContain(`npm install -g @hienlh/ppm@${NEW}`);
    expect(result.error).toContain(m.prefix);
    expect(versionAt(m.packageRoot)).toBe(OLD);
  });
});

describe("a machine where bun installed PPM", () => {
  it("still upgrades with bun into bun's global folder, which is where it runs from", async () => {
    const packageRoot = join(root, "bun-home", "install", "global", "node_modules", "@hienlh", "ppm");
    writePackage(packageRoot, OLD);
    const location: InstallLocation = {
      packageRoot, bunGlobalRoot: packageRoot, execPath: process.execPath, compiled: false, platform: process.platform,
    };
    expect(getInstallMethod(location)).toBe("bun");

    // A real `bun install -g` would reach the registry and the user's own bun folder: stop at the
    // call, and do to the package what it does (put the new version in bun's global folder).
    let spawned: { cmd: string[]; env?: Record<string, string | undefined> } | undefined;
    const spawnFn = ((opts: { cmd: string[]; env?: Record<string, string | undefined> }) => {
      spawned = opts;
      writePackage(packageRoot, NEW);
      return { exited: Promise.resolve(0), stderr: null };
    }) as unknown as typeof Bun.spawn;

    const result = await applyUpgrade({ checkFn: newer, location, spawnFn });
    expect(result).toEqual({ success: true, newVersion: NEW });
    expect(versionAt(packageRoot)).toBe(NEW);
    expect(spawned?.cmd).toEqual([process.execPath, "install", "-g", "--no-cache", `@hienlh/ppm@${NEW}`]);
    expect(spawned?.env?.npm_config_prefix).toBeUndefined();
  });
});
