/**
 * The release script's channel decisions: a beta goes to dist-tag `next` as a GitHub pre-release,
 * a stable to `latest`, anything else is refused, and no release may move a dist-tag backwards.
 */
import { describe, expect, it } from "bun:test";
import { resolve } from "node:path";
import { planRelease, releaseChannelOf } from "../../../scripts/release-channel.ts";

const SCRIPT = resolve(import.meta.dir, "../../../scripts/release-channel.ts");

describe("releaseChannelOf", () => {
  it("accepts X.Y.Z as stable and X.Y.Z-beta.N as beta", () => {
    expect(releaseChannelOf("0.26.52")).toBe("stable");
    expect(releaseChannelOf("0.27.0-beta.1")).toBe("beta");
    expect(releaseChannelOf("0.27.0-beta.12")).toBe("beta");
  });

  it("refuses other prereleases and malformed versions", () => {
    for (const v of ["0.27.0-beta.0", "0.27.0-beta", "0.27.0-rc.1", "0.27.0-alpha.1", "0.27", "v0.27.0", "0.27.0-beta.01", ""]) {
      expect(releaseChannelOf(v)).toBeNull();
    }
  });
});

describe("planRelease", () => {
  it("sends a beta to next as a pre-release, leaving latest alone", () => {
    expect(planRelease("0.27.0-beta.1", { latest: "0.26.51" })).toEqual({
      channel: "beta", distTag: "next", prerelease: true, tagGuard: null,
    });
  });

  it("sends a stable to latest as a normal release", () => {
    expect(planRelease("0.26.52", { latest: "0.26.51", next: "0.27.0-beta.1" })).toEqual({
      channel: "stable", distTag: "latest", prerelease: false, tagGuard: null,
    });
  });

  it("allows the promotion of a beta line to its stable", () => {
    expect(planRelease("0.27.0", { latest: "0.26.53", next: "0.27.0-beta.4" })?.tagGuard).toBeNull();
  });

  it("refuses to move latest backwards", () => {
    expect(planRelease("0.26.52", { latest: "0.27.0" })?.tagGuard).toContain("latest is 0.27.0");
  });

  it("refuses to move next backwards", () => {
    expect(planRelease("0.27.0-beta.2", { latest: "0.26.51", next: "0.27.0-beta.3" })?.tagGuard).toContain("next is 0.27.0-beta.3");
  });

  it("allows re-running the same version", () => {
    expect(planRelease("0.27.0-beta.2", { next: "0.27.0-beta.2" })?.tagGuard).toBeNull();
  });
});

describe("the CLI the shell script evals", () => {
  const plan = (...args: string[]) => Bun.spawnSync([process.execPath, SCRIPT, "plan", ...args], { env: process.env });

  it("prints shell assignments for a beta", () => {
    const r = plan("0.27.0-beta.1", "0.26.51", "");
    expect(r.exitCode).toBe(0);
    expect(r.stdout.toString()).toBe("CHANNEL=beta\nDIST_TAG=next\nPRERELEASE=1\nTAG_GUARD=''\n");
  });

  it("quotes a guard message safely", () => {
    const r = plan("0.26.50", "0.26.51", "");
    expect(r.exitCode).toBe(0);
    expect(r.stdout.toString()).toContain("DIST_TAG=latest");
    expect(r.stdout.toString()).toContain("TAG_GUARD='npm dist-tag latest is 0.26.51, newer than 0.26.50; publishing would move it backwards.'");
  });

  it("exits 2 for a version PPM does not release", () => {
    const r = plan("0.27.0-rc.1");
    expect(r.exitCode).toBe(2);
    expect(r.stderr.toString()).toContain("not a PPM release version");
  });
});
