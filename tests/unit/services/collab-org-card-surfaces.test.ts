/**
 * The agent org chart's session-tool card away from PPM's own card component: what a surface that
 * cannot draw it (Telegram, a notification, another chat's wait) is told. It must carry the whole
 * role or change, be answered once or not at all, and never be something a remembered approval can
 * answer for the user.
 */
import { describe, expect, it } from "bun:test";
import { decidingInput } from "../../../src/services/chat-control/approval-deciding-input.ts";
import { collabApprovalTitle, describeApprovalInput } from "../../../src/services/notification-format.ts";
import { waitingCardOf } from "../../../src/services/session-collab/collab-waiting-card.ts";
import { createAgentSummary, updateMemberSummary } from "../../../src/services/org/org-agent-cards.ts";
import { approvalPatternFor } from "../../../src/shared/remembered-approval-pattern.ts";
import {
  SESSION_COLLAB_APPROVAL, sessionCollabAnswersFor, sessionCollabApprovalInput, type SessionCollabApprovalInput,
} from "../../../src/shared/session-collab.ts";

const create: SessionCollabApprovalInput = {
  kind: "org", action: "create_agent",
  summary: createAgentSummary({
    projectName: "app", title: "Mail manager", icon: "send", department: "Ops", reportsTo: "QL app", askedBy: "QL app",
    providerId: "claude", permissionMode: "bypassPermissions", task: "Go through the inbox.", rules: "- never send without asking",
  }),
};
const update: SessionCollabApprovalInput = {
  kind: "org", action: "update_member",
  summary: updateMemberSummary({
    projectName: "app", agent: "Reviewer", askedBy: "QL app",
    changes: [{ label: "Title", from: "Reviewer", to: "Release manager" }, { label: "Reports to", from: "QL app", to: "Tester" }],
  }),
};

describe("the card's summary", () => {
  it("states the whole new agent: where it sits, what it runs as, its task and its rules, with a warning for bypass", () => {
    const s = create.kind === "org" ? create.summary : null;
    expect(s?.headline).toBe('Create the agent "Mail manager" in app: a chat with a lasting role in the team');
    expect(s?.facts).toEqual(expect.arrayContaining([
      { label: "Department", value: "Ops" }, { label: "Reports to", value: "QL app" }, { label: "Runs on", value: "Claude · Bypass permissions" },
    ]));
    expect(s?.body?.text).toBe("Go through the inbox.\n\n--- Rules for this agent ---\n- never send without asking");
    expect(s?.warning).toContain("without asking");
  });

  it("says each change as from → to, and leaves a department out when there is none", () => {
    expect(update.kind === "org" && update.summary.facts).toEqual([
      { label: "Project", value: "app" }, { label: "Asked by", value: "QL app" },
      { label: "Title", value: "Reviewer → Release manager" }, { label: "Reports to", value: "QL app → Tester" },
    ]);
    const bare = createAgentSummary({ projectName: "app", title: "T", icon: "bot", department: null, reportsTo: "PPM Assistant", askedBy: "PPM Assistant", providerId: "codex", permissionMode: "default", task: "x", rules: null });
    expect(bare.facts.some((f) => f.label === "Department")).toBe(false);
    expect(bare.warning).toBeUndefined();
    expect(bare.body).toEqual({ label: "Task", text: "x", format: "text" });
  });
});

describe("what other surfaces get", () => {
  it("is recognised only with a summary, and answered once or not at all", () => {
    expect(sessionCollabApprovalInput(SESSION_COLLAB_APPROVAL, create)).toEqual(create);
    expect(sessionCollabApprovalInput(SESSION_COLLAB_APPROVAL, { kind: "org", action: "create_agent" })).toBeNull();
    expect(sessionCollabApprovalInput(SESSION_COLLAB_APPROVAL, { kind: "org", action: "create_agent", summary: { headline: 4 } })).toBeNull();
    expect(sessionCollabAnswersFor(create)).toEqual(["allow_once", "deny"]);
    expect(sessionCollabAnswersFor("org")).toEqual(["allow_once", "deny"]);
  });

  it("gives Telegram the whole deciding input, complete", () => {
    const d = decidingInput({ tool: SESSION_COLLAB_APPROVAL, input: create });
    expect(d).toMatchObject({ kind: "endpoint", title: expect.stringContaining("Mail manager"), complete: true, label: "Task, then the rules it starts with" });
    expect(d.text).toContain("never send without asking");
    expect(d.facts).toEqual(expect.arrayContaining([{ label: "Reports to", value: "QL app" }]));
  });

  it("titles a notification and a waiting chat's card, and puts none of the rules in a notification", () => {
    expect(collabApprovalTitle(create)).toBe('AI asks: Create the agent "Mail manager" in app: a chat with a lasting role in the team');
    expect(collabApprovalTitle(update)).toBe('AI asks: Change the agent "Reviewer" in app');
    expect(describeApprovalInput(SESSION_COLLAB_APPROVAL, create).detail).toBe("Open the chat in PPM to read it and answer.");
    expect(waitingCardOf({ tool: SESSION_COLLAB_APPROVAL, input: update })).toEqual({ kind: "approval", title: 'AI asks: Change the agent "Reviewer" in app' });
  });

  it("can never be remembered: a rule the user made cannot answer for them", () => {
    expect(approvalPatternFor({ tool: SESSION_COLLAB_APPROVAL, input: create, projectPath: "/work/app" })).toBeNull();
    expect(approvalPatternFor({ tool: SESSION_COLLAB_APPROVAL, input: update, projectPath: "/work/app" })).toBeNull();
  });
});
