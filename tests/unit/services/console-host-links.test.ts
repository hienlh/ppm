import { describe, expect, it } from "bun:test";
import { remoteDesktopLinks } from "../../../src/services/console-host/console-host-links.ts";
import type { ConsoleHostStatus } from "../../../src/shared/console-host.ts";

const on: ConsoleHostStatus = {
  supported: true, service: "on", relayEnabled: true,
  directOrigin: "https://hien-pc.tail1234.ts.net:8444", directListening: true,
};

describe("remoteDesktopLinks", () => {
  it("names both ways in while the service is on", () => {
    const r = remoteDesktopLinks(on, "https://pc.example.com");
    expect(r.consoleHost).toBe("on");
    expect(r.tailscale?.url).toBe("https://hien-pc.tail1234.ts.net:8444/");
    expect(r.tailscale?.listening).toBe(true);
    expect(r.tailscale?.needs).toContain("Tailscale app");
    expect(r.throughPpm).toMatchObject({ url: "https://pc.example.com/", usable: true });
    expect(r.addDevice).toContain("Add a device");
  });

  it("says why the relay cannot be used at PPM's address", () => {
    expect(remoteDesktopLinks(on, "https://abc.trycloudflare.com").throughPpm).toMatchObject({ usable: false, why: expect.stringContaining("temporary") });
    expect(remoteDesktopLinks(on, "http://pc.example.com").throughPpm).toMatchObject({ usable: false, why: expect.stringContaining("HTTPS") });
    expect(remoteDesktopLinks({ ...on, relayEnabled: false }, "https://pc.example.com").throughPpm)
      .toMatchObject({ usable: false, why: expect.stringContaining("Tailscale only") });
  });

  it("leaves out what it does not know", () => {
    const r = remoteDesktopLinks({ ...on, directOrigin: undefined, directListening: undefined }, null);
    expect(r.tailscale).toBeNull();
    expect(r.throughPpm).toBeNull();
  });

  it("gives no links when the service is not running or not offered here", () => {
    expect(remoteDesktopLinks({ supported: true, service: "absent" }, "https://pc.example.com"))
      .toEqual({ consoleHost: "absent", tailscale: null, throughPpm: null, addDevice: null });
    expect(remoteDesktopLinks({ supported: true, service: "error" }, null).consoleHost).toBe("error");
    expect(remoteDesktopLinks({ supported: false, service: "absent" }, null).consoleHost).toBe("unsupported");
  });

  it("never carries a code, token or password", () => {
    const text = JSON.stringify(remoteDesktopLinks(on, "https://pc.example.com/?token=secret#code=7K3M9QXR2ABP"));
    expect(text).not.toContain("secret");
    expect(text).not.toContain("7K3M9QXR2ABP");
  });
});
