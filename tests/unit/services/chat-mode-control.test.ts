import { describe, expect, it } from "bun:test";
import {
  childPermissionMode, isModeRaise, parseChatPermissionMode, projectBypassApprovalOf, projectDefaultModeOf, stricterMode,
} from "../../../src/shared/chat-permission-mode.ts";
import {
  changeChatMode, describeModeChange, type ChatModeChangeEnv, type ChatModeTarget,
} from "../../../src/services/chat-mode/chat-mode-change.ts";
import type { CollabApprovalOutcome } from "../../../src/services/session-collab/collab-approval-broker.ts";
import type { SessionCollabModeApproval } from "../../../src/shared/session-collab.ts";
import { sessionCollabAnswersFor, sessionCollabApprovalInput, SESSION_COLLAB_APPROVAL } from "../../../src/shared/session-collab.ts";
import { sessionSetModeTool } from "../../../src/services/session-collab/collab-set-mode.ts";
import { createSessionTool } from "../../../src/services/session-collab/collab-create.ts";
import { resolveCaller } from "../../../src/services/session-collab/collab-context.ts";
import { approvalPatternFor } from "../../../src/shared/remembered-approval-pattern.ts";
import { collabDecidingParts } from "../../../src/services/chat-control/collab-deciding-input.ts";
import { fakeEnv, OTHER_PATH, PROJECT_PATH, textOf } from "./session-collab-fake-env.ts";

const signal = () => new AbortController().signal;

describe("chat permission mode rules", () => {
  it("reads modes by name and by the words a person types", () => {
    expect(parseChatPermissionMode("bypass")).toBe("bypassPermissions");
    expect(parseChatPermissionMode("Ask")).toBe("default");
    expect(parseChatPermissionMode("accept-edits")).toBe("acceptEdits");
    expect(parseChatPermissionMode("acceptEdits")).toBe("acceptEdits");
    expect(parseChatPermissionMode("plan")).toBe("plan");
    expect(parseChatPermissionMode("root")).toBeNull();
    expect(parseChatPermissionMode(3)).toBeNull();
  });

  it("ranks plan < default < acceptEdits < bypass, and treats an unknown current mode as the most permissive", () => {
    expect(isModeRaise("plan", "default")).toBe(true);
    expect(isModeRaise("default", "bypassPermissions")).toBe(true);
    expect(isModeRaise("bypassPermissions", "plan")).toBe(false);
    expect(isModeRaise("acceptEdits", "acceptEdits")).toBe(false);
    expect(isModeRaise(null, "bypassPermissions")).toBe(false);
    expect(stricterMode("acceptEdits", "plan")).toBe("plan");
  });

  it("reads a project's mode for new chats, ignoring anything that is not a mode", () => {
    expect(projectDefaultModeOf({ defaultPermissionMode: "bypassPermissions" })).toBe("bypassPermissions");
    expect(projectDefaultModeOf({ defaultPermissionMode: null })).toBeNull();
    expect(projectDefaultModeOf({ defaultPermissionMode: "root" })).toBeNull();
    expect(projectDefaultModeOf({})).toBeNull();
    expect(projectDefaultModeOf(null)).toBeNull();
  });

  it("gives a created chat its creator's mode, or the higher of that and the project's", () => {
    expect(childPermissionMode("acceptEdits", null)).toBe("acceptEdits");
    expect(childPermissionMode("bypassPermissions", "default")).toBe("bypassPermissions");
    expect(childPermissionMode("plan", "acceptEdits")).toBe("acceptEdits");
    expect(childPermissionMode("default", "bypassPermissions")).toBe("bypassPermissions");
  });

  it("reads the project's Bypass approval, and nothing that is not one", () => {
    expect(projectBypassApprovalOf({ bypassApproval: { at: "2026-11-30T05:00:00Z" } })).toBe("2026-11-30T05:00:00Z");
    expect(projectBypassApprovalOf({ bypassApproval: null })).toBeNull();
    expect(projectBypassApprovalOf({ bypassApproval: true })).toBeNull();
  });
});

/** A chat world for the core: one chat whose mode the card may move while it is open. */
function core(opts: { mode: string; answer?: CollabApprovalOutcome; moveTo?: string; bypassAllowed?: boolean; live?: "next_tool_call" | "safe_point" }) {
  let mode = opts.mode;
  let bypassAllowed = opts.bypassAllowed ?? false;
  const asked: Array<{ askIn: string; input: SessionCollabModeApproval }> = [];
  const applied: string[] = [];
  const recorded: string[] = [];
  const env: ChatModeChangeEnv = {
    currentMode: () => mode,
    approve: async (askIn, input) => {
      asked.push({ askIn, input });
      if (opts.moveTo) mode = opts.moveTo;
      return opts.answer ?? { allowed: true, answer: "allow_once" };
    },
    apply: async (sessionId, next) => {
      applied.push(next);
      mode = next;
      return opts.live ? { sessionId, restart: "none", live: opts.live } : { sessionId, restart: "after-turn" };
    },
    bypassAllowed: () => bypassAllowed,
    recordBypassAllowed: (target) => { recorded.push(target.projectName); bypassAllowed = true; },
  };
  return { env, asked, applied, recorded, setMode: (m: string) => { mode = m; } };
}

const TARGET: ChatModeTarget = { sessionId: "chat-1", providerId: "claude", title: "Fix the build", projectName: "app" };

describe("changing one chat's mode", () => {
  it("lowers a mode at once, with no card", async () => {
    const w = core({ mode: "bypassPermissions" });
    const r = await changeChatMode(w.env, { target: TARGET, mode: "plan", askedBy: "manager", askIn: "manager-1" });
    expect(r).toMatchObject({ ok: true, changed: true, from: "bypassPermissions", to: "plan", raised: false, restart: "after-turn" });
    expect(w.asked).toEqual([]);
    expect(w.applied).toEqual(["plan"]);
    expect(describeModeChange(r, "Fix the build")).toContain("applies from its next turn");
  });

  it("says the change took effect in the running turn when the subprocess took it live", async () => {
    const claude = await changeChatMode(core({ mode: "acceptEdits", live: "next_tool_call" }).env, { target: TARGET, mode: "plan", askedBy: "manager", askIn: "manager-1" });
    expect(claude).toMatchObject({ ok: true, changed: true, restart: "none", live: "next_tool_call" });
    expect(describeModeChange(claude, "Fix the build")).toContain("next step, in the running turn too");
    const codex = await changeChatMode(core({ mode: "acceptEdits", live: "safe_point" }).env, { target: TARGET, mode: "plan", askedBy: "manager", askIn: "manager-1" });
    expect(describeModeChange(codex, "Fix the build")).toContain("stops between two steps");
  });

  it("raises only after the user allows the card, which names both modes and warns about Bypass", async () => {
    const w = core({ mode: "default" });
    const r = await changeChatMode(w.env, { target: TARGET, mode: "bypassPermissions", askedBy: "assistant", askIn: "assistant-1", reason: "It must run the release script." });
    expect(r).toMatchObject({ ok: true, changed: true, raised: true, to: "bypassPermissions" });
    expect(w.asked).toHaveLength(1);
    const { askIn, input } = w.asked[0]!;
    expect(askIn).toBe("assistant-1");
    expect(input).toMatchObject({ kind: "mode", targetSessionId: "chat-1", fromMode: "default", toMode: "bypassPermissions", askedBy: "assistant" });
    expect(input.summary.headline).toContain("Ask before edits → Bypass permissions");
    expect(input.summary.warning).toBeDefined();
    expect(input.summary.body?.text).toBe("It must run the release script.");
    expect(input.summary.facts).toContainEqual(expect.objectContaining({ label: "After this" }));
    expect(w.applied).toEqual(["bypassPermissions"]);
    expect(r).toMatchObject({ allowedBy: "card" });
  });

  it("asks for Bypass once per project: the allowed card covers the project's other chats", async () => {
    const w = core({ mode: "default" });
    await changeChatMode(w.env, { target: TARGET, mode: "bypassPermissions", askedBy: "manager", askIn: "m" });
    expect(w.recorded).toEqual(["app"]);
    w.setMode("plan");
    const second = await changeChatMode(w.env, { target: { ...TARGET, sessionId: "chat-2" }, mode: "bypassPermissions", askedBy: "manager", askIn: "m" });
    expect(second).toMatchObject({ ok: true, changed: true, raised: true, allowedBy: "project" });
    expect(w.asked).toHaveLength(1);
    expect(describeModeChange(second, "Other")).toContain("had allowed Bypass for this project");
  });

  it("still asks for every other raise, and records nothing for one", async () => {
    const w = core({ mode: "plan", bypassAllowed: true });
    const r = await changeChatMode(w.env, { target: TARGET, mode: "acceptEdits", askedBy: "manager", askIn: "m" });
    expect(r).toMatchObject({ allowedBy: "card" });
    expect(w.asked).toHaveLength(1);
    expect(w.recorded).toEqual([]);
  });

  it("records no project approval when the Bypass card is declined", async () => {
    const w = core({ mode: "default", answer: { allowed: false, reason: "denied", message: "no" } });
    await changeChatMode(w.env, { target: TARGET, mode: "bypassPermissions", askedBy: "assistant", askIn: "a" });
    expect(w.recorded).toEqual([]);
  });

  it("changes nothing when the user says no or nobody can be asked", async () => {
    for (const answer of [
      { allowed: false, reason: "denied", message: "The user said no." },
      { allowed: false, reason: "unattended", message: "Nobody is here." },
    ] as CollabApprovalOutcome[]) {
      const w = core({ mode: "plan", answer });
      const r = await changeChatMode(w.env, { target: TARGET, mode: "acceptEdits", askedBy: "cli", askIn: "chat-1" });
      expect(r).toMatchObject({ ok: false, refusal: "not_allowed" });
      expect(w.applied).toEqual([]);
    }
  });

  it("does not apply an allowed raise when the chat's mode moved while the card was open", async () => {
    const w = core({ mode: "default", moveTo: "plan" });
    const r = await changeChatMode(w.env, { target: TARGET, mode: "bypassPermissions", askedBy: "manager", askIn: "m" });
    expect(r).toMatchObject({ ok: false, from: "plan" });
    expect(w.applied).toEqual([]);
  });

  it("reports an unchanged mode, and refuses Assistant chats and chats an extension's policy decides", async () => {
    const same = core({ mode: "acceptEdits" });
    expect(await changeChatMode(same.env, { target: TARGET, mode: "acceptEdits", askedBy: "cli", askIn: "chat-1" }))
      .toMatchObject({ ok: true, changed: false });
    const w = core({ mode: "default" });
    expect(await changeChatMode(w.env, { target: { ...TARGET, assistant: true }, mode: "plan", askedBy: "cli", askIn: "chat-1" }))
      .toMatchObject({ ok: false, refusal: "assistant_session" });
    expect(await changeChatMode(w.env, { target: { ...TARGET, boundByExtension: true }, mode: "plan", askedBy: "cli", askIn: "chat-1" }))
      .toMatchObject({ ok: false, refusal: "bound" });
    expect(w.applied).toEqual([]);
  });
});

describe("the mode card", () => {
  const card: SessionCollabModeApproval = {
    kind: "mode", targetSessionId: "chat-1", targetTitle: "Fix the build", projectName: "app", providerId: "claude",
    fromMode: "default", toMode: "bypassPermissions", askedBy: "manager",
    summary: { headline: "Give \"Fix the build\" more rights", facts: [{ label: "Now", value: "Ask before edits" }], warning: "Bypass runs every tool." },
  };

  it("is answered once or not at all, and is never remembered", () => {
    expect(sessionCollabAnswersFor(card)).toEqual(["allow_once", "deny"]);
    expect(sessionCollabApprovalInput(SESSION_COLLAB_APPROVAL, card)).toEqual(card);
    expect(approvalPatternFor({ tool: SESSION_COLLAB_APPROVAL, input: card })).toBeNull();
  });

  it("reaches Telegram with its headline, facts and warning", () => {
    const parts = collabDecidingParts(card);
    expect(parts.title).toContain("more rights");
    expect(parts.facts).toContainEqual({ label: "Warning", value: "Bypass runs every tool." });
  });

  it("a create card that gives the new chat more rights than its creator is never remembered either", () => {
    const create = { kind: "create", title: "t", providerId: "claude", model: null, task: "x", depth: 1, moreRightsThanCreator: { creatorMode: "default" } };
    expect(approvalPatternFor({ tool: SESSION_COLLAB_APPROVAL, input: create })).toBeNull();
    expect(sessionCollabAnswersFor(create as never)).toEqual(["allow_once", "deny"]);
  });
});

describe("session_set_mode", () => {
  const MANAGER = "manager-chat";
  const WORKER = "worker-chat";
  const STRANGER = "other-project-chat";

  function world(opts: { answers?: Array<"allow_once" | "deny">; managers?: string[]; assistants?: string[]; workerMode?: string } = {}) {
    const fake = fakeEnv({
      sessions: {
        [MANAGER]: { providerId: "claude", projectPath: PROJECT_PATH, title: "QL app", mode: "bypassPermissions" },
        [WORKER]: { providerId: "claude", projectPath: PROJECT_PATH, title: "Worker", mode: opts.workerMode ?? "default" },
        [STRANGER]: { providerId: "claude", projectPath: OTHER_PATH, title: "Elsewhere", mode: "default" },
        assistant: { providerId: "claude", projectPath: PROJECT_PATH, title: "PPM Assistant" },
      },
      answers: opts.answers,
      managers: opts.managers ?? [MANAGER],
      assistants: opts.assistants ?? ["assistant"],
    });
    const modes: Record<string, string> = { [WORKER]: opts.workerMode ?? "default", [MANAGER]: "bypassPermissions" };
    const applied: Array<[string, string]> = [];
    const deps = {
      boundByExtension: () => false,
      change: {
        currentMode: (id: string) => modes[id] ?? "bypassPermissions",
        approve: (askIn: string, input: SessionCollabModeApproval) => fake.env.approve(askIn, input),
        apply: (id: string, mode: string) => { applied.push([id, mode]); modes[id] = mode; return { sessionId: id, restart: "none" as const }; },
      } satisfies ChatModeChangeEnv,
    };
    const callerOf = (id: string) => {
      const c = resolveCaller(fake.env, id);
      if (!c.ok) throw new Error(c.message);
      return c.value;
    };
    return { ...fake, deps, applied, callerOf };
  }

  it("lets a manager chat lower one of its project's chats without a card", async () => {
    const w = world({ workerMode: "bypassPermissions" });
    const r = await sessionSetModeTool(w.env, w.callerOf(MANAGER), { session_id: WORKER, mode: "plan" }, signal(), w.deps);
    expect(r.isError).toBeUndefined();
    expect(JSON.parse(textOf(r))).toMatchObject({ ok: true, changed: true, from: "bypassPermissions", to: "plan", provider: "claude", title: "Worker" });
    expect(w.asked).toEqual([]);
    expect(w.applied).toEqual([[WORKER, "plan"]]);
  });

  it("asks the user in the manager's own chat before giving more rights, and changes nothing on No", async () => {
    const w = world({ answers: ["deny"] });
    const r = await sessionSetModeTool(w.env, w.callerOf(MANAGER), { session_id: WORKER, mode: "bypass", reason: "release" }, signal(), w.deps);
    expect(r.isError).toBe(true);
    expect(JSON.parse(textOf(r))).toMatchObject({ ok: false, refused: "not_allowed", to: "bypassPermissions" });
    expect(w.asked).toEqual([expect.objectContaining({ kind: "mode", askedBy: "manager", toMode: "bypassPermissions" })]);
    expect(w.applied).toEqual([]);
  });

  it("raises once the user allows it", async () => {
    const w = world({ answers: ["allow_once"] });
    const r = await sessionSetModeTool(w.env, w.callerOf(MANAGER), { session_id: WORKER, mode: "acceptEdits" }, signal(), w.deps);
    expect(JSON.parse(textOf(r))).toMatchObject({ ok: true, changed: true, approved_by_user: true });
    expect(w.applied).toEqual([[WORKER, "acceptEdits"]]);
  });

  it("refuses an ordinary chat, and a manager reaching into another project", async () => {
    const w = world();
    const ordinary = await sessionSetModeTool(w.env, w.callerOf(WORKER), { session_id: MANAGER, mode: "plan" }, signal(), w.deps);
    expect(ordinary.isError).toBe(true);
    expect(textOf(ordinary)).toContain("Only PPM Assistant and a project's manager chat");
    const across = await sessionSetModeTool(w.env, w.callerOf(MANAGER), { session_id: STRANGER, mode: "plan" }, signal(), w.deps);
    expect(across.isError).toBe(true);
    expect(w.applied).toEqual([]);
  });

  it("lets the PPM Assistant reach any project, and refuses a mode that is not one", async () => {
    const w = world();
    const r = await sessionSetModeTool(w.env, w.callerOf("assistant"), { session_id: STRANGER, mode: "plan" }, signal(), w.deps);
    expect(JSON.parse(textOf(r))).toMatchObject({ ok: true, changed: true, to: "plan", project: "other" });
    const bad = await sessionSetModeTool(w.env, w.callerOf("assistant"), { session_id: WORKER, mode: "root" }, signal(), w.deps);
    expect(bad.isError).toBe(true);
  });

  it("tells the caller when the change applies", async () => {
    for (const [live, waitingFor, expected] of [
      ["next_tool_call", undefined, "now"], ["safe_point", undefined, "after_pause"], ["safe_point", "agent", "after_agent"], [undefined, undefined, "next_message"],
    ] as const) {
      const w = world({ workerMode: "bypassPermissions" });
      w.deps.change.apply = (id: string) => ({ sessionId: id, restart: "none" as const, ...(live ? { live } : {}), ...(waitingFor ? { waitingFor } : {}) });
      const r = await sessionSetModeTool(w.env, w.callerOf(MANAGER), { session_id: WORKER, mode: "plan" }, signal(), w.deps);
      expect(JSON.parse(textOf(r)).takes_effect).toBe(expected);
    }
  });

  it("lets a manager change its own mode", async () => {
    const w = world();
    const r = await sessionSetModeTool(w.env, w.callerOf(MANAGER), { session_id: MANAGER, mode: "default" }, signal(), w.deps);
    expect(JSON.parse(textOf(r))).toMatchObject({ ok: true, changed: true, to: "default" });
  });
});

describe("create_session under a project's mode for new chats", () => {
  const PARENT = "parent-session";
  function world(parentMode: string, projectDefaultMode: string | null, answers: Array<"allow_once" | "allow_session" | "deny"> = ["allow_once"]) {
    const fake = fakeEnv({
      sessions: { [PARENT]: { providerId: "claude", projectPath: PROJECT_PATH, title: "Parent", mode: parentMode } },
      projectDefaultMode, answers, settings: { askBeforeCreate: false },
    });
    const caller = resolveCaller(fake.env, PARENT);
    if (!caller.ok) throw new Error(caller.message);
    return { ...fake, caller: caller.value };
  }

  it("takes the higher of the creator's mode and the project's, with no card of its own", async () => {
    const lower = world("bypassPermissions", "default");
    await createSessionTool(lower.env, lower.caller, { title: "t", task: "x" }, signal());
    expect(lower.deliveries[0]!.permissionMode).toBe("bypassPermissions");
    const higher = world("plan", "acceptEdits");
    await createSessionTool(higher.env, higher.caller, { title: "t", task: "x" }, signal());
    expect(higher.deliveries[0]!.permissionMode).toBe("acceptEdits");
    expect(higher.asked).toEqual([]);
  });

  it("says on a create card shown anyway that the chat gets more rights than its creator", async () => {
    const fake = fakeEnv({
      sessions: { [PARENT]: { providerId: "claude", projectPath: PROJECT_PATH, title: "Parent", mode: "default" } },
      projectDefaultMode: "bypassPermissions", answers: ["deny"],
    });
    const caller = resolveCaller(fake.env, PARENT);
    if (!caller.ok) throw new Error(caller.message);
    const r = await createSessionTool(fake.env, caller.value, { title: "t", task: "x" }, signal());
    expect(fake.asked).toEqual([expect.objectContaining({ kind: "create", permissionMode: "bypassPermissions", moreRightsThanCreator: { creatorMode: "default" } })]);
    expect(r.isError).toBe(true);
    expect(fake.created).toEqual([]);
  });

  it("asks once before a child takes Bypass from the project above its creator, even with create cards off", async () => {
    const w = world("default", "bypassPermissions", ["allow_once"]);
    await createSessionTool(w.env, w.caller, { title: "t", task: "x" }, signal());
    expect(w.asked).toEqual([expect.objectContaining({ kind: "create", permissionMode: "bypassPermissions" })]);
    expect(w.deliveries[0]!.permissionMode).toBe("bypassPermissions");
    // Allowed once for the project: the next Bypass child is not asked about again.
    await createSessionTool(w.env, w.caller, { title: "t2", task: "y" }, signal());
    expect(w.asked).toHaveLength(1);
  });

  it("starts a manager's new chat in Bypass once the user allowed Bypass for the project; an ordinary chat's keeps its creator's mode", async () => {
    const make = (managers: string[]) => {
      const fake = fakeEnv({
        sessions: { [PARENT]: { providerId: "claude", projectPath: PROJECT_PATH, title: "Parent", mode: "acceptEdits" } },
        managers, bypassAllowed: true, settings: { askBeforeCreate: false },
      });
      const caller = resolveCaller(fake.env, PARENT);
      if (!caller.ok) throw new Error(caller.message);
      return { ...fake, caller: caller.value };
    };
    const manager = make([PARENT]);
    await createSessionTool(manager.env, manager.caller, { title: "t", task: "x" }, signal());
    expect(manager.deliveries[0]!.permissionMode).toBe("bypassPermissions");
    expect(manager.asked).toEqual([]);

    const plain = make([]);
    await createSessionTool(plain.env, plain.caller, { title: "t", task: "x" }, signal());
    expect(plain.deliveries[0]!.permissionMode).toBe("acceptEdits");
  });

  it("keeps today's behaviour when the project sets no mode", async () => {
    const w = world("acceptEdits", null);
    await createSessionTool(w.env, w.caller, { title: "t", task: "x" }, signal());
    expect(w.deliveries[0]!.permissionMode).toBe("acceptEdits");
  });
});
