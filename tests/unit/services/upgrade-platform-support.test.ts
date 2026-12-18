import { afterAll, describe, expect, it } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  listAllows,
  missingPlatformPackage,
  readInstalledPackage,
  sameVersion,
  versionInstallableHere,
} from "../../../src/services/upgrade-platform-support.ts";

const root = mkdtempSync(join(tmpdir(), "ppm-platform-support-"));
afterAll(() => rmSync(root, { recursive: true, force: true }));

function writeJson(dir: string, json: unknown): string {
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "package.json"), typeof json === "string" ? json : JSON.stringify(json));
  return dir;
}

describe("listAllows", () => {
  it("reads a string as a one-item list, as npm does", () => {
    expect(listAllows("linux", "linux")).toBe(true);
    expect(listAllows("linux", "win32")).toBe(false);
  });
});

describe("sameVersion", () => {
  it("ignores build metadata, which the registry drops", () => {
    expect(sameVersion("0.28.0+sha.1", "0.28.0")).toBe(true);
    expect(sameVersion("0.28.0", "0.28.1")).toBe(false);
    expect(sameVersion("0.28.0-beta.1", "0.28.0")).toBe(false);
  });
});

describe("readInstalledPackage", () => {
  it("reads the version and the optional dependencies", () => {
    const dir = writeJson(join(root, "ok"), { version: "1.2.3", optionalDependencies: { "@hienlh/ppm-linux-x64": "1.2.3" } });
    expect(readInstalledPackage(dir)).toEqual({ state: "found", version: "1.2.3", optionalDependencies: { "@hienlh/ppm-linux-x64": "1.2.3" } });
  });
  it("tells a missing package.json from an unreadable one", () => {
    expect(readInstalledPackage(join(root, "nothing-here"))).toEqual({ state: "missing" });
    expect(readInstalledPackage(writeJson(join(root, "broken"), "{not json"))).toEqual({ state: "unreadable" });
    expect(readInstalledPackage(writeJson(join(root, "no-version"), { name: "x" }))).toEqual({ state: "unreadable" });
  });
});

describe("missingPlatformPackage", () => {
  const deps = { "@hienlh/ppm-linux-x64": "0.28.0" };
  it("is null for a package that lists no platform packages at all (every 0.27.x)", () => {
    expect(missingPlatformPackage(join(root, "a"), undefined, "linux", "x64")).toBeNull();
    expect(missingPlatformPackage(join(root, "a"), {}, "win32", "x64")).toBeNull();
    expect(missingPlatformPackage(join(root, "a"), { "@hienlh/ppm-foo-bar": "1.0.0" }, "win32", "x64")).toBeNull();
  });
  it("names this machine's package when others are listed but not it (a release cut without its build)", () => {
    expect(missingPlatformPackage(join(root, "a"), deps, "linux", "arm64")).toBe("@hienlh/ppm-linux-arm64");
    expect(missingPlatformPackage(join(root, "a"), deps, "win32", "x64")).toBe("@hienlh/ppm-win32-x64");
  });
  it("names the package when it is listed but not on disk", () => {
    expect(missingPlatformPackage(join(root, "b", "ppm"), deps, "linux", "x64")).toBe("@hienlh/ppm-linux-x64");
  });
  it("finds it nested (npm) or beside the main package (bun)", () => {
    const nested = join(root, "c", "ppm");
    writeJson(join(nested, "node" + "_modules", "@hienlh", "ppm-linux-x64"), {});
    expect(missingPlatformPackage(nested, deps, "linux", "x64")).toBeNull();
    const beside = join(root, "d", "@hienlh", "ppm");
    writeJson(join(root, "d", "@hienlh", "ppm-linux-x64"), {});
    expect(missingPlatformPackage(beside, deps, "linux", "x64")).toBeNull();
  });
});

describe("versionInstallableHere: odd registry answers", () => {
  const answer = (main: object, platform?: object) =>
    (async (url: string | URL | Request) => {
      const u = String(url);
      if (u.includes("%2fppm-linux-arm64/")) return platform ? new Response(JSON.stringify(platform)) : new Response("{}", { status: 404 });
      return new Response(JSON.stringify(main));
    }) as unknown as typeof fetch;
  const ask = (fetchFn: typeof fetch) =>
    versionInstallableHere({ version: "9.0.0", method: "npm", platform: "linux", arch: "arm64", fetchFn });

  it("reads a string os as a list", async () => {
    expect((await ask(answer({ os: "darwin" }))).ok).toBe(false);
    expect((await ask(answer({ os: "linux" }))).ok).toBe(true);
  });

  it("asks for the release's own version when a platform package is pinned with a range", async () => {
    const seen: string[] = [];
    const fetchFn = (async (url: string | URL | Request) => {
      seen.push(String(url));
      return String(url).includes("%2fppm-linux-arm64/")
        ? new Response(JSON.stringify({ os: ["linux"], cpu: ["arm64"] }))
        : new Response(JSON.stringify({ optionalDependencies: { "@hienlh/ppm-linux-arm64": "^9.0.0" } }));
    }) as unknown as typeof fetch;
    expect((await ask(fetchFn)).ok).toBe(true);
    expect(seen.at(-1)).toContain("%2fppm-linux-arm64/9.0.0");
  });

  it("does not take an unrelated optional dependency for a platform package", async () => {
    const r = await ask(answer({ optionalDependencies: { "@hienlh/ppm-foo-bar": "1.0.0" } }));
    expect(r.ok).toBe(true);
  });
});
