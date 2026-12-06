/**
 * A page left open across an upgrade learns it is older than the server from `global_ready`
 * and offers a reload once (06/12: a phone tab kept a pre-beta.2 bundle under a beta.3 server).
 */
import { beforeEach, describe, expect, it } from "bun:test";
import {
  checkServerVersion, isStaleWeb, resetStaleWebCheckForTests, webBuildVersion,
} from "../../../src/web/lib/stale-web-version.ts";

beforeEach(resetStaleWebCheckForTests);

describe("isStaleWeb", () => {
  it("is stale only when both versions are known and differ", () => {
    expect(isStaleWeb("0.27.0-beta.1", "0.27.0-beta.3")).toBe(true);
    expect(isStaleWeb("0.27.0-beta.3", "0.27.0-beta.3")).toBe(false);
    expect(isStaleWeb(null, "0.27.0-beta.3")).toBe(false);
    // An older server sends no version: nothing is concluded.
    expect(isStaleWeb("0.27.0-beta.3", undefined)).toBe(false);
    expect(isStaleWeb("0.27.0-beta.3", "")).toBe(false);
  });
});

describe("checkServerVersion", () => {
  it("offers the reload once per server version, however many reconnects", () => {
    expect(checkServerVersion("0.27.0-beta.3", "0.27.0-beta.1")).toBe(true);
    expect(checkServerVersion("0.27.0-beta.3", "0.27.0-beta.1")).toBe(false);
    expect(checkServerVersion("0.27.0-beta.4", "0.27.0-beta.1")).toBe(true);
  });

  it("stays quiet when the page matches the server", () => {
    expect(checkServerVersion("0.27.0-beta.3", "0.27.0-beta.3")).toBe(false);
  });

  it("knows no build version under bun:test, where Vite's define is absent", () => {
    expect(webBuildVersion()).toBeNull();
  });
});
