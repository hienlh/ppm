/**
 * "Bring the session back to this screen" (ppm/204): the hello and `reclaim` on the wire, and what
 * the closed screen says and offers for each answer the relay can give.
 */
import { describe, expect, test } from "bun:test";
import { encodeHelloFrame, isValidViewerMessage } from "../../../../src/web/remote-viewer/transport/service-protocol";
import { byeText, closedTitle, offersReclaim } from "../../../../src/web/remote-viewer/console-host/console-host-gate";

const eph = new Uint8Array(65).fill(4);
const text = (b: Uint8Array) => new TextDecoder().decode(b.subarray(1));

describe("the hello", () => {
  test("an ordinary hello is byte for byte what it was", () => {
    const relay = text(encodeHelloFrame("relay", eph));
    expect(relay).not.toContain("reclaim");
    expect(relay.startsWith(`{"clientEph":`) && relay.endsWith(`"path":"relay","t":"hello","v":1}`)).toBe(true);
  });

  test("a reclaim hello says so, on the relay only", () => {
    expect(JSON.parse(text(encodeHelloFrame("relay", eph, true)))).toMatchObject({ t: "hello", path: "relay", reclaim: true });
    expect(text(encodeHelloFrame("direct", eph, true))).not.toContain("reclaim");
  });

  test("the service's own rules: reclaim is true and relay-only; reclaim the message takes no fields", () => {
    const clientEph = "BAQE";
    expect(isValidViewerMessage({ t: "hello", v: 1, path: "relay", clientEph, reclaim: true })).toBe(true);
    expect(isValidViewerMessage({ t: "hello", v: 1, path: "direct", clientEph, reclaim: true })).toBe(false);
    expect(isValidViewerMessage({ t: "hello", v: 1, path: "relay", clientEph, reclaim: false })).toBe(false);
    expect(isValidViewerMessage({ t: "reclaim" })).toBe(true);
    expect(isValidViewerMessage({ t: "reclaim", session: 1 })).toBe(false);
  });
});

describe("the closed screen", () => {
  test("the button only for a session there is to bring back, on the relay", () => {
    expect(offersReclaim("relay", "no-console-user", "disconnected")).toBe(true);
    expect(offersReclaim("relay", "no-console-user", "remote")).toBe(true);
    expect(offersReclaim("relay", "no-console-user", "none")).toBe(false);
    expect(offersReclaim("relay", "no-console-user", null)).toBe(false);
    expect(offersReclaim("direct", "no-console-user", "disconnected")).toBe(false);
    expect(offersReclaim("relay", "wrong-user", "disconnected")).toBe(false);
  });

  test("words per answer; an older console host keeps the old words", () => {
    expect(closedTitle("no-console-user", "disconnected")).toContain("took it and closed, or Switch user");
    expect(closedTitle("no-console-user", "remote")).toContain("is showing it right now");
    expect(closedTitle("no-console-user", "none")).toContain("no session to bring back");
    expect(closedTitle("no-console-user", null)).toBe(byeText("no-console-user"));
    expect(byeText("reclaim-failed")).toContain("could not be brought back");
  });
});
