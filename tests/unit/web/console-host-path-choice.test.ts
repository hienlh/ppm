import { describe, expect, test } from "bun:test";
import {
  choosePath,
  isStablePasskeyHost,
  type PathChoiceInput,
} from "../../../src/web/components/console-host/console-host-path-choice.ts";

const on: PathChoiceInput = {
  supported: true, service: "on", directReady: false, pageSecure: true, stableHost: true, relayEnabled: true,
};

describe("choosing the Remote Desktop path", () => {
  const rows: Array<[string, Partial<PathChoiceInput>, string, string, boolean]> = [
    ["no service on this platform", { supported: false }, "legacy", "no-service-here", false],
    ["service not installed", { service: "absent" }, "legacy", "not-installed", true],
    ["service switched off", { service: "off" }, "legacy", "switched-off", true],
    ["service status unreadable", { service: "error" }, "legacy", "status-unknown", true],
    ["Tailscale reached, HTTPS page", { directReady: true }, "direct", "tailscale", false],
    ["Tailscale reached, plain HTTP page", { directReady: true, pageSecure: false }, "direct-window", "tailscale-insecure-page", false],
    ["Tailscale reached beats a relay that is off", { directReady: true, relayEnabled: false }, "direct", "tailscale", false],
    ["no Tailscale, HTTPS on a stable name", {}, "relay", "relay", false],
    ["no Tailscale, the service gave no address", { directReady: null }, "relay", "relay", false],
    ["no Tailscale, relay switched off at install", { relayEnabled: false }, "blocked", "relay-off", false],
    ["no Tailscale, plain HTTP page", { pageSecure: false }, "blocked", "insecure-page", false],
    ["no Tailscale, temporary tunnel name", { stableHost: false }, "blocked", "temporary-address", false],
    ["relay state unknown counts as on (the service refuses if not)", { relayEnabled: undefined }, "relay", "relay", false],
  ];
  test.each(rows)("%s", (_name, over, path, reason, fallback) => {
    expect(choosePath({ ...on, ...over })).toEqual({ path, reason, fallback } as never);
  });

  test("the old path is never chosen while the service is on", () => {
    for (const directReady of [true, false, null]) for (const pageSecure of [true, false]) for (const stableHost of [true, false]) {
      for (const relayEnabled of [true, false, undefined]) {
        expect(choosePath({ ...on, directReady, pageSecure, stableHost, relayEnabled }).path).not.toBe("legacy");
      }
    }
  });
});

describe("hosts a passkey can stay bound to", () => {
  test.each([
    ["ppm.example.com", true],
    ["hien-pc.tail1234.ts.net", true],
    ["random-words-here.trycloudflare.com", false],
    ["192.168.1.20", false],
    ["localhost", false],
    ["[::1]", false],
    ["ppm", false],
  ])("%s → %p", (h, want) => {
    expect(isStablePasskeyHost(h)).toBe(want);
  });
});
