/**
 * Size limits of the layered rules: 4 KB a layer (16 KB the project layer), 32 KB for what one chat
 * receives merged. A save past either is refused with the reason, before anything is written; text
 * already over a limit is never refused for being there, only a save that makes it larger.
 */
import { beforeEach, describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { checkOrgRulesLimits, OrgRulesLimitError } from "../../../src/services/org-rules/org-rules-limits.ts";
import { projectRulesLimitProblem } from "../../../src/services/org-rules/org-rules-project-limits.ts";
import { ORG_RULES_LAYER_MAX_BYTES, ORG_RULES_PROJECT_LAYER_MAX_BYTES } from "../../../src/shared/org-rules.ts";
import { createWorld } from "../../helpers/org-rules-world.ts";

const w = createWorld("limits");
beforeEach(() => w.reset());

/** `bytes` bytes of rule lines, short enough that each line is a rule and not a wall of text. */
const lines = (bytes: number, tag = "x"): string => {
  const line = `- ${tag}${"y".repeat(60)}\n`;
  return line.repeat(Math.ceil(bytes / line.length)).slice(0, bytes);
};

const refusal = (fn: () => void): string | null => {
  try { fn(); return null; } catch (e) { return e instanceof OrgRulesLimitError ? e.message : `unexpected: ${String(e)}`; }
};

describe("a layer", () => {
  const scope = { kind: "global" as const, id: "*" };

  it("may be exactly 4 KB and no more", () => {
    expect(refusal(() => checkOrgRulesLimits(w.env, scope, lines(ORG_RULES_LAYER_MAX_BYTES)))).toBeNull();
    const over = refusal(() => checkOrgRulesLimits(w.env, scope, lines(ORG_RULES_LAYER_MAX_BYTES + 1)));
    expect(over).toContain("at most 4.0 KB");
    expect(over).toContain("Shorten it");
  });

  it("counts bytes, not characters", () => {
    const text = "é".repeat(ORG_RULES_LAYER_MAX_BYTES / 2 + 1);
    expect(refusal(() => checkOrgRulesLimits(w.env, scope, text))).toContain("at most 4.0 KB");
  });

  it("is never refused for being over when the save does not make it larger", () => {
    const big = lines(ORG_RULES_LAYER_MAX_BYTES * 3);
    w.rules(scope, big);
    expect(refusal(() => checkOrgRulesLimits(w.env, scope, lines(ORG_RULES_LAYER_MAX_BYTES * 2)))).toBeNull();
    expect(refusal(() => checkOrgRulesLimits(w.env, scope, lines(ORG_RULES_LAYER_MAX_BYTES * 4)))).toContain("at most 4.0 KB");
  });
});

describe("the project layer", () => {
  const scope = () => ({ kind: "project" as const, id: w.keyA });

  it("may hold 16 KB, four times what any other layer holds", () => {
    w.manager();
    expect(refusal(() => checkOrgRulesLimits(w.env, scope(), lines(ORG_RULES_PROJECT_LAYER_MAX_BYTES)))).toBeNull();
    const over = refusal(() => checkOrgRulesLimits(w.env, scope(), lines(ORG_RULES_PROJECT_LAYER_MAX_BYTES + 1)));
    expect(over).toContain("The project layer of rules holds at most 16.0 KB");
  });

  it("leaves every other layer at 4 KB", () => {
    const manager = w.manager();
    for (const other of [{ kind: "global" as const, id: "*" }, { kind: "reports" as const, id: manager }, { kind: "self" as const, id: manager }]) {
      expect(refusal(() => checkOrgRulesLimits(w.env, other, lines(ORG_RULES_LAYER_MAX_BYTES + 1)))).toContain("at most 4.0 KB");
    }
  });
});

describe("what one chat receives, merged", () => {
  it("is refused when a save would push a chat past 32 KB, naming the chat", () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { title: "QL Review", superior: manager });
    // An oversized global layer (stored before the limits existed) and a large project layer.
    w.rules({ kind: "global", id: "*" }, lines(14000, "g"));
    w.rules({ kind: "project", id: w.keyA }, lines(12000, "p"));
    w.rules({ kind: "reports", id: manager }, lines(4000, "r"));
    // 28 KB so far; the agent's own 4 KB makes it more than 32 KB with the headings.
    const message = refusal(() => checkOrgRulesLimits(w.env, { kind: "self", id: lead }, lines(ORG_RULES_LAYER_MAX_BYTES, "s")));
    expect(message).toContain("QL Review would be sent");
    expect(message).toContain("over the 32.0 KB one chat receives");
    expect(refusal(() => checkOrgRulesLimits(w.env, { kind: "self", id: lead }, lines(2000, "s")))).toBeNull();
  });

  it("looks at the child chat an agent would have, which also receives its creator's own layer", () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { title: "QL Review", superior: manager });
    w.rules({ kind: "global", id: "*" }, lines(14000, "g"));
    w.rules({ kind: "project", id: w.keyA }, lines(12000, "p"));
    w.rules({ kind: "reports", id: manager }, lines(4000, "r"));
    w.rules({ kind: "self", id: lead }, lines(1000, "s"));
    // The lead does not receive its own `reports` layer, but a chat it starts does.
    const message = refusal(() => checkOrgRulesLimits(w.env, { kind: "reports", id: lead }, lines(ORG_RULES_LAYER_MAX_BYTES, "l")));
    expect(message).toContain("a chat QL Review starts would be sent");
  });

  it("does not look at chats a layer does not reach", () => {
    const managerA = w.manager(w.A);
    w.agent(w.A, { superior: managerA });
    const managerB = w.manager(w.B);
    w.rules({ kind: "global", id: "*" }, lines(14000, "g"));
    w.rules({ kind: "project", id: w.keyA }, lines(12000, "a"));
    w.rules({ kind: "reports", id: managerA }, lines(4000, "r"));
    // Project B's own layer is not on any chat of project A.
    expect(refusal(() => checkOrgRulesLimits(w.env, { kind: "self", id: managerB }, lines(ORG_RULES_LAYER_MAX_BYTES)))).toBeNull();
  });

  it("allows a save that shrinks a chat already past the limit", () => {
    w.manager();
    w.rules({ kind: "global", id: "*" }, lines(ORG_RULES_LAYER_MAX_BYTES * 9));
    expect(refusal(() => checkOrgRulesLimits(w.env, { kind: "global", id: "*" }, lines(ORG_RULES_LAYER_MAX_BYTES * 8)))).toBeNull();
    // Growing it again is refused, by the layer limit first.
    expect(refusal(() => checkOrgRulesLimits(w.env, { kind: "global", id: "*" }, lines(ORG_RULES_LAYER_MAX_BYTES * 10)))).toContain("at most 4.0 KB");
  });
});

describe("a project's manager rules while the chart is on", () => {
  it("are refused, with the reason, when an addition would push a chat past 32 KB: the guard holds such text whole", () => {
    const manager = w.manager();
    const agent = w.agent(w.A, { title: "QL Review", superior: manager });
    w.rules({ kind: "global", id: "*" }, lines(14000, "g"));
    w.rules({ kind: "reports", id: manager }, lines(4000, "r"));
    w.rules({ kind: "self", id: agent }, lines(ORG_RULES_LAYER_MAX_BYTES, "s"));
    w.rules({ kind: "project", id: w.keyA }, lines(10000, "p"));
    expect(projectRulesLimitProblem(w.keyA, lines(10100, "p"))).toBeNull();
    const problem = projectRulesLimitProblem(w.keyA, lines(14000, "p"));
    expect(problem).toContain("would be sent");
    expect(problem).toContain("over the 32.0 KB one chat receives");
  });

  it("accept a project layer up to 16 KB, the size an old manager file could already have", () => {
    w.manager();
    expect(projectRulesLimitProblem(w.keyA, lines(ORG_RULES_PROJECT_LAYER_MAX_BYTES))).toBeNull();
    expect(projectRulesLimitProblem(w.keyA, lines(ORG_RULES_PROJECT_LAYER_MAX_BYTES + 1))).toContain("at most 16.0 KB");
  });

  it("are never refused while the chart is off", () => {
    w.manager();
    w.setEnabled(false);
    expect(projectRulesLimitProblem(w.keyA, lines(ORG_RULES_LAYER_MAX_BYTES * 5))).toBeNull();
  });
});
