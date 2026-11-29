/**
 * Said once when the agent org chart is turned on: each project that has a manager now has its
 * rules as one layer of every agent's rules, so lines written for the manager alone (a digest
 * time, say) reach agents and child chats too. One event per project, which becomes one card with
 * a button to the Rules screen; PPM moves no line to the manager's own layer by itself. A project
 * is announced once per install: the keys already told are kept in `agent_org.rulesAnnounced`.
 */
import { createLogger } from "../logger.ts";
import { configService } from "../config.service.ts";
import { managerRulesEvents } from "../assistant-managers/manager-rules-events.ts";
import { layerInput, projectNameOfKey } from "./org-rules-compose.ts";
import { liveOrgRulesEnv, listOrgChats, type OrgRulesEnv } from "./org-rules-layers.ts";
import { splitLayer } from "./org-rules-merge.ts";

const log = createLogger("org-rules");

/** What turning the chart on makes of one project's rules, for every project with a manager and at least one rule line. */
export function projectsNowSharingRules(env: OrgRulesEnv): Array<{ projectKey: string; projectName: string; sessionId: string; lines: number; agents: number; childChats: number }> {
  const chats = listOrgChats(env);
  const orgChatIds = new Set(chats.map((c) => c.sessionId));
  const out = [];
  for (const manager of env.managers()) {
    const lines = splitLayer(layerInput(env, { kind: "project", id: manager.projectKey })).lines;
    if (lines === 0) continue;
    const mine = chats.filter((c) => c.projectKey === manager.projectKey);
    const children = new Set<string>();
    for (const chat of mine) for (const id of env.childrenOf(chat.sessionId)) if (!orgChatIds.has(id)) children.add(id);
    out.push({
      projectKey: manager.projectKey, projectName: projectNameOfKey(env, manager.projectKey), sessionId: manager.sessionId,
      lines, agents: mine.length, childChats: children.size,
    });
  }
  return out;
}

/** Emits the event for each project; a failure is logged and never stops the switch from turning on. */
export function announceRulesInUse(env: OrgRulesEnv = liveOrgRulesEnv): void {
  try {
    const done = new Set(configService.get("agent_org")?.rulesAnnounced ?? []);
    const fresh = projectsNowSharingRules(env).filter((p) => !done.has(p.projectKey));
    // Remembered before the notes go out: turning the chart off and on again says nothing twice.
    if (fresh.length > 0) {
      configService.set("agent_org", { ...(configService.get("agent_org") ?? {}), rulesAnnounced: [...done, ...fresh.map((p) => p.projectKey)] });
    }
    for (const p of fresh) {
      managerRulesEvents.emit({
        type: "rules_apply_to_team", projectKey: p.projectKey, projectName: p.projectName, sessionId: p.sessionId,
        lines: p.lines, agents: p.agents, childChats: p.childChats,
      });
    }
  } catch (e) {
    log.warn(`could not announce the rules now in use: ${(e as Error).message}`);
  }
}
