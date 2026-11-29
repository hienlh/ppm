/**
 * Which chats are agents, for the marks beside a chat's title in lists and tabs. Built from
 * `GET /api/org` in one pass so a list of hundreds of rows asks a map, not the whole chart.
 */
import type { OrgIcon, OrgView } from "../../../shared/org";

export interface OrgAgentMark {
  title: string;
  icon: OrgIcon;
  projectName: string;
  archived: boolean;
  /** The project's manager chat: it keeps its own "Manager" marker rather than the agent one. */
  manager: boolean;
}

export function indexAgents(view: OrgView | null): Map<string, OrgAgentMark> {
  const out = new Map<string, OrgAgentMark>();
  if (!view?.enabled) return out;
  for (const p of view.projects) {
    for (const m of p.members) {
      out.set(m.sessionId, {
        title: m.title, icon: m.icon, projectName: p.name, archived: m.archivedAt !== null,
        manager: p.manager?.sessionId === m.sessionId,
      });
    }
  }
  return out;
}

export interface TurnIntoAgentFacts {
  /** The chat's session id. */
  sessionId: string;
  design?: boolean;
  assistant?: boolean;
  /** The project's manager chat keeps its own role. */
  manager?: boolean;
}

/** Whether "Turn into agent" is offered: the feature is on and the chat is none of those it refuses. */
export function canTurnIntoAgent(view: OrgView | null, agents: Map<string, OrgAgentMark>, chat: TurnIntoAgentFacts): boolean {
  return !!view?.enabled && !chat.design && !chat.assistant && !chat.manager && !agents.has(chat.sessionId);
}
