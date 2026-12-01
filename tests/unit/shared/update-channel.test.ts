/**
 * The channel rule: a stable machine is never offered a prerelease; a beta machine follows `next`
 * while it is ahead of `latest`, and `latest` once a stable catches up.
 */
import { describe, expect, it } from "bun:test";
import { channelAllows, channelTarget, parseUpdateChannel } from "../../../src/shared/update-channel.ts";

describe("channelTarget", () => {
  it("gives a stable machine dist-tag latest and ignores next", () => {
    expect(channelTarget("stable", { latest: "0.26.51", next: "0.27.0-beta.1" })).toBe("0.26.51");
    expect(channelTarget("stable", { latest: "0.26.52" })).toBe("0.26.52");
  });

  it("never gives a stable machine a prerelease, even one published to latest by mistake", () => {
    expect(channelTarget("stable", { latest: "0.27.0-beta.1", next: "0.27.0-beta.1" })).toBeNull();
  });

  it("gives a beta machine next while it is ahead of latest", () => {
    expect(channelTarget("beta", { latest: "0.26.51", next: "0.27.0-beta.1" })).toBe("0.27.0-beta.1");
    expect(channelTarget("beta", { latest: "0.26.52", next: "0.27.0-beta.3" })).toBe("0.27.0-beta.3");
  });

  it("gives a beta machine latest once a stable catches up with or passes next", () => {
    expect(channelTarget("beta", { latest: "0.27.0", next: "0.27.0-beta.4" })).toBe("0.27.0");
    expect(channelTarget("beta", { latest: "0.27.1", next: "0.27.0" })).toBe("0.27.1");
  });

  it("gives a beta machine latest when there is no next", () => {
    expect(channelTarget("beta", { latest: "0.26.51" })).toBe("0.26.51");
    expect(channelTarget("beta", { latest: "0.26.51", next: null })).toBe("0.26.51");
  });

  it("answers null when the registry named nothing", () => {
    expect(channelTarget("stable", {})).toBeNull();
    expect(channelTarget("beta", {})).toBeNull();
  });
});

describe("channelAllows / parseUpdateChannel", () => {
  it("lets only a beta machine take a prerelease", () => {
    expect(channelAllows("stable", "0.27.0-beta.1")).toBe(false);
    expect(channelAllows("stable", "0.27.0")).toBe(true);
    expect(channelAllows("beta", "0.27.0-beta.1")).toBe(true);
    expect(channelAllows("beta", "0.27.0")).toBe(true);
  });

  it("reads anything unknown or missing as stable", () => {
    expect(parseUpdateChannel("beta")).toBe("beta");
    expect(parseUpdateChannel("stable")).toBe("stable");
    expect(parseUpdateChannel("next")).toBe("stable");
    expect(parseUpdateChannel(undefined)).toBe("stable");
    expect(parseUpdateChannel(null)).toBe("stable");
  });
});
