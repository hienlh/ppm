import { describe, expect, test } from "bun:test";
import { displayRelayCode, relayCodeExpiry } from "../../../../src/web/remote-viewer/console-host/console-host-relay-code";
import { offersScanWithoutPin } from "../../../../src/web/remote-viewer/console-host/console-host-gate";

describe("the relay code shown on a direct session", () => {
  test("is shown as people type it, whatever spacing the service sent", () => {
    expect(displayRelayCode("4D8R1ZXW9HTN")).toBe("4D8R-1ZXW-9HTN");
    expect(displayRelayCode("4d8r 1zxw 9htn")).toBe("4D8R-1ZXW-9HTN");
  });

  test("anything that is not a code is shown as sent rather than guessed at", () => {
    expect(displayRelayCode("short")).toBe("short");
  });

  test("says when it stops working and roughly how long that is", () => {
    const now = Date.UTC(2026, 11, 2, 3, 30);
    const at = now + 10 * 60_000;
    const text = relayCodeExpiry(at, now, "en-GB");
    expect(text).toStartWith("Works until ");
    expect(text).toContain(new Date(at).toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" }));
    expect(text).toEndWith("(about 10 minutes)");
  });

  test("accepts seconds as well as milliseconds, and never counts below zero", () => {
    const now = Date.UTC(2026, 11, 2, 3, 30);
    expect(relayCodeExpiry(Math.floor((now + 60_000) / 1000), now)).toEndWith("(about 1 minute)");
    expect(relayCodeExpiry(now - 120_000, now)).toEndWith("(less than a minute)");
  });
});

describe("the fingerprint scan for a device with no pin", () => {
  test("is offered on the direct path, where a framed page may have lost its storage", () => {
    expect(offersScanWithoutPin("direct")).toBe(true);
    expect(offersScanWithoutPin("tunnel")).toBe(true);
  });

  test("is not offered on the relay, where it could only fail and count toward the lockout", () => {
    expect(offersScanWithoutPin("relay")).toBe(false);
  });
});
