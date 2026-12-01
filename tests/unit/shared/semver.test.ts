/**
 * Prerelease precedence is what lets a beta machine move on to the stable release: a comparison
 * that dropped the prerelease part called `0.27.0-beta.2` and `0.27.0` equal, so the stable was
 * never offered.
 */
import { describe, expect, it } from "bun:test";
import { compareSemver, isPrerelease, parseSemver } from "../../../src/shared/semver.ts";

describe("compareSemver", () => {
  it("orders a beta below the release it leads to", () => {
    expect(compareSemver("0.27.0-beta.2", "0.27.0")).toBe(-1);
    expect(compareSemver("0.27.0", "0.27.0-beta.2")).toBe(1);
  });

  it("orders a beta above the previous stable and its hotfixes", () => {
    expect(compareSemver("0.27.0-beta.1", "0.26.51")).toBe(1);
    expect(compareSemver("0.27.0-beta.1", "0.26.53")).toBe(1);
  });

  it("orders beta numbers numerically, not as text", () => {
    expect(compareSemver("0.27.0-beta.2", "0.27.0-beta.10")).toBe(-1);
    expect(compareSemver("0.27.0-beta.10", "0.27.0-beta.9")).toBe(1);
    expect(compareSemver("0.27.0-beta.3", "0.27.0-beta.3")).toBe(0);
  });

  it("follows the semver spec's own precedence example", () => {
    const ordered = [
      "1.0.0-alpha", "1.0.0-alpha.1", "1.0.0-alpha.beta", "1.0.0-beta",
      "1.0.0-beta.2", "1.0.0-beta.11", "1.0.0-rc.1", "1.0.0",
    ];
    for (let i = 0; i < ordered.length - 1; i++) {
      expect(compareSemver(ordered[i]!, ordered[i + 1]!)).toBe(-1);
      expect(compareSemver(ordered[i + 1]!, ordered[i]!)).toBe(1);
    }
    expect([...ordered].reverse().sort(compareSemver)).toEqual(ordered);
  });

  it("compares release parts numerically", () => {
    expect(compareSemver("0.9.9", "0.17.0")).toBe(-1);
    expect(compareSemver("0.26.9", "0.26.51")).toBe(-1);
    expect(compareSemver("1.0.0", "0.99.99")).toBe(1);
  });

  it("tolerates a leading v, missing parts and build metadata", () => {
    expect(compareSemver("v0.27.0", "0.27.0")).toBe(0);
    expect(compareSemver("1.0", "1.0.0")).toBe(0);
    expect(compareSemver("2", "1.9.9")).toBe(1);
    expect(compareSemver("1.0.0+build.5", "1.0.0")).toBe(0);
    expect(compareSemver("1.0.0-beta.1+sha.1", "1.0.0-beta.1")).toBe(0);
  });

  it("never throws on a malformed version", () => {
    expect(compareSemver("abc", "0.0.0")).toBe(0);
    expect(compareSemver("", "0.0.1")).toBe(-1);
  });
});

describe("isPrerelease / parseSemver", () => {
  it("tells betas from releases", () => {
    expect(isPrerelease("0.27.0-beta.1")).toBe(true);
    expect(isPrerelease("0.27.0")).toBe(false);
    expect(isPrerelease("0.27.0+build")).toBe(false);
  });

  it("splits prerelease identifiers", () => {
    expect(parseSemver("0.27.0-beta.3")).toEqual({ major: 0, minor: 27, patch: 0, prerelease: ["beta", "3"] });
  });
});
