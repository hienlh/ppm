import { describe, expect, it } from "bun:test";
import {
  addDevicePpmOrigin, directPageUrl, displayHost, needsTailscale, relayEnrolLink, relayEnrolOrigin,
} from "../../../../src/web/remote-viewer/console-host/console-host-add-device";
import { relayEnrolLinkFromAddress } from "../../../../src/web/remote-viewer/console-host/console-host-enrol-link";
import { offersTailscaleLink } from "../../../../src/web/remote-viewer/console-host/console-host-gate";

describe("relayEnrolOrigin", () => {
  it("keeps an HTTPS name a passkey can stay on", () => {
    expect(relayEnrolOrigin("https://pc.example.com")).toBe("https://pc.example.com");
    expect(relayEnrolOrigin("https://pc.example.com/some/path?x=1#y")).toBe("https://pc.example.com");
    expect(relayEnrolOrigin("https://hien-pc.tail1234.ts.net:8443")).toBe("https://hien-pc.tail1234.ts.net:8443");
  });

  it("refuses an address a relay passkey would be lost on or never work on", () => {
    expect(relayEnrolOrigin("http://pc.example.com")).toBeNull();
    expect(relayEnrolOrigin("https://abc-def.trycloudflare.com")).toBeNull();
    expect(relayEnrolOrigin("https://192.168.1.5")).toBeNull();
    expect(relayEnrolOrigin("https://localhost:8080")).toBeNull();
    expect(relayEnrolOrigin("https://user:pw@pc.example.com")).toBeNull();
    expect(relayEnrolOrigin("not a url")).toBeNull();
    expect(relayEnrolOrigin(null)).toBeNull();
  });
});

describe("relayEnrolLink", () => {
  it("builds the link PPM opens onto the relay's enrol form, code in the fragment", () => {
    const link = relayEnrolLink("https://pc.example.com", "7k3m-9qxr-2abp");
    expect(link).toBe("https://pc.example.com/?consoleHostEnrol=relay#code=7K3M9QXR2ABP");
    const u = new URL(link!);
    // PPM's own reader of the address takes it back as a relay code.
    expect(relayEnrolLinkFromAddress(u.search, u.hash)).toEqual({ path: "relay", code: "7K3M9QXR2ABP" });
  });

  it("gives no link for a bad code or an unusable address", () => {
    expect(relayEnrolLink("https://pc.example.com", "nope")).toBeNull();
    expect(relayEnrolLink("https://x.trycloudflare.com", "7K3M9QXR2ABP")).toBeNull();
    expect(relayEnrolLink(null, "7K3M9QXR2ABP")).toBeNull();
  });
});

describe("addDevicePpmOrigin", () => {
  const base = { pageOrigin: "https://pc.example.com", embeddingOrigin: "https://pc.example.com" };

  it("uses this page on the relay, which is PPM", () => {
    expect(addDevicePpmOrigin({ ...base, path: "relay", embedded: false })).toBe("https://pc.example.com");
  });

  it("uses the page around the frame on the direct path inside PPM", () => {
    expect(addDevicePpmOrigin({ path: "direct", embedded: true, pageOrigin: "https://hien-pc.tail1.ts.net:8444", embeddingOrigin: "https://pc.example.com" }))
      .toBe("https://pc.example.com");
  });

  it("knows no PPM on the service's own page opened by itself, or on the tunnel door", () => {
    expect(addDevicePpmOrigin({ path: "direct", embedded: false, pageOrigin: "https://hien-pc.tail1.ts.net:8444", embeddingOrigin: "https://hien-pc.tail1.ts.net:8444" })).toBeNull();
    expect(addDevicePpmOrigin({ path: "tunnel", embedded: false, ...base })).toBeNull();
  });

  it("knows none when PPM around the frame is on an address a passkey cannot keep", () => {
    expect(addDevicePpmOrigin({ path: "direct", embedded: true, pageOrigin: "https://hien-pc.tail1.ts.net:8444", embeddingOrigin: "http://192.168.1.5:8080" })).toBeNull();
  });
});

describe("addresses", () => {
  it("says which ones need Tailscale", () => {
    expect(needsTailscale("https://hien-pc.tail1234.ts.net/?consoleHostEnrol=relay#code=X")).toBe(true);
    expect(needsTailscale("https://pc.example.com/")).toBe(false);
    expect(needsTailscale("garbage")).toBe(false);
  });

  it("shows the service's page with a slash and the host as read", () => {
    expect(directPageUrl("https://hien-pc.tail1234.ts.net:8444")).toBe("https://hien-pc.tail1234.ts.net:8444/");
    expect(directPageUrl("javascript:alert(1)")).toBeNull();
    expect(displayHost("https://hien-pc.tail1234.ts.net:8444/")).toBe("hien-pc.tail1234.ts.net:8444");
  });
});

describe("offersTailscaleLink", () => {
  it("is shown on the relay where it asks for a code or turned someone away", () => {
    expect(offersTailscaleLink("relay", "needs-enroll")).toBe(true);
    expect(offersTailscaleLink("relay", "key-changed")).toBe(true);
    expect(offersTailscaleLink("relay", "closed", "no-console-user")).toBe(true);
    expect(offersTailscaleLink("relay", "closed", "auth-failed")).toBe(true);
    expect(offersTailscaleLink("relay", "closed", "relay-disabled")).toBe(true);
  });

  it("is not shown after an ordinary close", () => {
    expect(offersTailscaleLink("relay", "closed", "closed")).toBe(false);
    expect(offersTailscaleLink("relay", "closed", null)).toBe(false);
    expect(offersTailscaleLink("relay", "closed", "replaced")).toBe(false);
    expect(offersTailscaleLink("relay", "closed", "version")).toBe(false);
  });

  it("is not shown while connecting or scanning, nor on the Tailscale page itself", () => {
    expect(offersTailscaleLink("relay", "connecting")).toBe(false);
    expect(offersTailscaleLink("relay", "ready-to-scan")).toBe(false);
    expect(offersTailscaleLink("relay", "authenticating")).toBe(false);
    expect(offersTailscaleLink("direct", "needs-enroll")).toBe(false);
    expect(offersTailscaleLink("tunnel", "closed")).toBe(false);
  });
});
