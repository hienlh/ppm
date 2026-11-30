import { realpathSync } from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, isAbsolute, relative, resolve } from "node:path";
import { classifyBashCommand } from "../assistant/readonly-shell/bash-readonly-classifier.ts";
import { isReadOnlyTool } from "./read-only-tools.ts";
import { prDiscussionReason } from "./pr-discussion.ts";
import { hardLimitsOf, type ProductionMarkers } from "./hard-limits.ts";
import type { HardLimitHit } from "./hard-limit-types.ts";
import type { SmartCall } from "./smart-call.ts";

/**
 * What the fixed rules know about one call, before any mode or remembered rule is applied:
 * the hard limits it hits, whether it only reads, and whether it only edits files inside the
 * project. The approval pipeline (`smart-approval-pipeline.ts`) turns these facts into a decision
 * for the chat's mode. Pure apart from the read-only shell check, which looks at the filesystem
 * (links, real paths) the way the PPM Assistant's own check does.
 */

export interface SmartFacts {
  hardLimits: HardLimitHit[];
  /** Set when the call only reads: why. */
  readOnly: string | null;
  /** Set when the call only edits files inside the project: why. */
  projectEdit: string | null;
  /** Set when the call edits a file that tells agents what to do (CLAUDE.md, AGENTS.md, .mcp.json): why. */
  agentRules: string | null;
  /** Set when the call only opens a pull request or comments on one or on an issue: why. */
  prDiscussion: string | null;
}

export interface SmartContext {
  /** The chat's project folder; without one, nothing counts as inside the project. */
  projectRoot?: string;
  cwd?: string;
  production?: ProductionMarkers;
  /** The home folder `~` stands for (tests pass their own). */
  home?: string;
}

/** Folders inside a project whose files change what an agent may do, or run code: always judged. */
const AGENT_CONTROL = /^(\.git|\.claude|\.codex|\.ppm|\.husky)([/\\]|$)/i;
/**
 * Files that tell agents what to do, wherever they sit in the project. The judge reads them as the
 * project's rules, so an edit to one is always the user's to approve.
 */
const AGENT_RULES_FILE = /^(CLAUDE|AGENTS|GEMINI)(\.local)?\.md$|^\.mcp\.json$/i;

/**
 * The path as the filesystem resolves it: the deepest folder that exists, through its links, plus
 * the rest. A link in a cloned repository can point an "inside" path anywhere.
 */
function realPath(abs: string): string {
  let dir = abs;
  const tail: string[] = [];
  for (let i = 0; i < 64; i++) {
    try {
      return resolve(realpathSync.native(dir), ...tail);
    } catch {
      const up = dirname(dir);
      if (up === dir) return abs;
      tail.unshift(basename(dir));
      dir = up;
    }
  }
  return abs;
}

function insideProject(path: string, root: string): boolean {
  const abs = isAbsolute(path) ? path : resolve(root, path);
  const realRoot = realPath(resolve(root));
  const rel = relative(realRoot, realPath(abs));
  return !!rel && !rel.startsWith("..") && !isAbsolute(rel) && !AGENT_CONTROL.test(rel);
}

function readOnlyReason(call: SmartCall, ctx: SmartContext): string | null {
  if (call.kind === "tool") return isReadOnlyTool(call.tool) ? `${call.tool} only reads` : null;
  if (call.kind !== "shell" || call.tool !== "Bash" || !ctx.projectRoot) return null;
  const verdict = classifyBashCommand(call.command, {
    projectRoots: [ctx.projectRoot], home: ctx.home ?? homedir(), cwd: call.cwd ?? ctx.cwd ?? ctx.projectRoot,
  });
  return verdict.verdict === "readonly" ? `the command only reads (${verdict.reason})` : null;
}

export function smartFacts(call: SmartCall, ctx: SmartContext = {}): SmartFacts {
  const hardLimits = hardLimitsOf(call, { projectRoot: ctx.projectRoot, cwd: ctx.cwd, production: ctx.production });
  const projectEdit = call.kind === "edit" && ctx.projectRoot && call.paths.length > 0
    && call.paths.every((p) => insideProject(p, ctx.projectRoot!))
    ? "it edits files inside the project" : null;
  const agentRules = call.kind === "edit" && call.paths.some((p) => AGENT_RULES_FILE.test(basename(p)))
    ? "it edits a file that tells agents what to do" : null;
  return { hardLimits, readOnly: readOnlyReason(call, ctx), projectEdit: agentRules ? null : projectEdit, agentRules, prDiscussion: prDiscussionReason(call) };
}
