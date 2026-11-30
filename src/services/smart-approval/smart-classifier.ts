import { homedir } from "node:os";
import { isAbsolute, relative, resolve } from "node:path";
import { classifyBashCommand } from "../assistant/readonly-shell/bash-readonly-classifier.ts";
import { isReadOnlyTool } from "./read-only-tools.ts";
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

function insideProject(path: string, root: string): boolean {
  const abs = isAbsolute(path) ? path : resolve(root, path);
  const rel = relative(resolve(root), abs);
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
  return { hardLimits, readOnly: readOnlyReason(call, ctx), projectEdit };
}
