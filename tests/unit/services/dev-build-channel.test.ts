import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { resolve } from "node:path";
import { DEV_BUILD_FILE, parseDevBuild, shortCommit, type DevBuild } from "../../../src/shared/dev-build.ts";
import {
  DEV_BUILDS_DIR, installFromLocal, pruneDevTarballs, readCheckoutSchemaVersion, rollbackToRelease,
  type DevChannelEnv, type Runner,
} from "../../../src/services/dev-build/dev-build-install.ts";
import {
  nextDevChannelState, readDevChannelState, writeDevChannelState,
} from "../../../src/services/dev-build/dev-channel-state.ts";
import { bunGlobalPackageRoot, readDevBuildMarker } from "../../../src/services/dev-build/dev-build-marker.ts";

const COMMIT = "b511919e6a1b2c3d4e5f60718293a4b5c6d7e8f9";

let root: string;
let ppmDir: string;
let checkout: string;
let pkgRoot: string;

function marker(overrides: Partial<DevBuild> = {}): DevBuild {
  return { commit: COMMIT, branch: "main", builtAt: "2026-12-09T01:00:00.000Z", baseVersion: "0.27.0-beta.4", schemaVersion: 90, ...overrides };
}

/** A fake runner: answers git, records every command, and plays the part of `bun pm pack` and `bun install -g`. */
function fakeRunner(opts: {
  dirty?: string;
  failStep?: string;
  /** What `bun install -g` leaves at the package root. */
  onInstall?: (target: string) => void;
} = {}) {
  const calls: { cmd: string[]; cwd?: string; markerPresent?: boolean }[] = [];
  const run: Runner = async (cmd, o) => {
    const line = cmd.join(" ");
    const entry: { cmd: string[]; cwd?: string; markerPresent?: boolean } = { cmd, cwd: o.cwd };
    calls.push(entry);
    if (opts.failStep && line.includes(opts.failStep)) return { code: 1, stdout: "", stderr: "boom" };
    if (cmd[0] === "git") {
      if (cmd.includes("--abbrev-ref")) return { code: 0, stdout: "main\n", stderr: "" };
      if (cmd.includes("rev-parse")) return { code: 0, stdout: `${COMMIT}\n`, stderr: "" };
      if (cmd.includes("status")) return { code: 0, stdout: opts.dirty ?? "", stderr: "" };
    }
    if (line.includes(" pm pack ")) {
      entry.markerPresent = existsSync(resolve(o.cwd!, DEV_BUILD_FILE));
      expect(cmd).not.toContain("--destination");
      writeFileSync(cmd[cmd.indexOf("--filename") + 1]!, "tgz");
    }
    if (line.includes(" install -g ")) opts.onInstall?.(cmd[cmd.length - 1]!);
    return { code: 0, stdout: "", stderr: "" };
  };
  return { run, calls };
}

function env(run: Runner, overrides: Partial<DevChannelEnv> = {}): DevChannelEnv {
  return {
    ppmDir, installRoot: pkgRoot, bunPath: "bun", bunVersion: "1.4.4", platform: "win32", installMethod: "bun",
    run, say: () => {}, ...overrides,
  };
}

beforeEach(() => {
  root = mkdtempSync(resolve(tmpdir(), "ppm-dev-channel-"));
  ppmDir = resolve(root, "ppm");
  checkout = resolve(root, "checkout");
  pkgRoot = resolve(root, "global", "ppm");
  for (const d of [ppmDir, resolve(checkout, "node_modules"), resolve(checkout, "src/services"), resolve(pkgRoot, "src/services")]) {
    mkdirSync(d, { recursive: true });
  }
  writeFileSync(resolve(checkout, "package.json"), JSON.stringify({ name: "@hienlh/ppm", version: "0.27.0-beta.4" }));
  writeFileSync(resolve(checkout, "src/services/db.service.ts"), "export const CURRENT_SCHEMA_VERSION = 92;\n");
  writeFileSync(resolve(pkgRoot, "package.json"), JSON.stringify({ name: "@hienlh/ppm", version: "0.27.0-beta.4" }));
  writeFileSync(resolve(pkgRoot, "src/services/db.service.ts"), "export const CURRENT_SCHEMA_VERSION = 90;\n");
});

afterEach(() => rmSync(root, { recursive: true, force: true }));

describe("parseDevBuild", () => {
  test("reads a marker back and shortens its commit", () => {
    const parsed = parseDevBuild(marker());
    expect(parsed).toEqual(marker());
    expect(shortCommit(parsed!)).toBe("b511919e6");
  });

  test("refuses anything that is not a marker", () => {
    expect(parseDevBuild(null)).toBeNull();
    expect(parseDevBuild({ ...marker(), commit: "../../etc" })).toBeNull();
    expect(parseDevBuild({ ...marker(), builtAt: "yesterday" })).toBeNull();
    expect(parseDevBuild({ ...marker(), baseVersion: "" })).toBeNull();
    expect(parseDevBuild({ ...marker(), schemaVersion: "90" })?.schemaVersion).toBeNull();
  });
});

describe("nextDevChannelState", () => {
  const now = new Date("2026-12-09T01:00:00Z");
  test("a release running now is what to come back to", () => {
    expect(nextDevChannelState(null, { version: "0.27.0-beta.4", isDevBuild: false, schemaVersion: 90 }, now))
      .toEqual({ rollbackVersion: "0.27.0-beta.4", rollbackSchemaVersion: 90, since: now.toISOString(), maxDevSchemaVersion: null });
  });

  test("a dev build running now keeps the release recorded before it", () => {
    const kept = { rollbackVersion: "0.26.39", rollbackSchemaVersion: 88, since: "x", maxDevSchemaVersion: 91 };
    expect(nextDevChannelState(kept, { version: "0.27.0-beta.4", isDevBuild: true, schemaVersion: 92 }, now)).toBe(kept);
    expect(nextDevChannelState(null, { version: "0.27.0-beta.4", isDevBuild: true, schemaVersion: 92 }, now)).toBeNull();
  });
});

describe("installFromLocal", () => {
  const installsMarker = () => (tgz: string) => {
    expect(tgz.endsWith(".tgz")).toBe(true);
    writeFileSync(resolve(pkgRoot, DEV_BUILD_FILE), JSON.stringify(marker()));
  };

  test("builds, packs with the marker, records the release, installs, and leaves the checkout clean", async () => {
    const { run, calls } = fakeRunner({ onInstall: installsMarker() });
    const r = await installFromLocal(checkout, env(run));
    expect(r.ok).toBe(true);
    if (!r.ok) return;
    expect(r.value.build.commit).toBe(COMMIT);
    expect(r.value.build.schemaVersion).toBe(92);
    expect(r.value.notes).toEqual([]);

    const lines = calls.map((c) => c.cmd.slice(1).join(" "));
    // Dependencies are present (a link, maybe): never reinstalled.
    expect(lines.some((l) => l.startsWith("install --frozen-lockfile"))).toBe(false);
    const order = ["run build:web", "scripts/copy-monaco.ts", "scripts/precompress-web.ts", "pm pack", "install -g --no-cache"];
    const at = order.map((o) => lines.findIndex((l) => l.startsWith(o)));
    expect(at.every((i) => i >= 0)).toBe(true);
    expect([...at].sort((a, b) => a - b)).toEqual(at);

    expect(calls.find((c) => c.cmd.includes("pack"))?.markerPresent).toBe(true);
    expect(existsSync(resolve(checkout, DEV_BUILD_FILE))).toBe(false);
    expect(readDevChannelState(ppmDir)).toMatchObject({ rollbackVersion: "0.27.0-beta.4", rollbackSchemaVersion: 90, maxDevSchemaVersion: 92 });
    expect(existsSync(resolve(ppmDir, DEV_BUILDS_DIR, ".lock"))).toBe(false);
    expect(readdirSync(resolve(ppmDir, DEV_BUILDS_DIR)).filter((f) => f.endsWith(".tgz"))).toHaveLength(1);
  });

  test("a second dev build keeps the release recorded by the first", async () => {
    writeFileSync(resolve(pkgRoot, DEV_BUILD_FILE), JSON.stringify(marker({ commit: "aaaaaaaaaaaa" })));
    writeDevChannelState(ppmDir, { rollbackVersion: "0.26.39", rollbackSchemaVersion: 88, since: "x", maxDevSchemaVersion: 94 });
    const { run } = fakeRunner({ onInstall: installsMarker() });
    const r = await installFromLocal(checkout, env(run));
    expect(r.ok).toBe(true);
    expect(readDevChannelState(ppmDir)).toMatchObject({ rollbackVersion: "0.26.39", maxDevSchemaVersion: 94 });
    // The database is already at v94 from an earlier build; this one knows v92.
    expect(r.ok && r.value.notes.join(" ")).toContain("schema v94");
  });

  test("refuses while another dev-channel command holds the lock, and takes over a dead one's", async () => {
    mkdirSync(resolve(ppmDir, DEV_BUILDS_DIR), { recursive: true });
    const lock = resolve(ppmDir, DEV_BUILDS_DIR, ".lock");
    const holder = Bun.spawn({ cmd: [process.execPath, "-e", "setTimeout(() => {}, 20000)"] });
    try {
      writeFileSync(lock, String(holder.pid));
      const { run, calls } = fakeRunner({ onInstall: installsMarker() });
      const r = await installFromLocal(checkout, env(run));
      expect(r.ok ? "" : r.error).toContain(`pid ${holder.pid}`);
      expect(calls).toHaveLength(0);
      expect(existsSync(lock)).toBe(true);
    } finally {
      holder.kill();
      await holder.exited;
    }
    const { run } = fakeRunner({ onInstall: installsMarker() });
    expect((await installFromLocal(checkout, env(run))).ok).toBe(true);
  });

  test("installs dependencies only when the checkout has none", async () => {
    rmSync(resolve(checkout, "node_modules"), { recursive: true });
    const { run, calls } = fakeRunner({ onInstall: installsMarker() });
    await installFromLocal(checkout, env(run));
    expect(calls.some((c) => c.cmd.join(" ") === "bun install --frozen-lockfile")).toBe(true);
  });

  test("a failed build installs nothing and records nothing", async () => {
    const { run, calls } = fakeRunner({ failStep: "build:web" });
    const r = await installFromLocal(checkout, env(run));
    expect(r.ok).toBe(false);
    expect(calls.some((c) => c.cmd.includes("-g"))).toBe(false);
    expect(readDevChannelState(ppmDir)).toBeNull();
  });

  test("refuses a checkout with uncommitted tracked changes", async () => {
    const { run, calls } = fakeRunner({ dirty: " M src/index.ts\n" });
    const r = await installFromLocal(checkout, env(run));
    expect(r.ok ? "" : r.error).toContain("uncommitted");
    expect(calls.some((c) => c.cmd.includes("build:web"))).toBe(false);
  });

  test("refuses what is not a PPM checkout, the installed package itself, a missing install, and non-bun installs", async () => {
    const { run } = fakeRunner();
    writeFileSync(resolve(checkout, "package.json"), JSON.stringify({ name: "other", version: "1.0.0" }));
    expect((await installFromLocal(checkout, env(run))).ok).toBe(false);
    expect((await installFromLocal(pkgRoot, env(run))).ok).toBe(false);
    writeFileSync(resolve(checkout, "package.json"), JSON.stringify({ name: "@hienlh/ppm", version: "0.27.0-beta.4" }));
    const missing = await installFromLocal(checkout, env(run, { installRoot: resolve(root, "no-install") }));
    expect(missing.ok ? "" : missing.error).toContain("no bun global install");
    const binary = await installFromLocal(checkout, env(run, { installMethod: "binary" }));
    expect(binary.ok ? "" : binary.error).toContain("bun install -g");
  });

  test("refuses a Bun that leaks on Windows", async () => {
    const { run, calls } = fakeRunner();
    const r = await installFromLocal(checkout, env(run, { bunVersion: "1.3.12" }));
    expect(r.ok ? "" : r.error).toContain("Bun 1.3.12");
    expect(calls).toHaveLength(0);
  });

  test("says so when the install did not land where this ppm runs from", async () => {
    const { run } = fakeRunner();
    const r = await installFromLocal(checkout, env(run));
    expect(r.ok ? "" : r.error).toContain("does not carry the new build's marker");
  });
});

describe("rollbackToRelease", () => {
  const installsRelease = (version: string) => (target: string) => {
    expect(target).toBe(`@hienlh/ppm@${version}`);
    rmSync(resolve(pkgRoot, DEV_BUILD_FILE), { force: true });
    writeFileSync(resolve(pkgRoot, "package.json"), JSON.stringify({ name: "@hienlh/ppm", version }));
  };

  test("reinstalls the recorded release, notes a newer schema, and forgets the dev channel", async () => {
    writeFileSync(resolve(pkgRoot, DEV_BUILD_FILE), JSON.stringify(marker({ schemaVersion: 92 })));
    writeDevChannelState(ppmDir, { rollbackVersion: "0.27.0-beta.4", rollbackSchemaVersion: 90, since: "x", maxDevSchemaVersion: null });
    mkdirSync(resolve(ppmDir, DEV_BUILDS_DIR));
    writeFileSync(resolve(ppmDir, DEV_BUILDS_DIR, "ppm-dev-b511919e6-1.tgz"), "tgz");
    const { run, calls } = fakeRunner({ onInstall: installsRelease("0.27.0-beta.4") });

    const r = await rollbackToRelease(undefined, env(run));
    // The dev build carries the same version, so only a forced install replaces its files.
    expect(calls.find((c) => c.cmd.includes("-g"))?.cmd).toContain("--force");
    expect(r.ok).toBe(true);
    if (!r.ok) return;
    expect(r.value.version).toBe("0.27.0-beta.4");
    expect(r.value.schemaNote).toContain("schema v92");
    expect(r.value.schemaNote).toContain("v91–v92");
    expect(readDevChannelState(ppmDir)).toBeNull();
    expect(readdirSync(resolve(ppmDir, DEV_BUILDS_DIR))).toHaveLength(0);
    expect(readDevBuildMarker(pkgRoot)).toBeNull();
  });

  test("no schema note when the dev build added no migration", async () => {
    writeFileSync(resolve(pkgRoot, DEV_BUILD_FILE), JSON.stringify(marker({ schemaVersion: 90 })));
    writeDevChannelState(ppmDir, { rollbackVersion: "0.27.0-beta.4", rollbackSchemaVersion: 90, since: "x", maxDevSchemaVersion: 90 });
    const { run } = fakeRunner({ onInstall: installsRelease("0.27.0-beta.4") });
    const r = await rollbackToRelease(undefined, env(run));
    expect(r.ok && r.value.schemaNote).toBeNull();
  });

  test("on a release, there is nothing to roll back, and the record stays for a half-finished install", async () => {
    writeDevChannelState(ppmDir, { rollbackVersion: "0.26.39", rollbackSchemaVersion: 88, since: "x", maxDevSchemaVersion: null });
    const { run, calls } = fakeRunner();
    const r = await rollbackToRelease(undefined, env(run));
    expect(r.ok ? "" : r.error).toContain("ppm upgrade --rollback 0.26.39");
    expect(calls).toHaveLength(0);
    expect(readDevChannelState(ppmDir)?.rollbackVersion).toBe("0.26.39");
  });

  test("the schema note counts the highest schema any dev build reached, not just the last one", async () => {
    writeFileSync(resolve(pkgRoot, DEV_BUILD_FILE), JSON.stringify(marker({ schemaVersion: 90 })));
    writeDevChannelState(ppmDir, { rollbackVersion: "0.27.0-beta.4", rollbackSchemaVersion: 90, since: "x", maxDevSchemaVersion: 93 });
    const { run } = fakeRunner({ onInstall: installsRelease("0.27.0-beta.4") });
    const r = await rollbackToRelease(undefined, env(run));
    expect(r.ok && r.value.schemaNote).toContain("v91–v93");
  });

  test("one migration past the release is named alone, not as a range", async () => {
    writeFileSync(resolve(pkgRoot, DEV_BUILD_FILE), JSON.stringify(marker({ schemaVersion: 91 })));
    writeDevChannelState(ppmDir, { rollbackVersion: "0.27.0-beta.4", rollbackSchemaVersion: 90, since: "x", maxDevSchemaVersion: 91 });
    const { run } = fakeRunner({ onInstall: installsRelease("0.27.0-beta.4") });
    const r = await rollbackToRelease(undefined, env(run));
    expect(r.ok && r.value.schemaNote).toContain("migration numbered v91.");
  });

  test("a named version is checked before anything runs", async () => {
    const { run, calls } = fakeRunner();
    const r = await rollbackToRelease("latest; rm -rf /", env(run));
    expect(r.ok).toBe(false);
    expect(calls).toHaveLength(0);
  });

  test("a named version works with no record", async () => {
    writeFileSync(resolve(pkgRoot, DEV_BUILD_FILE), JSON.stringify(marker()));
    const { run } = fakeRunner({ onInstall: installsRelease("0.26.39") });
    const r = await rollbackToRelease("0.26.39", env(run));
    expect(r.ok && r.value.version).toBe("0.26.39");
  });
});

test("pruneDevTarballs keeps the newest two", () => {
  const dir = resolve(ppmDir, DEV_BUILDS_DIR);
  mkdirSync(dir);
  ["a", "b", "c"].forEach((n, i) => {
    const p = resolve(dir, `ppm-dev-${n}.tgz`);
    writeFileSync(p, "x");
    utimesSync(p, new Date(1000 * (i + 1)), new Date(1000 * (i + 1)));
  });
  writeFileSync(resolve(dir, "keep-me.txt"), "x");
  pruneDevTarballs(ppmDir);
  expect(readdirSync(dir).sort()).toEqual(["keep-me.txt", "ppm-dev-b.tgz", "ppm-dev-c.tgz"]);
});

test("readCheckoutSchemaVersion reads the checkout's constant", () => {
  expect(readCheckoutSchemaVersion(checkout)).toBe(92);
  expect(readCheckoutSchemaVersion(resolve(root, "nowhere"))).toBeNull();
});

test("bunGlobalPackageRoot follows bun's own order of settings", () => {
  const tail = resolve("x", "node_modules", "@hienlh", "ppm").slice(resolve("x").length);
  expect(bunGlobalPackageRoot({ BUN_INSTALL_GLOBAL_DIR: resolve(root, "g"), BUN_INSTALL: resolve(root, "b") })).toBe(resolve(root, "g") + tail);
  expect(bunGlobalPackageRoot({ BUN_INSTALL: resolve(root, "b") })).toBe(resolve(root, "b", "install", "global") + tail);
});
