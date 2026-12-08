// The coverage check of ws-client-fields-coverage.ts on made-up suites: what counts as sending a field, and when the
// check goes red. Run: bun test tests/contracts/ws-client-fields-coverage.test.ts
import { describe, expect, test } from "bun:test";
import { coverage, loadTypescript, type Field } from "./ws-client-fields-coverage.ts";

const ts = loadTypescript();
const F = (type: string, field: string, required = false): Field => ({ socket: "/ws/chat", type, field, required });
const fields = [F("message", "(frame)", true), F("message", "content", true), F("message", "replyTo"), F("message", "images")];
const run = (text: string, baseline: Record<string, string> = {}, list = fields) => coverage(ts, list, baseline, [{ name: "suite.mjs", text }]);
const key = (field: string, type = "message") => "/ws/chat " + type + " " + field;
const notCovered = (k: string) => "NOT COVERED: " + k + " is sent by no paired suite with a value other than null; add a case (or, with a reason, a baseline entry)";

describe("what counts as sending a field", () => {
  test("a frame written inline in a send call", () => {
    const r = run(`ws.send(JSON.stringify({ type: "message", content: "hi", replyTo: ref, images: [{ data: "x" }] }));`);
    expect(r.failures).toEqual([]);
    expect(r.found.get(key("replyTo"))).toEqual(["suite.mjs:1"]);
  });
  test("null, undefined, an empty string or list is not a value", () => {
    const r = run(`ws.send(JSON.stringify({ type: "message", content: "hi", replyTo: null, images: [] }));\nsock.send({ type: "message", content: "", replyTo: undefined, images: void 0 });`);
    expect(r.failures.sort()).toEqual([notCovered(key("images")), notCovered(key("replyTo"))]);
  });
  test("a frame that is never sent does not count", () => {
    const r = run(`const frame = { type: "message", content: "hi", replyTo: ref, images: [1] };\nfixture.reply({ type: "message", content: "hi" });`);
    expect(r.found.size).toBe(0);
  });
  test("a builder whose call is sent, its spread parameter read at the call", () => {
    const r = run(`const msg = (content, extra = {}) => ({ type: "message", content, ...extra });\nws.send(msg("a", { replyTo: ref }));\nws.send(msg("b", { images: imgs }));`);
    expect(r.failures).toEqual([]);
    expect(r.found.get(key("images"))).toEqual(["suite.mjs:3"]);
  });
  test("a sender of this file: its parameter is put on the socket", () => {
    const r = run(`function raw(frame) { ws.send(JSON.stringify(frame)); }\nasync function ask(chat, frame) { raw(frame); }\nask(c, { type: "message", content: "a", replyTo: r, images: [i] });`);
    expect(r.failures).toEqual([]);
  });
  test("a frame built inside the sender, spreading the sender's own parameter", () => {
    const r = run(`const chat = { send(content, extra) { ws.send(JSON.stringify({ type: "message", content, ...extra })); } };\nchat.send("a", { replyTo: r, images: [i] });`);
    expect(r.failures).toEqual([]);
  });
  test("an open spread credits the file's literals that are only that frame's fields with a required one", () => {
    const list = [F("tab_open_result", "(frame)", true), F("tab_open_result", "requestId", true), F("tab_open_result", "opened", true), F("tab_open_result", "error")];
    const sent = `ws.send(JSON.stringify({ type: "tab_open_result", requestId, ...a }));\n`;
    expect(coverage(ts, list, {}, [{ name: "s.mjs", text: sent + `run(() => ({ opened: false, error: "no" }));` }]).failures).toEqual([]);
    for (const answer of [`run(function () { return cond ? { opened: true } : { opened: false, error: "no" }; });`, `run(() => [{ opened: true }, { opened: false, error: "no" }][n++]);`, `run("refuses", { open_tab: { opened: false, error: "no" } });`]) {
      expect(coverage(ts, list, {}, [{ name: "s.mjs", text: sent + answer }]).failures).toEqual([]);
    }
    // Without a required field of the frame, with a key the frame does not have, or not given back by a function, a
    // literal is not taken for it.
    for (const other of [`run(() => ({ error: "no" }));`, `run(() => ({ opened: false, error: "no", extra: 1 }));`, `const kept = { opened: false, error: "no" };`, `log({ opened: false, error: "no" });`]) {
      expect(coverage(ts, list, {}, [{ name: "s.mjs", text: sent + other }]).failures.sort()).toEqual([notCovered(key("error", "tab_open_result")), notCovered(key("opened", "tab_open_result"))]);
    }
  });
});

describe("when the check is red", () => {
  const all = `ws.send(JSON.stringify({ type: "message", content: "hi", replyTo: ref, images: [i] }));`;
  test("a new field no suite sends", () => {
    expect(run(all, {}, [...fields, F("message", "voiceNote")]).failures).toEqual([notCovered(key("voiceNote"))]);
  });
  test("a field taken out of the baseline before a suite sends it", () => {
    const text = `ws.send(JSON.stringify({ type: "message", content: "hi", images: [i] }));`;
    expect(run(text, { [key("replyTo")]: "no case yet" }).failures).toEqual([]);
    expect(run(text, {}).failures).toEqual([notCovered(key("replyTo"))]);
  });
  test("a baseline entry a suite sends now, one the list no longer has, one without a reason", () => {
    const r = run(all, { [key("replyTo")]: "old", [key("gone")]: "x" });
    expect(r.failures.map((f) => f.split(":")[0]).sort()).toEqual(["BASELINE STALE", "BASELINE UNKNOWN"]);
    const r2 = run(`ws.send(JSON.stringify({ type: "message", content: "hi", replyTo: ref }));`, { [key("images")]: " " });
    expect(r2.failures).toEqual(["BASELINE NO REASON: " + key("images")]);
  });
});
