import { describe, expect, test } from "bun:test";
import { formatConsoleHostStatus } from "../../../src/cli/commands/console-host-cmd.ts";
import type { ConsoleHostOverview } from "../../../src/shared/console-host.ts";

const paths = { counts: { direct: 3, "direct-window": 1, relay: 2, legacy: 1, blocked: 0 }, fallbacks: 1 };

describe("ppm console-host status", () => {
  test("a running service shows versions, its address and the counts", () => {
    const out = formatConsoleHostStatus({
      supported: true, service: "on", coreVersion: "1.0.0", uiVersion: "1.0.3", relayEnabled: true,
      directOrigin: "https://hien-pc.tail1.ts.net:8444", lastSession: { at: "2026-12-01T07:00:00Z", path: "relay" }, paths,
    } satisfies ConsoleHostOverview);
    expect(out).toContain("Service:        running");
    expect(out).toContain("core 1.0.0, viewer 1.0.3");
    expect(out).toContain("Through PPM:    allowed");
    expect(out).toContain("https://hien-pc.tail1.ts.net:8444");
    expect(out).toContain("(through PPM)");
    expect(out).toContain("Tailscale 4, through PPM 2, old path 1, blocked 0");
    expect(out).toContain("Old path used:  1 time(s)");
  });
  test("no service says the old path is in use", () => {
    expect(formatConsoleHostStatus({ supported: true, service: "absent", paths })).toContain("not installed (the old Remote Desktop is used)");
    expect(formatConsoleHostStatus({ supported: false, service: "absent", paths })).toContain("not available on this platform");
  });
});
