import { configService } from "../config.service.ts";
import { projectApprovalSettingsOf, type ProjectApprovalSettings } from "../../shared/project-approval-settings.ts";
import { claudeSmartCall } from "./smart-call.ts";
import { smartFacts, type SmartContext } from "./smart-classifier.ts";
import type { HardLimitHit } from "./hard-limit-types.ts";

/**
 * The project's side of Smart approvals, as the server reads it on every call (settings change
 * while a chat runs): its folder, how strict its judge is, and what counts as production there.
 * An unregistered folder or unreadable settings give the defaults, which only ever ask more.
 */
export function projectApprovalSettings(projectPath: string | null | undefined): ProjectApprovalSettings {
  try {
    if (projectPath && configService.get("projects").some((p) => p.path === projectPath)) {
      return projectApprovalSettingsOf(configService.getProjectSettings(projectPath));
    }
  } catch {
    // The defaults below.
  }
  return projectApprovalSettingsOf({});
}

export function smartContextFor(projectPath: string | null | undefined, cwd?: string): SmartContext {
  const settings = projectApprovalSettings(projectPath);
  return {
    ...(projectPath ? { projectRoot: projectPath } : {}),
    ...(cwd || projectPath ? { cwd: cwd || projectPath! } : {}),
    production: { keywords: settings.productionKeywords, hosts: settings.productionHosts },
  };
}

/** The hard limits a Claude tool call hits in this project: what the Bypass hook asks about. */
export function claudeHardLimits(tool: string, input: unknown, projectPath: string | null | undefined, cwd?: string): HardLimitHit[] {
  try {
    return smartFacts(claudeSmartCall(tool, input, cwd), smartContextFor(projectPath, cwd)).hardLimits;
  } catch {
    // A rule that throws must not let the call through unasked.
    return [{ category: "destructive", reason: "PPM could not check this call" }];
  }
}
