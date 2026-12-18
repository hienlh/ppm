/**
 * A machine is offered a newer version only when it can install it.
 *
 * The registry is faked with the shape the real 0.28 packages have: a main package that lists
 * `os: [darwin, linux]` and one `@hienlh/ppm-<os>-<cpu>` package per platform. The offer follows
 * that data, so the day a win32 package is published the same machine is offered the version.
 */
import { describe, expect, it } from "bun:test";
import "../../tests/test-setup.ts";
import { checkForUpdate } from "../../src/services/upgrade.service.ts";
import { listAllows } from "../../src/services/upgrade-platform-support.ts";

const NEXT = "999.0.0"; // far ahead of any real version, so only the platform decides `available`
const REGISTRY = "https://registry.npmjs.org";

interface Manifest { os?: string[]; cpu?: string[]; optionalDependencies?: Record<string, string> }

/** A registry holding `NEXT` as `latest`: `main` is its main package, `platforms` the ones published. */
function fakeRegistry(opts: {
  main: Manifest | "404" | "500" | "offline";
  platforms?: Record<string, Manifest>;
  tags?: Record<string, string>;
  /** GitHub release assets present (binary installs). */
  assets?: string[];
  /** What SHA256SUMS lists (default: the assets); "404" for a release without the file. */
  sums?: string[] | "404";
}) {
  const seen: string[] = [];
  const fetchFn = (async (input: string | URL | Request, init?: RequestInit) => {
    const url = String(input);
    seen.push(`${init?.method ?? "GET"} ${url}`);
    const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });
    if (url.endsWith("/dist-tags")) return json(opts.tags ?? { latest: NEXT });
    if (url.startsWith("https://github.com/")) {
      if (url.endsWith("/SHA256SUMS")) {
        if (opts.sums === "404") return new Response(null, { status: 404 });
        const listed = opts.sums ?? opts.assets ?? [];
        return new Response(listed.map((a) => `${"a".repeat(64)}  ${a.split("/").pop()}`).join("\n"));
      }
      return new Response(null, { status: opts.assets?.some((a) => url.endsWith(a)) ? 200 : 404 });
    }
    const manifestOf = (name: string) => url.startsWith(`${REGISTRY}/${name}/`);
    if (manifestOf("@hienlh%2fppm")) {
      if (opts.main === "offline") throw new Error("getaddrinfo ENOTFOUND registry.npmjs.org");
      if (opts.main === "404") return json({ error: "version not found" }, 404);
      if (opts.main === "500") return json({ error: "boom" }, 500);
      return json(opts.main);
    }
    const platform = /@hienlh%2fppm-([a-z0-9]+-[a-z0-9]+)\//.exec(url)?.[1];
    const manifest = platform ? opts.platforms?.[platform] : undefined;
    return manifest ? json(manifest) : json({ error: "not found" }, 404);
  }) as unknown as typeof fetch;
  return { fetchFn, seen };
}

/** What `@hienlh/ppm@0.28.0` looks like on the registry today: no Windows, no Linux arm64. */
const SHIPPED = {
  main: {
    os: ["darwin", "linux"],
    optionalDependencies: {
      "@hienlh/ppm-linux-x64": NEXT,
      "@hienlh/ppm-darwin-x64": NEXT,
      "@hienlh/ppm-darwin-arm64": NEXT,
    },
  },
  platforms: {
    "linux-x64": { os: ["linux"], cpu: ["x64"] },
    "darwin-x64": { os: ["darwin"], cpu: ["x64"] },
    "darwin-arm64": { os: ["darwin"], cpu: ["arm64"] },
  },
} satisfies Parameters<typeof fakeRegistry>[0];

const offer = (reg: ReturnType<typeof fakeRegistry>, platform: NodeJS.Platform, arch: string, method: "npm" | "bun" | "binary" = "npm", channel: "stable" | "beta" = "stable") =>
  checkForUpdate({ channel, fetchFn: reg.fetchFn, installMethod: method, platform, arch });

describe("offer by platform: npm and bun installs", () => {
  for (const method of ["npm", "bun"] as const) {
    for (const [platform, arch, offered] of [
      ["darwin", "arm64", true],
      ["darwin", "x64", true],
      ["linux", "x64", true],
      ["linux", "arm64", false],
      ["win32", "x64", false],
    ] as const) {
      it(`${method} on ${platform}-${arch} with the packages as shipped: ${offered ? "offered" : "not offered"}`, async () => {
        const r = await offer(fakeRegistry(SHIPPED), platform, arch, method);
        expect(r.available).toBe(offered);
        expect(r.latest).toBe(offered ? NEXT : null);
        if (!offered) {
          expect(r.notOffered?.version).toBe(NEXT);
          expect(r.notOffered?.reason).toContain(`${platform}-${arch}`);
        }
      });
    }
  }

  it("offers win32-x64 once its platform package is published and the main package lists win32", async () => {
    const reg = fakeRegistry({
      main: {
        os: ["darwin", "linux", "win32"],
        optionalDependencies: { ...SHIPPED.main.optionalDependencies, "@hienlh/ppm-win32-x64": NEXT },
      },
      platforms: { ...SHIPPED.platforms, "win32-x64": { os: ["win32"], cpu: ["x64"] } },
    });
    expect(await offer(reg, "win32", "x64")).toMatchObject({ available: true, latest: NEXT });
  });

  it("does not offer when win32 is listed on the main package but its platform package is missing", async () => {
    const reg = fakeRegistry({
      main: { os: ["darwin", "linux", "win32"], optionalDependencies: SHIPPED.main.optionalDependencies },
      platforms: SHIPPED.platforms,
    });
    expect(await offer(reg, "win32", "x64")).toMatchObject({ available: false, latest: null });
  });

  it("does not offer when the platform package is listed but not published yet", async () => {
    const reg = fakeRegistry({
      main: { os: ["darwin", "linux", "win32"], optionalDependencies: { ...SHIPPED.main.optionalDependencies, "@hienlh/ppm-win32-x64": NEXT } },
      platforms: SHIPPED.platforms, // no win32-x64 entry: the registry answers 404
    });
    expect(await offer(reg, "win32", "x64")).toMatchObject({ available: false, latest: null });
  });

  it("does not offer when the platform package's own os/cpu excludes this machine", async () => {
    const reg = fakeRegistry({
      main: { optionalDependencies: { "@hienlh/ppm-linux-arm64": NEXT } },
      platforms: { "linux-arm64": { os: ["linux"], cpu: ["x64"] } },
    });
    expect(await offer(reg, "linux", "arm64")).toMatchObject({ available: false, latest: null });
  });

  it("offers a main package with no os, cpu or platform packages (every 0.27.x looks like this)", async () => {
    const reg = fakeRegistry({ main: {} });
    for (const [platform, arch] of [["win32", "x64"], ["linux", "arm64"], ["darwin", "arm64"]] as const) {
      expect(await offer(reg, platform, arch)).toMatchObject({ available: true, latest: NEXT });
    }
  });

  it("offers a main package that carries os but no platform packages by os alone", async () => {
    const reg = fakeRegistry({ main: { os: ["darwin", "linux"] } });
    expect(await offer(reg, "linux", "arm64")).toMatchObject({ available: true });
    expect(await offer(reg, "win32", "x64")).toMatchObject({ available: false, latest: null });
  });

  it("honours a cpu list on the main package and a negated os", async () => {
    expect(await offer(fakeRegistry({ main: { cpu: ["x64"] } }), "linux", "arm64")).toMatchObject({ available: false });
    expect(await offer(fakeRegistry({ main: { os: ["!win32"] } }), "win32", "x64")).toMatchObject({ available: false });
    expect(await offer(fakeRegistry({ main: { os: ["!win32"] } }), "linux", "x64")).toMatchObject({ available: true });
  });

  it("never reads a network failure as support", async () => {
    for (const main of ["offline", "500", "404"] as const) {
      const r = await offer(fakeRegistry({ main }), "linux", "x64");
      expect(r).toMatchObject({ available: false, latest: null });
      expect(r.notOffered?.reason).toContain("could not check");
    }
  });

  it("reports an unreachable platform package as not offered, not as supported", async () => {
    const base = fakeRegistry(SHIPPED);
    const fetchFn = (async (input: string | URL | Request, init?: RequestInit) => {
      if (String(input).includes("%2fppm-linux-x64/")) throw new Error("socket hang up");
      return base.fetchFn(input, init);
    }) as unknown as typeof fetch;
    const r = await checkForUpdate({ channel: "stable", fetchFn, installMethod: "npm", platform: "linux", arch: "x64" });
    expect(r).toMatchObject({ available: false, latest: null });
  });

  it("asks the registry about packages only when a newer version exists", async () => {
    const reg = fakeRegistry({ main: {}, tags: { latest: "0.0.1" } });
    const r = await offer(reg, "linux", "x64");
    expect(r).toMatchObject({ available: false, latest: "0.0.1" });
    expect(r.notOffered).toBeUndefined();
    expect(reg.seen.length).toBe(1); // the dist-tags call alone
  });

  it("asks about the version it would install: the one pinned in optionalDependencies", async () => {
    const reg = fakeRegistry(SHIPPED);
    await offer(reg, "linux", "x64");
    expect(reg.seen).toContain(`GET ${REGISTRY}/@hienlh%2fppm-linux-x64/${NEXT}`);
    expect(reg.seen).toContain(`GET ${REGISTRY}/@hienlh%2fppm/${NEXT}`);
  });
});

describe("offer by platform: binary installs", () => {
  const archive = (artifact: string, ext = "tar.gz") => `/v${NEXT}/${artifact}.${ext}`;

  it("offers a version whose release holds this machine's archive", async () => {
    const reg = fakeRegistry({ main: "404", assets: [archive("ppm-linux-x64")] });
    expect(await offer(reg, "linux", "x64", "binary")).toMatchObject({ available: true, latest: NEXT });
    expect(reg.seen.find((s) => s.startsWith("HEAD "))).toContain("ppm-linux-x64.tar.gz");
  });

  it("does not offer when the release has no archive for this machine yet (HEAD 404)", async () => {
    const reg = fakeRegistry({ main: "404", assets: [archive("ppm-darwin-arm64")] });
    const r = await offer(reg, "win32", "x64", "binary");
    expect(r).toMatchObject({ available: false, latest: null });
    expect(r.notOffered?.reason).toContain("ppm-windows-x64");
  });

  it("does not offer when SHA256SUMS is missing or does not list the archive", async () => {
    const assets = [archive("ppm-linux-x64")];
    expect(await offer(fakeRegistry({ main: "404", assets, sums: "404" }), "linux", "x64", "binary")).toMatchObject({ available: false, latest: null });
    const r = await offer(fakeRegistry({ main: "404", assets, sums: [archive("ppm-darwin-arm64")] }), "linux", "x64", "binary");
    expect(r).toMatchObject({ available: false, latest: null });
    expect(r.notOffered?.reason).toContain("checksum");
  });

  it("offers Windows its zip when the release carries it", async () => {
    const reg = fakeRegistry({ main: "404", assets: [archive("ppm-windows-x64", "zip")] });
    expect(await offer(reg, "win32", "x64", "binary")).toMatchObject({ available: true });
  });

  it("does not offer a machine the binary matrix never covers", async () => {
    const reg = fakeRegistry({ main: "404", assets: [archive("ppm-windows-arm64", "zip")] });
    expect(await offer(reg, "win32", "arm64", "binary")).toMatchObject({ available: false, latest: null });
  });

  it("never reads a failed HEAD as support", async () => {
    const fetchFn = (async (input: string | URL | Request) => {
      if (String(input).endsWith("/dist-tags")) return new Response(JSON.stringify({ latest: NEXT }));
      throw new Error("ECONNRESET");
    }) as unknown as typeof fetch;
    const r = await checkForUpdate({ channel: "stable", fetchFn, installMethod: "binary", platform: "linux", arch: "x64" });
    expect(r).toMatchObject({ available: false, latest: null });
  });
});

describe("offer by platform: beta channel", () => {
  it("falls back to latest when the beta on next has no build for this machine", async () => {
    // next = 1000.0.0-beta.1 (Rust beta, no win32) and latest = 999.0.0 (installable).
    const BETA = "1000.0.0-beta.1";
    const base = fakeRegistry({ main: {}, tags: { latest: NEXT, next: BETA } });
    const fetchFn = (async (input: string | URL | Request, init?: RequestInit) => {
      if (String(input).includes(`%2fppm/${BETA}`)) return new Response(JSON.stringify({ os: ["darwin", "linux"] }));
      return base.fetchFn(input, init);
    }) as unknown as typeof fetch;
    const r = await checkForUpdate({ channel: "beta", fetchFn, installMethod: "npm", platform: "win32", arch: "x64" });
    expect(r).toMatchObject({ available: true, latest: NEXT, channel: "beta" });
  });

  it("offers the beta itself when this machine can install it", async () => {
    const BETA = "1000.0.0-beta.1";
    const reg = fakeRegistry({ main: {}, tags: { latest: NEXT, next: BETA } });
    expect(await offer(reg, "linux", "x64", "npm", "beta")).toMatchObject({ available: true, latest: BETA });
  });
});

describe("listAllows (npm's os/cpu rule)", () => {
  it("allows everything when the list is absent or empty", () => {
    expect(listAllows(undefined, "win32")).toBe(true);
    expect(listAllows([], "win32")).toBe(true);
  });
  it("needs the value in a positive list", () => {
    expect(listAllows(["darwin", "linux"], "linux")).toBe(true);
    expect(listAllows(["darwin", "linux"], "win32")).toBe(false);
  });
  it("lets a negated value out and everything else in", () => {
    expect(listAllows(["!win32"], "win32")).toBe(false);
    expect(listAllows(["!win32"], "linux")).toBe(true);
  });
});
