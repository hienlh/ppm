/**
 * Manager rules as the rest of PPM uses them: the entry a manager chat's turn carries, and what
 * the user does with the rules (read them, write their own, approve or revert a held change).
 * Every write goes through the guard's per-project queue, so it never interleaves with a check.
 */
import { createLogger } from "../logger.ts";
import { aiRuleChangesWaitForApproval } from "../assistant/assistant-settings.service.ts";
import { configService } from "../config.service.ts";
import { ppmToolOn } from "../../shared/ppm-tools.ts";
import { REPORT_WITHDRAW_TOOL } from "../../shared/card-withdraw.ts";
import { OPEN_FOR_USER_TOOL } from "../../shared/open-for-user.ts";
import { ppmTasksAttachFor } from "../ppm-tasks/tools/ppm-task-tool-caller.ts";
import { RULES_FILE_MAX_BYTES } from "../../shared/assistant-limits.ts";
import { isOrgEnabled } from "../org/org-settings.ts";
import { orgEntryCarriesRules } from "../org-rules/org-rules-entry.ts";
import { projectRulesLimitProblem } from "../org-rules/org-rules-project-limits.ts";
import { HELD_BASE_CHANGED_MESSAGE, heldBaseChanged } from "../org-rules/org-rules-proposal-hash.ts";
import { managerChats, ManagerChatError } from "./manager-chats.service.ts";
import { managerContextEntry } from "./manager-context-entry.ts";
import { userReplyLanguage } from "../assistant/user-reply-language.ts";
import { managerRulesTemplate } from "./manager-rules-default-template.ts";
import { addedLinesWithHeading, linesAddedSince, linesRemovedSince } from "../org-rules/org-rules-diff.ts";
import { rulesFileTracked } from "./manager-rules-file.ts";
import { approveHeldManagerRules, clearHeldManagerRules, getManagerRules, setManagerRulesByUser, type ManagerRules } from "./manager-rules-db.ts";
import { managerRulesGuard, UNTRACK_MESSAGE, type ManagerRulesGuard, type RulesTarget } from "./manager-rules-guard.ts";
import { managerRulesEvents } from "./manager-rules-events.ts";

const log = createLogger("manager-rules");

/** What `GET /api/assistant/managers/:project/rules` answers. */
export interface ManagerRulesView extends ManagerRules {
  /** Lines in force that the user has not approved yet, in order. */
  addedSince: string[];
  /**
   * The heading each of `addedSince` sits under in the rules in force (null above the first):
   * approving the rules approves each line in its section, so it is never shown apart from it.
   */
  addedSinceUnder: Array<string | null>;
  /** The held change against the rules in force, when one waits: what it adds and removes. */
  proposedDiff: { added: string[]; removed: string[] } | null;
}

function targetFor(projectName: string): RulesTarget {
  const project = managerChats.project(projectName, true);
  const row = managerChats.managerFor(project.path);
  if (!row) throw new ManagerChatError("That project has no manager chat", 404);
  return { projectKey: row.projectKey, projectPath: row.projectPath, projectName: project.name, sessionId: row.sessionId };
}

/**
 * The shared-context entry for a manager chat's turn, after the file was checked; undefined for
 * any other chat. A failed check never fails the turn: the stored rules are sent as they are.
 */
export async function managerRulesEntryFor(
  sessionId: string, guard: ManagerRulesGuard = managerRulesGuard, orgOn: boolean = isOrgEnabled(),
): Promise<string | undefined> {
  const row = managerChats.forSession(sessionId);
  if (!row) return undefined;
  const target: RulesTarget = { projectKey: row.projectKey, projectPath: row.projectPath, projectName: row.projectName, sessionId: row.sessionId };
  let rules: ManagerRules | null;
  try {
    rules = await guard.check(target);
  } catch (e) {
    log.warn(`project=${row.projectName} rules check failed: ${(e as Error).message}`);
    rules = getManagerRules(row.projectKey);
  }
  const approved = rules?.approved ?? managerRulesTemplate();
  return managerContextEntry(row.projectName, approved, rules?.accepted ?? approved, {
    tasks: managerTasksOn(row.projectPath),
    withdraw: ppmToolOn(configService.get("ai") ?? {}, REPORT_WITHDRAW_TOOL),
    openForUser: ppmToolOn(configService.get("ai") ?? {}, OPEN_FOR_USER_TOOL),
    rulesWait: aiRuleChangesWaitForApproval(),
    // The agent org chart sends the rules (this project's layer among them) in its own entry,
    // unless that entry cannot be built: then the manager keeps them here.
    rules: !orgEntryCarriesRules(row.sessionId, undefined, orgOn),
    // Named once learned from the user's own words; a new name re-sends the entry like any change.
    language: userReplyLanguage.current(),
  });
}

/** Whether the manager is told about PPM Tasks: its project has Tasks on and a task tool is on. */
function managerTasksOn(projectPath: string): boolean {
  try {
    return ppmTasksAttachFor(projectPath, configService.get("ai"));
  } catch (e) {
    log.warn(`could not read the task switch for ${projectPath}: ${(e as Error).message}`);
    return false;
  }
}

export function managerRulesView(projectName: string): ManagerRulesView {
  const rules = getManagerRules(targetFor(projectName).projectKey);
  if (!rules) throw new ManagerChatError("That project has no manager chat", 404);
  const base = rules.accepted ?? rules.approved ?? "";
  const since = rules.approved !== null && rules.accepted !== null ? addedLinesWithHeading(rules.approved, rules.accepted) : [];
  return {
    ...rules,
    addedSince: since.map((a) => a.line),
    addedSinceUnder: since.map((a) => a.under),
    proposedDiff: rules.proposed !== null
      ? { added: linesAddedSince(base, rules.proposed), removed: linesRemovedSince(base, rules.proposed) }
      : null,
  };
}

/**
 * The user's own rules: written to the file and in force at once, with no decision to make. The
 * change is always announced with its diff, so a write the user did not make is seen.
 */
export async function setManagerRulesText(projectName: string, text: string, fetchSite: string | null, guard: ManagerRulesGuard = managerRulesGuard): Promise<void> {
  if (Buffer.byteLength(text) > RULES_FILE_MAX_BYTES) throw new ManagerChatError(`Rules must be at most ${RULES_FILE_MAX_BYTES / 1024} KB`);
  const target = targetFor(projectName);
  await guard.withLock(target.projectKey, async () => {
    refuseOverOrgLimits(target.projectKey, text);
    await refuseTracked(target);
    const was = getManagerRules(target.projectKey);
    const before = was?.accepted ?? "";
    if (!(await guard.write(target, text))) throw new Error("Could not write .ppm/manager.md");
    setManagerRulesByUser(target.projectKey, text, Date.now());
    // The user's own text drops a change held against the old one: its card has nothing left to decide.
    if (was?.pendingHash) managerRulesEvents.emit({ type: "rules_change_withdrawn", layer: `Project ${target.projectName}`, hash: was.pendingHash, why: "edited" });
    managerRulesEvents.emit({
      projectKey: target.projectKey, projectName: target.projectName, sessionId: target.sessionId,
      type: "rules_edited", added: linesAddedSince(before, text), removed: linesRemovedSince(before, text), fetchSite,
    });
  });
  await announce(target.projectName);
}

/**
 * While the agent org chart is on, the project's rules are also one layer of every agent's rules:
 * the layer and per-chat size limits apply to them as to any other layer.
 */
function refuseOverOrgLimits(projectKey: string, text: string): void {
  const problem = projectRulesLimitProblem(projectKey, text);
  if (problem) throw new ManagerChatError(problem);
}

/** A file git tracks is the repository's: PPM neither reads it as rules nor writes over it. */
async function refuseTracked(target: RulesTarget): Promise<void> {
  if ((await rulesFileTracked(target.projectPath)) !== "untracked") throw new ManagerChatError(UNTRACK_MESSAGE);
}

/** The manager list carries whether a change waits on the user. */
async function announce(projectName: string): Promise<void> {
  managerChats.invalidate();
  const { announceManagersChanged } = await import("./manager-chats-announce.ts");
  await announceManagersChanged([projectName]);
}

/** Approve or revert the held change named by `hash`; a stale hash (another change, or already decided) is refused. */
export async function decideManagerRules(projectName: string, action: "approve" | "revert", hash: string, guard: ManagerRulesGuard = managerRulesGuard): Promise<void> {
  const target = targetFor(projectName);
  // A card whose change is not held any more has nothing left to decide: it goes, wherever it shows.
  const gone = () => {
    managerRulesEvents.emit({ type: "rules_change_withdrawn", layer: `Project ${target.projectName}`, hash, why: "gone" });
    return new ManagerChatError("That rules change is no longer waiting");
  };
  await guard.withLock(target.projectKey, async () => {
    const held = getManagerRules(target.projectKey);
    if (!held || held.pendingHash !== hash || held.proposed === null) throw gone();
    if (action === "approve") {
      if (Buffer.byteLength(held.proposed) > RULES_FILE_MAX_BYTES) {
        throw new ManagerChatError(`That change is larger than ${RULES_FILE_MAX_BYTES / 1024} KB; shorten it in Settings instead`);
      }
      if (heldBaseChanged(`project/${target.projectKey}`, held)) throw new ManagerChatError(HELD_BASE_CHANGED_MESSAGE);
      refuseOverOrgLimits(target.projectKey, held.proposed);
      await refuseTracked(target);
      const text = approveHeldManagerRules(target.projectKey, hash, Date.now());
      if (text === null) throw gone();
      // Stored either way: the next manager turn writes the rules in force back if this failed.
      if (!(await guard.write(target, text))) log.warn(`project=${target.projectName} approved rules are stored but not on disk yet`);
    } else {
      if (!clearHeldManagerRules(target.projectKey, hash)) throw gone();
      // The hold already put the rules in force back on disk; this covers a write that failed then.
      if (held.accepted !== null && (await rulesFileTracked(target.projectPath)) === "untracked") await guard.write(target, held.accepted);
    }
    managerRulesEvents.emit({ projectKey: target.projectKey, projectName: target.projectName, sessionId: target.sessionId, type: "rules_decided", action, hash });
  });
  await announce(target.projectName);
}
