/**
 * The cards of a message PPM took to another project's manager (ppm/475): `send_to_session` with `for_project` or a
 * task of another project (`routedTo` in its answer), `message_manager` with `forward`, and the bubble that names who
 * wrote a routed message. Each reader is fed the server's real answers, an error, and odd output: a missing or odd
 * field falls back to the input, never "undefined".
 */
import { afterAll, expect, it } from "bun:test";
import { installDom, uninstallDom } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { routedToText, sessionCollabToolCall, sessionCollabToolResult } = await import("../../src/web/lib/session-collab-tool-call");
const { aiMessageToolSummary } = await import("../../src/web/lib/ppm-tool-summaries-ai-messages");
const { fromSessionSenderName } = await import("../../src/web/components/chat/from-session-bubble");

const SEND = "mcp__ppm-sessions__send_to_session";

it("a send with for_project alone is still a send_to_session call, under either provider's name", () => {
  const call = sessionCollabToolCall(SEND, { for_project: "ppm", message: "Thang replied." });
  expect(call).toEqual({ tool: "send_to_session", sessionId: "", message: "Thang replied.", wait: false, forProject: "ppm" });
  const codex = sessionCollabToolCall("ppm_sessions:send_to_session", { server: "ppm_sessions", tool: "send_to_session", arguments: { for_project: "ppm", message: "x" } });
  expect(codex?.tool).toBe("send_to_session");
  expect(sessionCollabToolCall(SEND, { message: "no target" })).toBeNull();
});

it("routedTo reads the server's answers: delivered, handed to the Assistant, refused", () => {
  const answer = (routedTo: unknown) => sessionCollabToolResult(JSON.stringify({ routedTo }))?.routedTo;
  const delivered = answer({ state: "queued", id: "m1", project: "ppm", target: { project: "ppm", sessionId: "s", title: "QL PPM" } });
  expect(delivered).toEqual({ project: "ppm", state: "delivered" });
  expect(routedToText(delivered!)).toBe("PPM took it to ppm's manager chat: it is about that project.");
  const handed = answer({ state: "handed_to_assistant", project: "ppm", reason: "Project \"ppm\" has no manager chat", messageId: "m2" });
  expect(routedToText(handed!)).toContain("so PPM gave it to the PPM Assistant");
  expect(routedToText(handed!)).toContain("has no manager chat");
  const refused = answer({ state: "refused", project: "nxsys", reason: "Refused: these words came from project \"nxsys\"" });
  expect(routedToText(refused!)).toBe("Not sent to nxsys's manager chat (Refused: these words came from project \"nxsys\").");
});

it("an odd routedTo is no routedTo, and nothing reads undefined", () => {
  for (const odd of [null, "ppm", { state: "queued" }, { project: "ppm", state: "lost" }, { project: "", state: "queued" }]) {
    expect(sessionCollabToolResult(JSON.stringify({ routedTo: odd, delivered: "queued" }))?.routedTo).toBeUndefined();
  }
  const r = sessionCollabToolResult(JSON.stringify({ routedTo: { project: "ppm", state: "refused" } }))!.routedTo!;
  expect(routedToText(r)).toBe("Not sent to ppm's manager chat.");
  expect(sessionCollabToolResult("not json")).toBeNull();
});

it("message_manager with forward reads as passing it on, with what came of it", () => {
  const ctx = (text: string, isError = false) => ({ tool: "message_manager", args: { project: "ppm", text: "Thang replied.", forward: { from: "s1" } }, text, isError, ok: !isError });
  const done = aiMessageToolSummary(ctx(JSON.stringify({ state: "queued", id: "m1", project: "ppm", target: { project: "ppm", sessionId: "mgr", title: "QL PPM" } })))!;
  expect(done.label).toBe("Passed on to ppm's manager");
  expect(done.detail).toBe("Thang replied. · delivered");
  const handed = aiMessageToolSummary(ctx(JSON.stringify({ state: "handed_to_assistant", project: "ppm", reason: "no manager chat" })))!;
  expect(handed.detail).toContain("not delivered: the Assistant was told");
  const back = aiMessageToolSummary(ctx(JSON.stringify({ state: "refused", reason: "Refused: these words came from project \"ppm\"" }), true))!;
  expect(back.detail).toContain("refused: Refused: these words came from project");
  const odd = aiMessageToolSummary(ctx("{}"))!;
  expect(odd.detail).toBe("Thang replied.");
  expect(JSON.stringify([done, handed, back, odd])).not.toContain("undefined");
  const plain = aiMessageToolSummary({ ...ctx(""), args: { project: "ppm", text: "hi" } })!;
  expect(plain.label).toBe("Message to ppm's manager");
});

it("the bubble names who wrote a routed message and how it came", () => {
  const from = { title: "QL Nxsys", projectName: "nxsys" };
  expect(fromSessionSenderName({ ...from, kind: "routed", via: "auto" }, "Miu")).toBe("QL Nxsys · manager of nxsys · passed on by PPM");
  expect(fromSessionSenderName({ ...from, kind: "routed", via: "forward" }, "Miu")).toBe("QL Nxsys · manager of nxsys · passed on");
  expect(fromSessionSenderName({ title: "QL Slack", projectName: "nxsys", kind: "routed", via: "route" }, "Miu")).toBe("QL Slack · nxsys");
  expect(fromSessionSenderName({ title: "QL Slack", projectName: "nxsys", kind: "routed" }, "Miu")).toBe("QL Slack · nxsys");
});
