/**
 * The pair-limit card: it may be allowed until the task linking the two chats closes when the card
 * names that task, and its count says the window it was counted in (the older wording when an
 * older server sends no window). Also what a project's or pair's limit field saves in Settings.
 */
import { describe, expect, it } from "bun:test";
import { sessionCollabAnswersFor, type SessionCollabPairLimitApproval } from "../../src/shared/session-collab";
import { answerLabel, pairLimitCountText } from "../../src/web/lib/session-collab-card-text";
import {
  parseLimitOverrideDraft, parseSessionCollabPatch, resolveSessionCollabSettings,
} from "../../src/shared/session-collab-settings";

const card: SessionCollabPairLimitApproval = {
  kind: "pair_limit", targetSessionId: "s2", targetTitle: "Reviewer", sent: 20, limit: 20, grant: 10, windowMinutes: 60,
};
const withTask: SessionCollabPairLimitApproval = { ...card, task: { id: "t1", ref: "ppm/270", title: "Timed tasks" } };

describe("pair-limit card answers", () => {
  it("offers allow once and deny when no task links the chats", () => {
    expect(sessionCollabAnswersFor(card)).toEqual(["allow_once", "deny"]);
    expect(sessionCollabAnswersFor("pair_limit")).toEqual(["allow_once", "deny"]);
  });

  it("also offers allowing until the task closes when a task links them", () => {
    expect(sessionCollabAnswersFor(withTask)).toEqual(["allow_once", "allow_session", "deny"]);
    expect(answerLabel(withTask, "allow_session")).toBe("Allow until ppm/270 closes");
    expect(answerLabel(withTask, "allow_once")).toBe("Allow 10 more");
    expect(answerLabel(withTask, "deny")).toBe("Deny");
  });

  it("keeps the other cards' labels", () => {
    const create = { kind: "create" } as Parameters<typeof answerLabel>[0];
    expect(answerLabel(create, "allow_session")).toBe("Allow for this session");
    expect(answerLabel(create, "allow_once")).toBe("Allow once");
  });
});

describe("pairLimitCountText", () => {
  it("counts within the window the card names", () => {
    expect(pairLimitCountText(card)).toBe("have sent each other 20 of 20 automatic messages in the last 60 minutes.");
  });
  it("falls back to the older wording without a window", () => {
    expect(pairLimitCountText({ sent: 3, limit: 5 })).toBe("have sent each other 3 of 5 automatic messages since you last wrote in either.");
  });
});

describe("pair limit settings", () => {
  it("defaults the count window to an hour and clamps it to 5..1440", () => {
    expect(resolveSessionCollabSettings({}).pairLimitWindowMinutes).toBe(60);
    expect(resolveSessionCollabSettings({ pairLimitWindowMinutes: 1 }).pairLimitWindowMinutes).toBe(5);
    expect(resolveSessionCollabSettings({ pairLimitWindowMinutes: 5000 }).pairLimitWindowMinutes).toBe(1440);
  });

  it("reads a limit field: empty drops the override, a number is clamped to 0..200, anything else is refused", () => {
    expect(parseLimitOverrideDraft("")).toBeNull();
    expect(parseLimitOverrideDraft(" 0 ")).toBe(0);
    expect(parseLimitOverrideDraft("250")).toBe(200);
    expect(parseLimitOverrideDraft("-3")).toBe(0);
    expect(parseLimitOverrideDraft("abc")).toBeUndefined();
  });

  it("accepts per-project and per-pair maps in a settings write, null dropping one", () => {
    expect(parseSessionCollabPatch({ projectPairLimits: { ppm: 30, other: null }, pairLimits: { "a|b": 500 } })).toEqual({
      ok: true, patch: { projectPairLimits: { ppm: 30, other: null }, pairLimits: { "a|b": 200 } },
    });
    expect(parseSessionCollabPatch({ pairLimits: { "a|b": "x" } }).ok).toBe(false);
    expect(parseSessionCollabPatch({ pairLimits: [] }).ok).toBe(false);
  });
});
