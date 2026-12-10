/**
 * How the handed-off work checker tells a project's findings: one unattended wake of its manager
 * chat; when the manager cannot be woken — none, or its wake budget is spent — one Assistant card
 * says the same instead (its phone copy waits out quiet hours). A busy manager is asked again each
 * tick, and after {@link MAX_BUSY_TRIES} tries the card goes out instead.
 */
import { getDb } from "../../db.service.ts";
import { projectNameForPath } from "../../project-name-for-path.ts";
import { getTaskProject } from "../ppm-tasks-projects.service.ts";
import { managerSessionFor } from "../ppm-tasks-write.ts";
import { formatTaskRef } from "../../../shared/ppm-tasks-refs.ts";
import { cardText, findingKey, wakeLines, type Finding } from "./child-check-findings.ts";
import type { ChildCheckEnv } from "./child-check-env.ts";

/** Ticks a finding waits for a busy manager before it goes out as a card instead. */
export const MAX_BUSY_TRIES = 15;

const projectNameOf = (projectKey: string): string => {
  const path = getTaskProject(projectKey)?.projectPath ?? projectKey;
  return projectNameForPath(path) ?? path.split(/[\\/]/).pop() ?? projectKey;
};

/** `onTold`: a finding went out (wake or card) and must not be told again as new. */
export function createFindingTeller(env: Pick<ChildCheckEnv, "wake" | "postCard">, onTold: (f: Finding) => void) {
  /** Findings not told yet because the manager was busy, by `findingKey`: tries so far and the lines to quote. */
  const retry = new Map<string, { tries: number; quoted: string[] }>();

  function recordAlerts(findings: readonly Finding[], now: number): void {
    const q = getDb().query("UPDATE task_child_checks SET alerts = alerts + 1, last_alert_at = ?, last_alert_state = ? WHERE task_id = ?");
    for (const f of findings) {
      // A chat finding is the chat alerts' to remember; a task's count is for the task's own states.
      if (f.task && (f.state === "stalled" || f.state === "finished_no_report")) q.run(now, f.state, f.task.id);
      onTold(f);
      retry.delete(findingKey(f));
    }
  }

  function card(projectKey: string, projectName: string, findings: Finding[], now: number, why: string, manager: string | null): void {
    const { title, body } = cardText(findings, projectName, now, why);
    const tasks = findings.flatMap((f) => (!f.task ? [] : [{
      taskId: f.task.id, sessionId: f.sessionId, ref: formatTaskRef(f.task.number, projectName), title: f.task.title.replace(/\s+/g, " ").trim().slice(0, 200),
    }]));
    env.postCard(projectKey, projectName, manager, title, body, tasks);
    recordAlerts(findings, now);
  }

  async function tell(projectKey: string, findings: Finding[], now: number): Promise<void> {
    const projectName = projectNameOf(projectKey);
    const tries = Math.max(...findings.map((f) => retry.get(findingKey(f))?.tries ?? 0));
    if (tries >= MAX_BUSY_TRIES) {
      return card(projectKey, projectName, findings, now, `The manager chat has been busy for ${tries} minutes, so PPM did not wake it.`, managerSessionFor(projectKey));
    }
    const outcome = await env.wake(projectKey, wakeLines(findings, projectName, now));
    if (outcome.ok) return recordAlerts(findings, now);
    if (outcome.reason === "budget") return card(projectKey, projectName, findings, now, "PPM did not wake the manager: its send budget is used up for now.", managerSessionFor(projectKey));
    if (outcome.reason === "no_session") return card(projectKey, projectName, findings, now, "This project has no manager chat to look into it.", null);
    // Busy, or the wake failed: nothing was told; ask again at the next tick.
    for (const f of findings) retry.set(findingKey(f), { tries: (retry.get(findingKey(f))?.tries ?? 0) + 1, quoted: f.quoted });
  }

  return { tell, retry };
}
