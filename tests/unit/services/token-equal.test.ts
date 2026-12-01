import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { tokensEqual } from "../../../src/services/token-equal.ts";

describe("comparing a sent token with PPM's", () => {
  test("the same token matches", () => {
    expect(tokensEqual("a1b2c3d4", "a1b2c3d4")).toBe(true);
  });
  test("a different token, or one of another length, does not", () => {
    expect(tokensEqual("a1b2c3d5", "a1b2c3d4")).toBe(false);
    expect(tokensEqual("a1b2c3", "a1b2c3d4")).toBe(false);
    expect(tokensEqual("a1b2c3d4ff", "a1b2c3d4")).toBe(false);
  });
  test("an empty or missing token never matches, on either side", () => {
    expect(tokensEqual("", "")).toBe(false);
    expect(tokensEqual(null, "a")).toBe(false);
    expect(tokensEqual("a", "")).toBe(false);
    expect(tokensEqual(undefined, undefined)).toBe(false);
  });
  test("an absurdly long token is refused before hashing", () => {
    expect(tokensEqual("x".repeat(5000), "x".repeat(5000))).toBe(false);
  });
});

describe("where PPM checks socket tokens", () => {
  const read = (f: string) => readFileSync(join(import.meta.dir, "../../..", f), "utf8");
  test("the general socket check and the relay check both compare in constant time", () => {
    const index = read("src/server/index.ts");
    const fn = index.slice(index.indexOf("export function isWsUpgradeAuthorized"), index.indexOf("const wsLog"));
    expect(fn).toContain("tokensEqual(");
    expect(fn).not.toMatch(/===\s*authConfig\.token/);
    const relay = read("src/server/ws/console-host-relay.ts");
    expect(relay).toContain("tokensEqual(url.searchParams.get(\"token\"), auth.token)");
    expect(relay).not.toMatch(/!==\s*auth\.token/);
  });
});
