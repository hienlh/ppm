import { describe, expect, it } from "bun:test";
import { decideSmart } from "../../../src/services/smart-approval/smart-approval-decision.ts";
import type { SmartFacts } from "../../../src/services/smart-approval/smart-classifier.ts";
import { approvalPatternFor, matchesRule } from "../../../src/shared/remembered-approval-pattern.ts";
import { buildToolHooks } from "../../../src/providers/claude-agent-sdk-query-options.ts";
import { approvalSettingsPatchError, projectApprovalSettingsOf } from "../../../src/shared/project-approval-settings.ts";

const facts = (f: Partial<SmartFacts> = {}): SmartFacts => ({ hardLimits: [], readOnly: null, projectEdit: null, ...f });
const PROD = [{ category: "production" as const, reason: "kubectl apply" }];

describe("the decision for a mode", () => {
  it("asks for a hard limit in every mode, Bypass included", () => {
    for (const mode of ["default", "acceptEdits", "plan", "bypassPermissions"]) {
      expect(decideSmart(facts({ hardLimits: PROD, readOnly: "x" }), mode)).toMatchObject({ action: "ask", hardLimits: PROD });
    }
  });

  it("runs read-only calls in every mode, and in Smart edits inside the project", () => {
    expect(decideSmart(facts({ readOnly: "reads" }), "default")).toMatchObject({ action: "allow", source: "read_only" });
    expect(decideSmart(facts({ readOnly: "reads" }), "plan")).toMatchObject({ action: "allow", source: "read_only" });
    expect(decideSmart(facts({ projectEdit: "edits" }), "acceptEdits")).toMatchObject({ action: "allow", source: "project_edit" });
    expect(decideSmart(facts({ projectEdit: "edits" }), "default")).toMatchObject({ action: "ask", hardLimits: [] });
  });

  it("sends Smart's in-between calls to the judge, and asks for them in Ask mode", () => {
    expect(decideSmart(facts(), "acceptEdits")).toMatchObject({ action: "judge" });
    expect(decideSmart(facts(), "default")).toMatchObject({ action: "ask" });
    // Bypass asks the pipeline only about hard limits; anything else arriving here gets a card.
    expect(decideSmart(facts(), "bypassPermissions")).toMatchObject({ action: "ask", hardLimits: [] });
  });
});

describe("hard-limit waivers", () => {
  const req = (command: string, hardLimits: Array<{ category: "production" | "destructive" | "message" }>) =>
    ({ tool: "Bash", input: { command }, projectPath: "/p", hardLimits });

  it("remembers a waiver for exactly these limits and exactly this command", () => {
    const pattern = approvalPatternFor(req("kubectl apply -f k8s/staging", [{ category: "production" }]));
    expect(pattern).toMatchObject({ kind: "hard_limit", pattern: "production|Bash:kubectl apply -f k8s/staging" });
    const rule = { kind: pattern!.kind, pattern: pattern!.pattern };
    expect(matchesRule(rule, req("kubectl  apply -f k8s/staging", [{ category: "production" }]))).toBe(true);
    // A waiver for staging is not one for production, nor one for /tmp one for the home folder.
    expect(matchesRule(rule, req("kubectl apply -f k8s/production", [{ category: "production" }]))).toBe(false);
    const rm = approvalPatternFor(req("rm -rf /tmp/x", [{ category: "destructive" }]))!;
    expect(matchesRule(rm, req("rm -rf ~", [{ category: "destructive" }]))).toBe(false);
    // Another limit on top is not covered; neither is the same command with no hard limit as a plain rule.
    expect(matchesRule(rule, req("kubectl apply -f x", [{ category: "production" }, { category: "destructive" }]))).toBe(false);
    expect(matchesRule({ kind: "command", pattern: "kubectl apply" }, req("kubectl apply -f x", [{ category: "production" }]))).toBe(false);
  });

  it("never remembers a message to other people", () => {
    expect(approvalPatternFor(req("gh issue create -t x -b hi", [{ category: "message" }]))).toBeNull();
    expect(approvalPatternFor(req("x", [{ category: "message" }, { category: "production" }]))).toBeNull();
  });

  it("never remembers a change to what an AI may do", () => {
    expect(approvalPatternFor({ tool: "Bash", input: { command: "ppm chat mode abc bypass" }, projectPath: "/p", hardLimits: [{ category: "permissions" }] })).toBeNull();
  });

  it("waives an MCP tool for exactly these arguments", () => {
    const call = (input: Record<string, unknown>) => ({ tool: "mcp__github__delete_branch", input, projectPath: "/p", hardLimits: [{ category: "destructive" as const }] });
    const pattern = approvalPatternFor(call({ repo: "a", branch: "tmp" }))!;
    expect(pattern).toMatchObject({ kind: "hard_limit", pattern: 'destructive|mcp__github__delete_branch:{"branch":"tmp","repo":"a"}' });
    expect(matchesRule(pattern, call({ branch: "tmp", repo: "a" }))).toBe(true);
    expect(matchesRule(pattern, call({ repo: "a", branch: "main" }))).toBe(false);
  });
});

describe("Claude's hooks", () => {
  const noop = async () => ({});
  it("runs the hard-limit check in Bypass only, from the one hook every mode shares", async () => {
    const asked: string[] = [];
    const limit = async () => { asked.push("limit"); return { hookSpecificOutput: { hookEventName: "PreToolUse" } }; };
    let isBypass = true;
    const hooks = buildToolHooks({ bypass: () => isBypass, preToolUse: async () => { asked.push("permission"); return {}; }, fileWrite: noop, shellCommand: noop, hardLimit: limit });
    expect(hooks.PreToolUse).toHaveLength(1);
    const call = { hook_event_name: "PreToolUse", tool_name: "Bash", tool_use_id: "t1", tool_input: { command: "ls" } };
    await hooks.PreToolUse[0]!.hooks[0]!(call);
    isBypass = false;
    await hooks.PreToolUse[0]!.hooks[0]!(call);
    expect(asked).toEqual(["limit", "permission"]);
  });
});

describe("project approval settings", () => {
  it("defaults to balanced with no production markers, and cleans what it is given", () => {
    expect(projectApprovalSettingsOf({})).toEqual({ strictness: "balanced", productionKeywords: [], productionHosts: [] });
    expect(projectApprovalSettingsOf({ approvalStrictness: "strict", productionKeywords: [" prod ", "PROD", 3, ""], productionHosts: ["db.acme.io"] }))
      .toEqual({ strictness: "strict", productionKeywords: ["prod"], productionHosts: ["db.acme.io"] });
    expect(approvalSettingsPatchError({ approvalStrictness: "yolo" })).not.toBeNull();
    expect(approvalSettingsPatchError({ productionHosts: "db" })).not.toBeNull();
    expect(approvalSettingsPatchError({ approvalStrictness: "relaxed", productionHosts: ["a"] })).toBeNull();
  });
});
