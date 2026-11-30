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
}

/**
 * Whether "Turn into agent" is offered: the feature is on, the chat is no design chat, no Assistant
 * and not on the team yet. A project's manager chat is offered it too: it keeps its role and only
 * takes a title and an icon of its own.
 */
export function canTurnIntoAgent(view: OrgView | null, agents: Map<string, OrgAgentMark>, chat: TurnIntoAgentFacts): boolean {
  return !!view?.enabled && !chat.design && !chat.assistant && !agents.has(chat.sessionId);
}
