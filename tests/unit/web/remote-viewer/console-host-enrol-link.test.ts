import { afterEach, describe, expect, it } from "bun:test";
import {
  addressWithoutEnrolLink, dropHeldEnrolCode, hasHeldEnrolCode, holdEnrolCode, parseEnrolLink, relayEnrolLinkFromAddress,
  resetHeldEnrolCodeForTests, takeEnrolCode,
} from "../../../../src/web/remote-viewer/console-host/console-host-enrol-link";

afterEach(() => resetHeldEnrolCodeForTests());

describe("enrolment QR links", () => {
  it("reads the code from the fragment and the path from the query", () => {
    expect(parseEnrolLink("?consoleHostEnrol=relay", "#code=7K3M9QXR2ABP")).toEqual({ path: "relay", code: "7K3M9QXR2ABP" });
    // The service's own page names no path, and a typed-looking code is normalized.
    expect(parseEnrolLink("", "#code=7k3m-9qxr-2abp")).toEqual({ path: null, code: "7K3M9QXR2ABP" });
  });

  it("ignores a code in the query, a malformed code and an unknown path", () => {
    expect(parseEnrolLink("?code=7K3M9QXR2ABP", "")).toBeNull();
    expect(parseEnrolLink("?consoleHostEnrol=relay", "#code=SHORT")).toBeNull();
    expect(parseEnrolLink("?consoleHostEnrol=elsewhere", "#code=7K3M9QXR2ABP")).toEqual({ path: null, code: "7K3M9QXR2ABP" });
  });

  it("PPM acts only on a link that names the relay", () => {
    expect(relayEnrolLinkFromAddress("?consoleHostEnrol=relay", "#code=7K3M9QXR2ABP")?.path).toBe("relay");
    expect(relayEnrolLinkFromAddress("", "#code=7K3M9QXR2ABP")).toBeNull();
    expect(relayEnrolLinkFromAddress("?consoleHostEnrol=direct", "#code=7K3M9QXR2ABP")).toBeNull();
  });

  it("strips the link from the address and keeps everything else", () => {
    expect(addressWithoutEnrolLink("https://pc.example.com/?consoleHostEnrol=relay&x=1#code=7K3M9QXR2ABP"))
      .toBe("https://pc.example.com/?x=1");
    expect(addressWithoutEnrolLink("https://hien-pc.ts.net:8444/#code=7K3M9QXR2ABP")).toBe("https://hien-pc.ts.net:8444/");
  });

  it("hands a held code out once, and only to its own path", () => {
    holdEnrolCode({ path: "relay", code: "7K3M9QXR2ABP" });
    expect(hasHeldEnrolCode("direct")).toBe(false);
    expect(takeEnrolCode("direct")).toBeNull();
    expect(hasHeldEnrolCode("relay")).toBe(true);
    expect(takeEnrolCode("relay")).toBe("7K3M9QXR2ABP");
    expect(takeEnrolCode("relay")).toBeNull();
  });

  it("an opened session drops a code no form took, so it stops steering openings", () => {
    holdEnrolCode({ path: "relay", code: "7K3M9QXR2ABP" });
    dropHeldEnrolCode();
    expect(hasHeldEnrolCode("relay")).toBe(false);
  });

  it("a code with no path goes to whichever form asks first", () => {
    holdEnrolCode({ path: null, code: "7K3M9QXR2ABP" });
    expect(takeEnrolCode("tunnel")).toBe("7K3M9QXR2ABP");
    expect(hasHeldEnrolCode("tunnel")).toBe(false);
  });
});
