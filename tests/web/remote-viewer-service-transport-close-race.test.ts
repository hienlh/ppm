/**
 * The transport race TS 66df9ffcb fixed with the separate Remote Desktop window: the socket is made only
 * after the key pair is, which is async, so a close() in between (the viewer unmounted because the session
 * moved to another window) must not leave a socket nobody owns, holding the session on the service.
 *
 * The two cases of TS `tests/unit/web/remote-viewer/service-transport.test.ts` → "a viewer closed while it
 * is still connecting", as they are; the rest of that file needs the TS mock console host, which ppm-rs
 * does not carry.
 */
import { afterEach, describe, expect, test } from "bun:test";
import { ServiceTransport, type SocketLike } from "../../src/web/remote-viewer/transport/service-transport";
import { memoryPinStore } from "../../src/web/remote-viewer/transport/service-key-pins";

const RELAY_ORIGIN = "https://ppm.example.com";

let transports: ServiceTransport[] = [];
afterEach(() => { for (const t of transports) t.close(); transports = []; });

describe("a viewer closed while it is still connecting", () => {
  test("opens no socket at all", async () => {
    let made = 0;
    const t = new ServiceTransport({
      url: "mock://", path: "relay", pageOrigin: RELAY_ORIGIN, pins: memoryPinStore(),
      socketFactory: () => { made++; throw new Error("no socket may be opened after close()"); },
    });
    const connecting = t.connect();
    t.close();
    await connecting;
    expect(made).toBe(0);
    expect(t.currentState).toBe("closed");
  });

  test("a second connect() wins over the first one still making its key", async () => {
    let made = 0;
    const socket = { readyState: 0, binaryType: "", send() {}, close() {}, onopen: null, onmessage: null, onclose: null, onerror: null } as unknown as SocketLike;
    const t = new ServiceTransport({
      url: "mock://", path: "relay", pageOrigin: RELAY_ORIGIN, pins: memoryPinStore(),
      socketFactory: () => { made++; return socket; },
    });
    transports.push(t);
    await Promise.all([t.connect(), t.connect()]);
    expect(made).toBe(1);
  });
});
