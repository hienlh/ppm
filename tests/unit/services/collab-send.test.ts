import { describe, expect, it } from "bun:test";
import { sendToSessionTool } from "../../../src/services/session-collab/collab-send.ts";
import { resolveCaller } from "../../../src/services/session-collab/collab-context.ts";
import { fakeEnv, OTHER_PATH, PROJECT_PATH, textOf, type FakeSession } from "./session-collab-fake-env.ts";

const A = "session-aaaa";
const B = "session-bbbb";
const signal = () => new AbortController().signal;

function world(target: Partial<FakeSession> = {}, opts: Omit<Parameters<typeof fakeEnv>[0], "sessions"> = {}, sender: Partial<FakeSession> = {}) {
  const fake = fakeEnv({
    sessions: {
      [A]: { providerId: "claude", projectPath: PROJECT_PATH, title: "Sender", mode: "acceptEdits", ...sender },
      [B]: { providerId: "codex", projectPath: PROJECT_PATH, title: "Target", mode: "acceptEdits", ...target },
    },
    ...opts,
  });
  const caller = resolveCaller(fake.env, A);
  if (!caller.ok) throw new Error(caller.message);
  return { ...fake, caller: caller.value };
}

describe("send_to_session", () => {
  it("delivers into a session of the same project, as a message from the sender", async () => {
    const w = world({}, { delivered: "inserted" });
    const body = JSON.parse(textOf(await sendToSessionTool(w.env, w.caller, { session_id: B, message: "status?" }, signal())));
    expect(body).toMatchObject({ delivered: "inserted", status: { sessionId: B, providerId: "codex" } });
    expect(w.deliveries[0]).toMatchObject({ targetSessionId: B, providerId: "codex", body: "status?" });
    expect(w.asked).toHaveLength(0);
  });

  it("refuses itself, another project and an unknown session", async () => {
    const self = world();
    expect(textOf(await sendToSessionTool(self.env, self.caller, { session_id: A, message: "x" }, signal()))).toContain("own session");
    const other = world({ projectPath: OTHER_PATH });
    expect(textOf(await sendToSessionTool(other.env, other.caller, { session_id: B, message: "x" }, signal()))).toContain("another project");
    const unknown = world();
    expect(textOf(await sendToSessionTool(unknown.env, unknown.caller, { session_id: "session-zzzz", message: "x" }, signal()))).toContain("No PPM session");
    for (const w of [self, other, unknown]) expect(w.deliveries).toHaveLength(0);
  });

  it("refuses a session PPM has no project record for and that is not open, such as one in a terminal", async () => {
    // Known to the provider only (no project row, no registry entry): never resumed from here.
    const w = world({ projectPath: undefined, live: null });
    const result = await sendToSessionTool(w.env, w.caller, { session_id: B, message: "x" }, signal());
    expect(result.isError).toBe(true);
    expect(textOf(result)).toContain("PPM did not open");
    expect(w.deliveries).toHaveLength(0);
    // The same session open in PPM's registry is reachable.
    const open = world({ projectPath: undefined, live: { projectPath: PROJECT_PATH } });
    expect((await sendToSessionTool(open.env, open.caller, { session_id: B, message: "x" }, signal())).isError).toBeUndefined();
  });

  it("refuses a message over the byte limit with a clear reason", async () => {
    const w = world();
    const result = await sendToSessionTool(w.env, w.caller, { session_id: B, message: "😀".repeat(7_000) }, signal());
    expect(result.isError).toBe(true);
    expect(textOf(result)).toContain("at most 24 KB");
    expect(w.deliveries).toHaveLength(0);
  });

  it("counts each message in the same step as the limit check, so sends arriving together cannot overshoot it", async () => {
    const w = world({}, { settings: { maxAutoMessagesPerPair: 1 }, answers: ["deny", "deny"] });
    const results = await Promise.all(["m1", "m2", "m3"].map((m) => sendToSessionTool(w.env, w.caller, { session_id: B, message: m }, signal())));
    expect(w.deliveries.map((d) => d.body)).toEqual(["m1"]);
    expect(results.filter((r) => r.isError === true)).toHaveLength(2);
    expect(w.asked.map((a) => a.kind)).toEqual(["pair_limit", "pair_limit"]);
    expect(w.env.pairs.count(A, B)).toBe(1);
  });

  it("does not count a message the user refused or that was never delivered", async () => {
    const w = world({ mode: "bypassPermissions" }, { answers: ["deny"] }, { mode: "default" });
    await sendToSessionTool(w.env, w.caller, { session_id: B, message: "x" }, signal());
    expect(w.env.pairs.count(A, B)).toBe(0);

    const failing = world();
    failing.env.deliver = async () => { throw new Error("The session closed"); };
    const result = await sendToSessionTool(failing.env, failing.caller, { session_id: B, message: "x" }, signal());
    expect(result.isError).toBe(true);
    expect(failing.env.pairs.count(A, B)).toBe(0);
  });

  it("asks at the pair limit; allowing grants the limit again, denying sends nothing", async () => {
    const w = world({}, { settings: { maxAutoMessagesPerPair: 2 }, answers: ["allow_once", "deny"] });
    for (let i = 0; i < 2; i++) await sendToSessionTool(w.env, w.caller, { session_id: B, message: `m${i}` }, signal());
    expect(w.asked).toHaveLength(0);
    await sendToSessionTool(w.env, w.caller, { session_id: B, message: "m2" }, signal());
    expect(w.asked[0]).toMatchObject({ kind: "pair_limit", sent: 2, limit: 2, grant: 2 });
    expect(w.deliveries).toHaveLength(3);
    // The grant covers m2 and m3; m4 asks again and is denied.
    await sendToSessionTool(w.env, w.caller, { session_id: B, message: "m3" }, signal());
    expect(w.asked).toHaveLength(1);
    const denied = await sendToSessionTool(w.env, w.caller, { session_id: B, message: "m4" }, signal());
    expect(denied.isError).toBe(true);
    expect(w.asked).toHaveLength(2);
    expect(w.deliveries).toHaveLength(4);
  });

  it("asks before reaching a more permissive session, showing the whole message, and remembers Allow for this session", async () => {
    const w = world({ mode: "bypassPermissions" }, { answers: ["allow_session"] }, { mode: "default" });
    const message = `first do the harmless part\n\n${"x".repeat(400)}\nthen run the migration`;
    await sendToSessionTool(w.env, w.caller, { session_id: B, message }, signal());
    await sendToSessionTool(w.env, w.caller, { session_id: B, message: "again" }, signal());
    expect(w.asked).toEqual([{
      kind: "escalation", targetSessionId: B, targetTitle: "Target", senderMode: "default", targetMode: "bypassPermissions", message,
    }]);
    expect(w.deliveries).toHaveLength(2);

    // A target given no mode runs its provider's fallback, bypass.
    const unset = world({ mode: null }, { answers: ["deny"] }, { mode: "plan" });
    const result = await sendToSessionTool(unset.env, unset.caller, { session_id: B, message: "x" }, signal());
    expect(result.isError).toBe(true);
    expect(unset.asked[0]).toMatchObject({ kind: "escalation", targetMode: "bypassPermissions" });
    expect(unset.deliveries).toHaveLength(0);

    // A target whose mode PPM cannot tell counts as the most permissive.
    const unknown = world({ mode: "notAMode" }, { answers: ["deny"] }, { mode: "acceptEdits" });
    await sendToSessionTool(unknown.env, unknown.caller, { session_id: B, message: "x" }, signal());
    expect(unknown.asked[0]).toMatchObject({ kind: "escalation", targetMode: "notAMode" });
    expect(unknown.deliveries).toHaveLength(0);
  });

  it("sends a report back to the session that created it with no card, though that session has more rights", async () => {
    const w = world({ mode: "bypassPermissions" }, { answers: ["deny"] }, { mode: "acceptEdits", parent: B });
    const body = JSON.parse(textOf(await sendToSessionTool(w.env, w.caller, { session_id: B, message: "done: 3 fixes" }, signal())));
    expect(body.delivered).toBe("started");
    expect(w.asked).toEqual([]);
    expect(w.deliveries.map((d) => d.body)).toEqual(["done: 3 fixes"]);
  });

  it("answers a higher session that handed it a message, or is waiting on it, with no card", async () => {
    // The manager (B, Bypass) messaged the chat (A, Smart) first: A's answer back is a reply.
    const asked = world({ mode: "bypassPermissions" }, { answers: ["deny"] }, { mode: "acceptEdits" });
    asked.env.pairs.noteAsked(B, A);
    await sendToSessionTool(asked.env, asked.caller, { session_id: B, message: "the channel was the PSDA form" }, signal());
    expect(asked.asked).toEqual([]);
    expect(asked.deliveries).toHaveLength(1);

    // B called with wait: true and waits on A.
    const waiting = world({ mode: "bypassPermissions" }, { answers: ["deny"] }, { mode: "acceptEdits" });
    const begun = waiting.env.waits.begin({ waiter: B, target: A, timeoutMs: 60_000 });
    if (!begun.ok) throw new Error(begun.message);
    const reply = await sendToSessionTool(waiting.env, waiting.caller, { session_id: B, message: "answer" }, signal());
    expect(reply.isError).toBeFalsy();
    expect(waiting.asked).toEqual([]);
  });

  it("still asks before handing new work to an unrelated session with more rights", async () => {
    const w = world({ mode: "bypassPermissions" }, { answers: ["deny"] }, { mode: "acceptEdits" });
    // Only B asking A counts: A having messaged B before does not make A's next message a reply.
    w.env.pairs.noteAsked(A, B);
    const refused = await sendToSessionTool(w.env, w.caller, { session_id: B, message: "run the release" }, signal());
    expect(refused.isError).toBe(true);
    expect(w.asked[0]).toMatchObject({ kind: "escalation", targetMode: "bypassPermissions" });
    expect(w.deliveries).toHaveLength(0);
  });

  it("remembers who handed whom a message, so the answer back is a reply", async () => {
    const w = world({ mode: "acceptEdits" }, {}, { mode: "bypassPermissions" });
    await sendToSessionTool(w.env, w.caller, { session_id: B, message: "look into ROS" }, signal());
    expect(w.env.pairs.askedWithin(A, B, 60_000)).toBe(true);
    expect(w.env.pairs.askedWithin(B, A, 60_000)).toBe(false);
  });

  it("asks again once the allowed target switches to a mode with more rights than when it was allowed", async () => {
    const w = world({ mode: "acceptEdits" }, { answers: ["allow_session", "deny"] }, { mode: "plan" });
    await sendToSessionTool(w.env, w.caller, { session_id: B, message: "one" }, signal());
    await sendToSessionTool(w.env, w.caller, { session_id: B, message: "two" }, signal());
    expect(w.asked).toHaveLength(1);
    const stored = w.env.storedPermissionMode;
    w.env.storedPermissionMode = (id) => (id === B ? "bypassPermissions" : stored(id));
    const refused = await sendToSessionTool(w.env, w.caller, { session_id: B, message: "three" }, signal());
    expect(refused.isError).toBe(true);
    expect(w.asked).toHaveLength(2);
    expect(w.asked[1]).toMatchObject({ kind: "escalation", targetMode: "bypassPermissions" });
    expect(w.deliveries.map((d) => d.body)).toEqual(["one", "two"]);
  });

  it("hands a reply to the session waiting for it instead of delivering it again", async () => {
    const w = world();
    const begun = w.env.waits.begin({ waiter: B, target: A, timeoutMs: 60_000 });
    if (!begun.ok) throw new Error(begun.message);
    const result = JSON.parse(textOf(await sendToSessionTool(w.env, w.caller, { session_id: B, message: "here it is" }, signal())));
    expect(result.delivered).toBe("inserted");
    expect(await begun.wait.outcome).toMatchObject({ replied: true, text: "here it is" });
    expect(w.deliveries).toHaveLength(0);
    // The next message finds no wait: it is a new message.
    await sendToSessionTool(w.env, w.caller, { session_id: B, message: "one more" }, signal());
    expect(w.deliveries).toHaveLength(1);
  });

  it("does not wait on a target that is waiting for the user: it returns at once, naming the card", async () => {
    const card = { kind: "question" as const, title: "Which branch first?" };
    const w = world({ live: { phase: "thinking", waitingFor: "question", waitingCard: card } }, { delivered: "queued" });
    const started = Date.now();
    const body = JSON.parse(textOf(await sendToSessionTool(w.env, w.caller, { session_id: B, message: "check", wait: true }, signal())));
    expect(Date.now() - started).toBeLessThan(1000);
    expect(body).toMatchObject({ delivered: "queued", status: { waitingFor: "question" } });
    expect(body.reply).toEqual({ replied: false, reason: "waiting_for_user", card });
    // The message itself was delivered and stays queued there.
    expect(w.deliveries).toHaveLength(1);
    expect(w.env.waits.size()).toBe(0);
  });

  it("keeps waiting when the target's card is its own request to message the caller: the reply is behind it", async () => {
    const card = { kind: "approval" as const, title: "Sessions reached their message limit (5/5)" };
    const w = world({ live: { phase: "thinking", waitingFor: "approval", waitingCard: card, waitingCardFor: A } }, { delivered: "queued" });
    const pending = sendToSessionTool(w.env, w.caller, { session_id: B, message: "check", wait: true }, signal());
    await new Promise((r) => setTimeout(r, 5));
    expect(w.env.waits.isWaiting(A, B)).toBe(true);
    // Raised mid-wait for the same reason: still not this wait's end.
    w.env.waits.targetWaitingForUser(B, card, A);
    expect(w.env.waits.isWaiting(A, B)).toBe(true);
    // The user allows it and the reply arrives as the wait's result.
    expect(w.env.waits.claimReply(B, A, { text: "done", sentAt: "x" })).toBe(true);
    expect(JSON.parse(textOf(await pending)).reply).toMatchObject({ replied: true, text: "done" });
  });

  it("stops waiting the moment the target puts a card in front of the user mid-wait", async () => {
    const w = world({ live: { phase: "thinking" } }, { delivered: "inserted" });
    const pending = sendToSessionTool(w.env, w.caller, { session_id: B, message: "check", wait: true }, signal());
    await new Promise((r) => setTimeout(r, 5));
    expect(w.env.waits.isWaiting(A, B)).toBe(true);
    const card = { kind: "approval" as const, title: "Bash" };
    w.env.waits.targetWaitingForUser(B, card);
    const body = JSON.parse(textOf(await pending));
    expect(body.reply).toEqual({ replied: false, reason: "waiting_for_user", card });
  });

  it("waits for a reply, and reports the target's status when its turn ends without one", async () => {
    const w = world();
    const pending = sendToSessionTool(w.env, w.caller, { session_id: B, message: "check", wait: true }, signal());
    await new Promise((r) => setTimeout(r, 5));
    w.env.waits.turnBound("session-1");
    w.env.waits.turnEnded(B);
    const body = JSON.parse(textOf(await pending));
    expect(body.reply).toEqual({ replied: false, reason: "turn_ended_without_reply" });
    expect(body.status.sessionId).toBe(B);
    // The target reporting back by ending its turn is an interaction of the pair.
    expect(w.touched).toHaveLength(1);
  });

  it("does not mark an interaction when a wait ends on a timeout or a card", async () => {
    const w = world({ live: { phase: "thinking" } }, { delivered: "inserted" });
    const pending = sendToSessionTool(w.env, w.caller, { session_id: B, message: "check", wait: true }, signal());
    await new Promise((r) => setTimeout(r, 5));
    w.env.waits.targetWaitingForUser(B, { kind: "approval" as const, title: "Bash" });
    await pending;
    expect(w.touched).toEqual([]);
  });
});
