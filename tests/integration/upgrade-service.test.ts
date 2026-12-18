/**
 * Integration tests for the auto-upgrade feature.
 *
 * Tests:
 * - compareSemver — edge cases including pre-release, partial, invalid
 * - getInstallMethod — detects bun in current test env
 * - checkForUpdate — real npm registry fetch
 * - signalSupervisorUpgrade — with fake status.json in isolated dir
 * - GET /api/upgrade — status endpoint returns version + install method
 * - POST /api/upgrade/apply — guarded by concurrency, binary detection
 */
import { describe, it, expect, beforeAll, afterAll } from "bun:test";
import { resolve } from "node:path";
import { tmpdir } from "node:os";
import { mkdirSync, writeFileSync, existsSync, rmSync } from "node:fs";
import "../../tests/test-setup.ts";

import type { InstallLocation } from "../../src/services/upgrade-install-location.ts";
import {
  compareSemver,
  getInstallMethod,
  checkForUpdate,
  applyUpgrade,
  buildUpgradeCommand,
  createLatestVersionCheck,
} from "../../src/services/upgrade.service.ts";
import { app } from "../../src/server/index.ts";

// ─── Isolated PPM_HOME for signalSupervisorUpgrade tests ────────────────
const TEST_PPM_DIR = resolve(tmpdir(), `ppm-test-upgrade-${process.pid}`);

beforeAll(() => {
  mkdirSync(TEST_PPM_DIR, { recursive: true });
});

afterAll(() => {
  try { rmSync(TEST_PPM_DIR, { recursive: true, force: true }); } catch {}
});

async function req(path: string, init?: RequestInit) {
  return app.request(new Request(`http://localhost${path}`, init));
}

// ─── compareSemver ──────────────────────────────────────────────────────

describe("compareSemver", () => {
  it("returns 0 for equal versions", () => {
    expect(compareSemver("1.2.3", "1.2.3")).toBe(0);
  });

  it("returns -1 when a < b", () => {
    expect(compareSemver("0.8.52", "0.8.53")).toBe(-1);
    expect(compareSemver("0.8.53", "0.9.0")).toBe(-1);
    expect(compareSemver("0.9.99", "1.0.0")).toBe(-1);
  });

  it("returns 1 when a > b", () => {
    expect(compareSemver("0.8.53", "0.8.52")).toBe(1);
    expect(compareSemver("1.0.0", "0.99.99")).toBe(1);
  });

  it("orders a prerelease below its release (beta machines must be offered the stable)", () => {
    expect(compareSemver("1.0.0-beta.1", "1.0.0")).toBe(-1);
    expect(compareSemver("0.27.0-beta.2", "0.27.0-beta.10")).toBe(-1);
    expect(compareSemver("1.0.0-alpha", "1.0.1")).toBe(-1);
    expect(compareSemver("2.0.0-rc.1", "1.9.9")).toBe(1);
  });

  it("handles partial versions (missing patch)", () => {
    // "1.0" → [1, 0, NaN] → NaN ?? 0 → 0, effectively "1.0.0"
    expect(compareSemver("1.0", "1.0.0")).toBe(0);
  });

  it("handles major-only version", () => {
    expect(compareSemver("2", "1.9.9")).toBe(1);
  });
});

// ─── getInstallMethod ───────────────────────────────────────────────────

describe("getInstallMethod", () => {
  it("detects bun or npm in test environment", () => {
    const method = getInstallMethod();
    // In test env running via `bun test`, execPath contains "bun"
    expect(["bun", "npm", "binary"]).toContain(method);
    if (process.execPath.includes("bun")) {
      expect(method).toBe("bun");
    }
  });
});

// ─── checkForUpdate (real network) ──────────────────────────────────────

describe("checkForUpdate", () => {
  it("returns current version and latest from registry", async () => {
    const result = await checkForUpdate();
    expect(result.current).toMatch(/^\d+\.\d+\.\d+/);
    // latest is either a version string or null (if registry unreachable)
    if (result.latest) {
      expect(result.latest).toMatch(/^\d+\.\d+\.\d+/);
    }
    expect(typeof result.available).toBe("boolean");
    expect(result.channel).toBe("stable");
  });
});

// ─── checkForUpdate per channel (registry answer injected) ──────────────

describe("checkForUpdate channels", () => {
  const registry = (tags: Record<string, string>) =>
    (async () => new Response(JSON.stringify(tags), { status: 200 })) as unknown as typeof fetch;
  // Far ahead of any real version, so `available` is decided by the channel alone.
  const BETA = "999.0.0-beta.1";
  const STABLE = "998.0.0";

  it("never offers a stable machine the beta on next", async () => {
    const r = await checkForUpdate({ channel: "stable", fetchFn: registry({ latest: STABLE, next: BETA }) });
    expect(r).toMatchObject({ latest: STABLE, available: true, channel: "stable" });
  });

  it("offers a beta machine next while it is ahead of latest", async () => {
    const r = await checkForUpdate({ channel: "beta", fetchFn: registry({ latest: STABLE, next: BETA }) });
    expect(r).toMatchObject({ latest: BETA, available: true, channel: "beta" });
  });

  it("offers a beta machine latest once the stable has passed next", async () => {
    const r = await checkForUpdate({ channel: "beta", fetchFn: registry({ latest: "999.0.0", next: BETA }) });
    expect(r.latest).toBe("999.0.0");
  });

  it("reports no update when the registry answers without a latest tag", async () => {
    const r = await checkForUpdate({ channel: "beta", fetchFn: registry({ next: BETA }) });
    expect(r).toMatchObject({ latest: null, available: false });
  });

  it("reads the channel from the database when none is passed", async () => {
    const { setConfigValue } = await import("../../src/services/db.service.ts");
    setConfigValue("update_channel", JSON.stringify("beta"));
    try {
      const r = await checkForUpdate({ fetchFn: registry({ latest: STABLE, next: BETA }) });
      expect(r).toMatchObject({ channel: "beta", latest: BETA });
    } finally {
      setConfigValue("update_channel", JSON.stringify("stable"));
    }
  });
});

// ─── buildUpgradeCommand (pure) ─────────────────────────────────────────

describe("buildUpgradeCommand", () => {
  it("bun uses the running runtime path and bypasses the stale manifest cache", () => {
    const cmd = buildUpgradeCommand("bun", "@hienlh/ppm@9.9.9");
    expect(cmd).toEqual([process.execPath, "install", "-g", "--no-cache", "@hienlh/ppm@9.9.9"]);
  });
  it("npm resolves an npm bin and installs globally", () => {
    const cmd = buildUpgradeCommand("npm", "@hienlh/ppm@9.9.9");
    expect(cmd.slice(1)).toEqual(["install", "-g", "@hienlh/ppm@9.9.9"]);
    expect(cmd[0]).toMatch(/npm/);
  });
});

// ─── applyUpgrade regression (bun/npm path — spawn mocked via DI) ────────
// Locks the existing global-install behavior so the binary-dispatch refactor
// can't silently regress it. getInstallMethod() returns "bun" under `bun test`.

const found = (version: string) => ({ state: "found", version }) as const;

describe("applyUpgrade regression (bun/npm)", () => {
  const okSpawn = (() => ({ exited: Promise.resolve(0), stderr: null })) as unknown as typeof Bun.spawn;

  it("happy path returns success + new version, does not spawn a real install", async () => {
    let spawnedCmd: string[] | undefined;
    const spy = ((args: { cmd: string[] }) => {
      spawnedCmd = args.cmd;
      return { exited: Promise.resolve(0), stderr: null };
    }) as unknown as typeof Bun.spawn;
    const res = await applyUpgrade({
      checkFn: async () => ({ available: true, current: "1.0.0", latest: "9.9.9" }),
      spawnFn: spy,
      readInstalled: () => found("9.9.9"),
    });
    expect(res).toEqual({ success: true, newVersion: "9.9.9" });
    expect(spawnedCmd).toEqual([process.execPath, "install", "-g", "--no-cache", "@hienlh/ppm@9.9.9"]);
  });

  it("fails with 'install skipped' when the install exits 0 but the version did not change", async () => {
    // bun skips a package whose `os` leaves this machine out and still exits 0.
    let spawned = 0;
    const spy = (() => { spawned++; return { exited: Promise.resolve(0), stderr: null }; }) as unknown as typeof Bun.spawn;
    const res = await applyUpgrade({
      checkFn: async () => ({ available: true, current: "1.0.0", latest: "9.9.9" }),
      spawnFn: spy,
      readInstalled: () => found("1.0.0"),
    });
    expect(spawned).toBe(1);
    expect(res.success).toBe(false);
    expect(res.newVersion).toBeUndefined();
    expect(res.error).toMatch(/Install skipped.*v1\.0\.0.*not v9\.9\.9/);
  });

  it("reads the version from bun's global root for bun and from the package root for npm", async () => {
    const asked: string[] = [];
    const base = {
      checkFn: async () => ({ available: true, current: "1.0.0", latest: "9.9.9" }),
      spawnFn: okSpawn,
      readInstalled: (root: string) => { asked.push(root); return found("9.9.9"); },
    };
    const loc = (packageRoot: string): InstallLocation => ({
      packageRoot, bunGlobalRoot: "/bun/global/@hienlh/ppm", execPath: "/usr/bin/bun", compiled: false, platform: "linux",
    });
    await applyUpgrade({ ...base, location: loc("/bun/global/@hienlh/ppm") });
    await applyUpgrade({ ...base, location: loc("/usr/lib/node" + "_modules/@hienlh/ppm") });
    expect(asked).toEqual(["/bun/global/@hienlh/ppm", "/usr/lib/node" + "_modules/@hienlh/ppm"]);
  });

  it("takes an unreadable installed package.json as installed rather than failing the upgrade", async () => {
    const res = await applyUpgrade({
      checkFn: async () => ({ available: true, current: "1.0.0", latest: "9.9.9" }),
      spawnFn: okSpawn,
      readInstalled: () => ({ state: "unreadable" }),
    });
    expect(res).toEqual({ success: true, newVersion: "9.9.9" });
  });

  it("fails when the install exits 0 and leaves no package at all", async () => {
    const res = await applyUpgrade({
      checkFn: async () => ({ available: true, current: "1.0.0", latest: "9.9.9" }),
      spawnFn: okSpawn,
      readInstalled: () => ({ state: "missing" }),
    });
    expect(res.success).toBe(false);
    expect(res.error).toMatch(/Install skipped.*no package at/);
  });

  it("ignores build metadata when comparing the installed version with the target", async () => {
    const res = await applyUpgrade({
      checkFn: async () => ({ available: true, current: "1.0.0", latest: "9.9.9" }),
      spawnFn: okSpawn,
      readInstalled: () => found("9.9.9+sha.abc"),
    });
    expect(res.success).toBe(true);
  });

  describe("the platform package", () => {
    const here = `@hienlh/ppm-${process.platform}-${process.arch}`;
    const dirs: string[] = [];
    afterAll(() => { for (const d of dirs) rmSync(d, { recursive: true, force: true }); });

    /** An install folder `<tmp>/<scope>/ppm` whose package.json pins this machine's platform package. */
    function install(place: "nested" | "beside" | "none") {
      const base = resolve(tmpdir(), `ppm-platform-pkg-${process.pid}-${dirs.length}`);
      dirs.push(base);
      const root = resolve(base, "lib", "node" + "_modules", "@hienlh", "ppm");
      mkdirSync(root, { recursive: true });
      writeFileSync(resolve(root, "package.json"), JSON.stringify({ name: "@hienlh/ppm", version: "9.9.9", optionalDependencies: { [here]: "9.9.9" } }));
      const folder = here.split("/")[1]!;
      const pkgDir = place === "nested" ? resolve(root, "node" + "_modules", "@hienlh", folder) : resolve(root, "..", folder);
      if (place !== "none") { mkdirSync(pkgDir, { recursive: true }); writeFileSync(resolve(pkgDir, "package.json"), "{}"); }
      return root;
    }
    const upgrade = (root: string) => applyUpgrade({
      checkFn: async () => ({ available: true, current: "1.0.0", latest: "9.9.9" }),
      spawnFn: okSpawn,
      location: { packageRoot: root, bunGlobalRoot: root, execPath: "/usr/bin/bun", compiled: false, platform: process.platform },
    });

    it("fails when the main package landed but this machine's platform package did not", async () => {
      const res = await upgrade(install("none"));
      expect(res.success).toBe(false);
      expect(res.error).toContain(here);
    });

    it("passes when npm nested it under the main package", async () => {
      expect((await upgrade(install("nested"))).success).toBe(true);
    });

    it("passes when bun put it beside the main package", async () => {
      expect((await upgrade(install("beside"))).success).toBe(true);
    });
  });

  it("holds the in-progress flag while it checks, so a second Apply press is refused", async () => {
    let releaseCheck!: () => void;
    const slowCheck = () => new Promise<{ available: boolean; current: string; latest: string }>((r) => {
      releaseCheck = () => r({ available: true, current: "1.0.0", latest: "9.9.9" });
    });
    const p1 = applyUpgrade({ checkFn: slowCheck, spawnFn: okSpawn, readInstalled: () => found("9.9.9") });
    await new Promise((r) => setTimeout(r, 20));
    const r2 = await applyUpgrade({ checkFn: async () => ({ available: true, current: "1.0.0", latest: "9.9.9" }), spawnFn: okSpawn, readInstalled: () => found("9.9.9") });
    expect(r2.error).toMatch(/in progress/);
    releaseCheck();
    expect((await p1).success).toBe(true);
  });

  it("clears the in-progress flag when the check finds nothing to install", async () => {
    const none = { checkFn: async () => ({ available: false, current: "1.0.0", latest: null }), spawnFn: okSpawn };
    expect((await applyUpgrade(none)).error).toMatch(/latest/);
    expect((await applyUpgrade(none)).error).toMatch(/latest/); // not "in progress"
  });

  it("returns 'already on latest' when no update available", async () => {
    const res = await applyUpgrade({
      checkFn: async () => ({ available: false, current: "9.9.9", latest: "9.9.9" }),
      spawnFn: okSpawn,
    });
    expect(res.success).toBe(false);
    expect(res.error).toMatch(/latest/);
  });

  it("second concurrent call is rejected while one is in progress", async () => {
    let release!: (n: number) => void;
    const slow = (() => ({ exited: new Promise<number>((r) => { release = r; }), stderr: null })) as unknown as typeof Bun.spawn;
    const p1 = applyUpgrade({
      checkFn: async () => ({ available: true, current: "1.0.0", latest: "9.9.9" }),
      spawnFn: slow,
      readInstalled: () => found("9.9.9"),
    });
    await new Promise((r) => setTimeout(r, 20)); // let p1 set the in-progress flag + start the slow spawn
    const r2 = await applyUpgrade({
      checkFn: async () => ({ available: true, current: "1.0.0", latest: "9.9.9" }),
      spawnFn: okSpawn,
      readInstalled: () => found("9.9.9"),
    });
    expect(r2.success).toBe(false);
    expect(r2.error).toMatch(/in progress/);
    release(0);
    expect((await p1).success).toBe(true);
  });
});

// ─── createLatestVersionCheck ───────────────────────────────────────────

describe("createLatestVersionCheck", () => {
  const result = (latest: string | null) => ({ available: !!latest, current: "1.0.0", latest });

  it("serves repeat calls from cache within the TTL", async () => {
    let calls = 0;
    const check = createLatestVersionCheck(async () => { calls++; return result("1.2.3"); }, 60_000);
    expect(await check()).toBe("1.2.3");
    expect(await check()).toBe("1.2.3");
    expect(calls).toBe(1);
  });

  it("bypasses a live cache entry when the caller forces a check", async () => {
    let calls = 0;
    let latest = "1.2.3";
    const check = createLatestVersionCheck(async () => { calls++; return result(latest); }, 60_000);
    expect(await check()).toBe("1.2.3");
    latest = "1.2.4"; // published moments after the cached answer was taken
    expect(await check({ force: true })).toBe("1.2.4");
    expect(calls).toBe(2);
  });

  it("re-checks once the TTL expires", async () => {
    let calls = 0;
    const check = createLatestVersionCheck(async () => { calls++; return result("1.2.3"); }, 0);
    await check();
    await check();
    expect(calls).toBe(2);
  });

  it("dedupes concurrent callers into one request", async () => {
    let calls = 0;
    const check = createLatestVersionCheck(async () => {
      calls++;
      await new Promise((r) => setTimeout(r, 10));
      return result("1.2.3");
    }, 60_000);
    expect(await Promise.all([check(), check(), check()])).toEqual(["1.2.3", "1.2.3", "1.2.3"]);
    expect(calls).toBe(1);
  });

  it("keeps the last good answer when the registry becomes unreachable", async () => {
    let latest: string | null = "1.2.3";
    const check = createLatestVersionCheck(async () => result(latest), 0);
    expect(await check()).toBe("1.2.3");
    latest = null; // offline — checkForUpdate reports latest:null
    expect(await check()).toBe("1.2.3");
  });

  it("does not keep an older offer once the registry says the newest is not installable here", async () => {
    // A failed check keeps the last good version; "not installable here" is an answer, not a failure.
    let answer: { latest: string | null; notOffered?: { version: string; reason: string } } = { latest: "0.27.5" };
    const get = createLatestVersionCheck(async () => answer, 0);
    expect(await get()).toBe("0.27.5");
    answer = { latest: null, notOffered: { version: "0.28.0", reason: "v0.28.0 has no build for win32-x64 yet" } };
    expect(await get()).toBeNull();
    answer = { latest: null }; // a plain failure afterwards has nothing left to keep
    expect(await get()).toBeNull();
  });

  it("returns null when the first check fails", async () => {
    const check = createLatestVersionCheck(async () => result(null), 60_000);
    expect(await check()).toBeNull();
  });

  it("throttles retries after a failure instead of refetching every call", async () => {
    let calls = 0;
    const check = createLatestVersionCheck(async () => { calls++; return result(null); }, 60_000);
    await check();
    await check();
    expect(calls).toBe(1);
  });

  it("never answers one channel from the other's cache", async () => {
    const asked: (string | undefined)[] = [];
    const check = createLatestVersionCheck(async (o) => {
      asked.push(o?.channel);
      return result(o?.channel === "beta" ? "2.0.0-beta.1" : "1.9.0");
    }, 60_000);
    expect(await check({ channel: "stable" })).toBe("1.9.0");
    expect(await check({ channel: "beta" })).toBe("2.0.0-beta.1");
    expect(await check({ channel: "stable" })).toBe("1.9.0");
    expect(asked).toEqual(["stable", "beta", "stable"]);
  });

  it("does not keep a beta answer as the stable channel's last good one", async () => {
    let online = true;
    const check = createLatestVersionCheck(async (o) => result(online ? (o?.channel === "beta" ? "2.0.0-beta.1" : "1.9.0") : null), 0);
    expect(await check({ channel: "beta" })).toBe("2.0.0-beta.1");
    online = false;
    expect(await check({ channel: "stable" })).toBeNull();
  });
});

// ─── API: GET /api/upgrade ──────────────────────────────────────────────

describe("GET /api/upgrade", () => {
  it("returns current version and install method", async () => {
    const res = await req("/api/upgrade");
    expect(res.status).toBe(200);
    const json = (await res.json()) as any;
    expect(json.ok).toBe(true);
    expect(json.data.currentVersion).toMatch(/^\d+\.\d+\.\d+/);
    expect(["bun", "npm", "binary"]).toContain(json.data.installMethod);
    // availableVersion can be null or string
    expect(json.data).toHaveProperty("availableVersion");
  });
});
