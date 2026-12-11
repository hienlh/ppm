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

describe("a machine where npm installed PPM", () => {
  it("upgrades the npm copy it runs from, with that prefix's own npm", async () => {
    const prefix = join(root, "npm-prefix");
    const packageRoot = win ? join(prefix, "node_modules", "@hienlh", "ppm") : join(prefix, "lib", "node_modules", "@hienlh", "ppm");
    writePackage(packageRoot, OLD);
    // Bun's global folder holds nothing: that is where the old code would have installed to.
    const bunGlobalRoot = join(root, "bun-home", "install", "global", "node_modules", "@hienlh", "ppm");

    // The stand-in npm: does what `npm i -g --prefix P @hienlh/ppm@V` does to the package, and
    // records how it was called.
    const record = join(root, "npm-call.json");
    const script = join(root, "fake-npm.ts");
    writeFileSync(script, `
      import { mkdirSync, writeFileSync } from "node:fs";
      import { join } from "node:path";
      const args = process.argv.slice(2);
      const prefix = args[args.indexOf("--prefix") + 1];
      const version = args.at(-1).split("@").at(-1);
      const pkg = ${win} ? join(prefix, "node_modules", "@hienlh", "ppm") : join(prefix, "lib", "node_modules", "@hienlh", "ppm");
      mkdirSync(pkg, { recursive: true });
      writeFileSync(join(pkg, "package.json"), JSON.stringify({ name: "@hienlh/ppm", version }));
      const path = Object.entries(process.env).find(([k]) => k.toUpperCase() === "PATH")?.[1] ?? "";
      writeFileSync(${JSON.stringify(record)}, JSON.stringify({ args, path }));
    `);
    const npm = win ? join(prefix, "npm.cmd") : join(prefix, "bin", "npm");
    mkdirSync(join(npm, ".."), { recursive: true });
    if (win) writeFileSync(npm, `@"${process.execPath}" "${script}" %*\r\n`);
    else { writeFileSync(npm, `#!/bin/sh\nexec "${process.execPath}" "${script}" "$@"\n`); chmodSync(npm, 0o755); }

    const location: InstallLocation = {
      packageRoot, bunGlobalRoot, execPath: process.execPath, compiled: false, platform: process.platform,
    };
    expect(getInstallMethod(location)).toBe("npm");

    const result = await applyUpgrade({ checkFn: newer, location });
    expect(result).toEqual({ success: true, newVersion: NEW });

    const call = JSON.parse(readFileSync(record, "utf-8")) as { args: string[]; path: string };
    expect(call.args).toEqual(["install", "-g", "--prefix", prefix, `@hienlh/ppm@${NEW}`]);
    expect(call.path.split(win ? ";" : ":")[0]!.toLowerCase()).toBe(join(npm, "..").toLowerCase());
    expect(versionAt(packageRoot)).toBe(NEW);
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

    // A real `bun install -g` would reach the registry and the user's own bun folder: stop at the call.
    let spawned: { cmd: string[]; env?: Record<string, string | undefined> } | undefined;
    const spawnFn = ((opts: { cmd: string[]; env?: Record<string, string | undefined> }) => {
      spawned = opts;
      return { exited: Promise.resolve(0), stderr: null };
    }) as unknown as typeof Bun.spawn;

    const result = await applyUpgrade({ checkFn: newer, location, spawnFn });
    expect(result).toEqual({ success: true, newVersion: NEW });
    expect(spawned?.cmd).toEqual([process.execPath, "install", "-g", "--no-cache", `@hienlh/ppm@${NEW}`]);
    expect(spawned?.env).toBeDefined();
  });
});
