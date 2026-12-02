import { describe, expect, test } from "bun:test";
import { formatConsoleHostStatus } from "../../../src/cli/commands/console-host-cmd.ts";
import type { ConsoleHostOverview } from "../../../src/shared/console-host.ts";

const paths = { counts: { direct: 3, "direct-window": 1, relay: 2, legacy: 1, blocked: 0 }, fallbacks: 1 };

describe("ppm console-host status", () => {
  test("a running service shows versions, its address and the counts", () => {
    const out = formatConsoleHostStatus({
      supported: true, service: "on", coreVersion: "1.0.0", uiVersion: "1.0.3", relayEnabled: true,
      directOrigin: "https://hien-pc.tail1.ts.net:8444", directListening: true, mode: "test", expiresAt: Date.parse("2026-12-02T00:00:00Z"),
      session: { path: "relay", since: Date.parse("2026-12-01T07:00:00Z") }, lockout: { direct: false, relay: true, tunnel: true },
      tunnel: { hostname: "pc.example.com", rights: "user" }, paths,
    } satisfies ConsoleHostOverview);
    expect(out).toContain("Service:        running");
    expect(out).toContain("core 1.0.0, viewer 1.0.3");
    expect(out).toContain("Through PPM:    allowed");
    expect(out).toContain("https://hien-pc.tail1.ts.net:8444");
    expect(out).toContain("Session now:    through PPM, since 2026-12-01T07:00:00.000Z");
    expect(out).toContain("Mode:           test, stops working 2026-12-02T00:00:00.000Z");
    expect(out).toContain("Locked out:     through PPM and own address");
    expect(out).toContain("Own address:    https://pc.example.com (your account's rights)");
    expect(out).toContain("Tailscale 4, through PPM 2, old path 1, blocked 0");
    expect(out).toContain("Old path used:  1 time(s)");
  });
  test("no service says the old path is in use", () => {
    expect(formatConsoleHostStatus({ supported: true, service: "absent", paths })).toContain("not installed or switched off (the old Remote Desktop is used)");
    expect(formatConsoleHostStatus({ supported: false, service: "absent", paths })).toContain("not available on this platform");
  });
});
