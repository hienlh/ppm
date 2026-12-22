/**
 * The card an AI's create_session asks with: a chat on Codex (or moved from Codex to Claude) is a
 * create card like any other, with a line saying what the work is, also when an older server put the
 * kind of work in the card's `kind`. And the setting that lets a project's manager chat skip it.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { installDom, mount, uninstallDom } from "./helpers/react-dom";
import {
  SESSION_COLLAB_APPROVAL, SESSION_WORK_KINDS, sessionCollabAnswersFor, sessionCollabApprovalInput,
  type SessionCollabApprovalInput,
} from "../../src/shared/session-collab";
import { workKindText } from "../../src/web/lib/session-collab-card-text";
import { parseSessionCollabPatch, resolveSessionCollabSettings } from "../../src/shared/session-collab-settings";

installDom();
afterAll(uninstallDom);

const { CollabApprovalCard } = await import("../../src/web/components/chat/collab-approval-card");

const codex = {
  kind: "create", title: "Fix the login", providerId: "codex", model: "gpt-6-astra", effort: null,
  task: "Fix the login page", depth: 1, workKind: "code",
};
const read = (input: unknown) => sessionCollabApprovalInput(SESSION_COLLAB_APPROVAL, input);

async function textOf(input: SessionCollabApprovalInput): Promise<string> {
  const view = await mount(<CollabApprovalCard requestId="r1" input={input} />);
  const text = view.container.textContent ?? "";
  await view.unmount();
  return text;
}

describe("reading a create card", () => {
  it("keeps a Codex create as it came", () => {
    expect(read(codex)).toEqual(codex as never);
  });

  it("reads an older card, with the kind of work in `kind`, as the same create", () => {
    for (const kind of SESSION_WORK_KINDS) {
      const { workKind: _, ...old } = codex;
      expect(read({ ...old, kind })).toEqual({ ...codex, workKind: kind } as never);
    }
  });

  it("does not take an unknown kind, or a kind of work with no title, for a create", () => {
    expect(read({ ...codex, kind: "research" })).toBeNull();
    expect(read({ kind: "code" })).toBeNull();
  });

  it("offers the same answers for both shapes, and one at a time for more rights or the Assistant", () => {
    const old = read({ ...codex, kind: "code" })!;
    expect(sessionCollabAnswersFor(old)).toEqual(["allow_once", "allow_session", "deny"]);
    expect(sessionCollabAnswersFor(read({ ...codex, kind: "code", askedBy: "assistant" })!)).toEqual(["allow_once", "deny"]);
    expect(sessionCollabAnswersFor(read({ ...codex, moreRightsThanCreator: { creatorMode: "default" } })!)).toEqual(["allow_once", "deny"]);
  });
});

describe("the create card", () => {
  it("says the title, provider, model, kind of work and task of a Codex create", async () => {
    const text = await textOf(read({ ...codex, workKind: "media", kindReason: "needs image generation" })!);
    for (const part of ["The AI wants to create a session", "Fix the login", "Codex", "gpt-6-astra", "Kind of work: Images, video or audio (needs image generation)", "Fix the login page"]) {
      expect(text).toContain(part);
    }
    expect(text).not.toContain("session_collab");
  });

  it("says where a moved create was asked for, where it starts and why", async () => {
    const text = await textOf(read({ ...codex, providerId: "claude", model: null, routed: { from: "codex", to: "claude", reason: "Codex reserve reached: 75%" } })!);
    expect(text).toContain("Asked for on Codex, starts on Claude. Codex reserve reached: 75%");
  });

  it("draws an older card the same as a new one, and a Claude create without the line", async () => {
    const { workKind: _, ...plain } = codex;
    expect(await textOf(read({ ...plain, kind: "code" })!)).toBe(await textOf(read(codex)!));
    expect(await textOf(read({ ...plain, providerId: "claude" })!)).not.toContain("Kind of work");
  });

  it("names every kind of work in words, and an unknown one as it is", () => {
    for (const workKind of SESSION_WORK_KINDS) expect(workKindText({ workKind })).not.toBe(workKind);
    expect(workKindText({ workKind: "research" })).toBe("research");
    expect(workKindText({})).toBeNull();
  });
});

describe("askBeforeManagerCreate", () => {
  it("is on unless switched off", () => {
    expect(resolveSessionCollabSettings({}).askBeforeManagerCreate).toBe(true);
    expect(resolveSessionCollabSettings({ askBeforeManagerCreate: "no" }).askBeforeManagerCreate).toBe(true);
    expect(resolveSessionCollabSettings({ askBeforeManagerCreate: false })).toMatchObject({ askBeforeCreate: true, askBeforeManagerCreate: false });
  });

  it("saves as a boolean only", () => {
    expect(parseSessionCollabPatch({ askBeforeManagerCreate: false })).toEqual({ ok: true, patch: { askBeforeManagerCreate: false } });
    expect(parseSessionCollabPatch({ askBeforeManagerCreate: 0 })).toEqual({ ok: false, error: "session_collab.askBeforeManagerCreate must be a boolean" });
  });
});
