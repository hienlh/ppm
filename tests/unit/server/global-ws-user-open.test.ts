/**
 * A manager's `open_for_user` reaches one browser tab over `/ws/global`, by the tab's id: only that
 * tab's socket gets the request, only its answer settles it, and a socket whose token has been
 * rotated since it connected neither gets the request nor settles it.
 */
import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { globalSocketData, globalWebSocket, sendToGlobalClient } from "../../../src/server/ws/global.ts";
import { configService } from "../../../src/services/config.service.ts";
import { userOpenBroker } from "../../../src/services/open-for-user/open-for-user-broker.ts";

type Sock = { data: ReturnType<typeof globalSocketData>; send: (raw: string) => number; got: Array<Record<string, unknown>> };
const sock = (clientId: string, token: string | null): Sock => {
  const got: Array<Record<string, unknown>> = [];
  return { data: globalSocketData(new URL(`http://x/ws/global?clientId=${clientId}`), token), got, send: (raw) => { got.push(JSON.parse(raw)); return 1; } };
};
const opened: Sock[] = [];
let authBefore: unknown;
const auth = () => (configService as unknown as { config: { auth: { enabled: boolean; token: string } } }).config;

beforeEach(() => {
  authBefore = auth().auth;
  auth().auth = { ...(auth().auth ?? {}), enabled: true, token: "current-token" };
});
afterEach(() => {
  for (const s of opened.splice(0)) globalWebSocket.close(s as never);
  auth().auth = authBefore as never;
});
const open = (s: Sock) => { globalWebSocket.open(s as never); opened.push(s); s.got.length = 0; return s; };
const requests = (s: Sock) => s.got.filter((m) => m.type === "user_open");

describe("open_for_user over /ws/global", () => {
  it("goes to the tab with that id, and only its answer settles it", async () => {
    const tab = open(sock("tab-aaaa1111", "current-token"));
    const other = open(sock("tab-bbbb2222", "current-token"));
    const pending = userOpenBroker.open("tab-aaaa1111", { type: "user_open", kind: "file", projectName: "demo", filePath: "a.ts" });
    expect(requests(tab)).toHaveLength(1);
    expect(requests(other)).toHaveLength(0);
    const requestId = String(requests(tab)[0]!.requestId);
    globalWebSocket.message(other as never, JSON.stringify({ type: "user_open_result", requestId, ok: true }));
    expect(userOpenBroker.pendingCount).toBe(1);
    globalWebSocket.message(tab as never, JSON.stringify({ type: "user_open_result", requestId, ok: true }));
    expect(await pending).toEqual({ status: "opened" });
  });

  it("sends nothing to a socket whose token was rotated, and takes no answer from it", async () => {
    const stale = open(sock("tab-cccc3333", "old-token"));
    expect(sendToGlobalClient("tab-cccc3333", { type: "user_open" })).toBe(0);
    expect(await userOpenBroker.open("tab-cccc3333", { type: "user_open", kind: "file", projectName: "demo", filePath: "a.ts" })).toEqual({ status: "no-device" });
    expect(requests(stale)).toHaveLength(0);
    // A fresh socket of the same tab gets the request; the stale one's answer settles nothing.
    const fresh = open(sock("tab-cccc3333", "current-token"));
    const pending = userOpenBroker.open("tab-cccc3333", { type: "user_open", kind: "file", projectName: "demo", filePath: "a.ts" });
    const requestId = String(requests(fresh)[0]!.requestId);
    globalWebSocket.message(stale as never, JSON.stringify({ type: "user_open_result", requestId, ok: true }));
    expect(userOpenBroker.pendingCount).toBe(1);
    globalWebSocket.message(fresh as never, JSON.stringify({ type: "user_open_result", requestId, ok: false, error: "nope" }));
    expect(await pending).toEqual({ status: "failed", error: "nope" });
  });
});
