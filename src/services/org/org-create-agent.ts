/**
 * `POST /api/org/agents`: a new chat that is an agent from its first moment. The chat is created
 * the way the user's own "new chat" is (`createProjectChatSession`), recorded with its title so the
 * session list does not show it as "Chat", announced to every browser, and given its role; the
 * first message, when there is one, goes in last as the user's own words through `chatControl()`.
 *
 * Every rule `POST /members` enforces is checked first (`checkNewAgent`), so a refused request
 * creates nothing. If the role is still refused afterwards (two requests racing for the last
 * place), the chat goes with it rather than lingering as an orphan.
 */
import { providerRegistry } from "../../providers/registry.ts";
import { chatService } from "../chat.service.ts";
import { createProjectChatSession } from "../chat-session-create.ts";
import { chatControl } from "../chat-control/chat-control.ts";
import { deleteSessionMetadata, deleteSessionTitle, getSessionProjectPath, setSessionMetadata, setSessionTitle } from "../db.service.ts";
import { createLogger } from "../logger.ts";
import { cleanOrgLabel, ORG_TITLE_MAX } from "../../shared/org.ts";
import { OrgError, orgService } from "./org.service.ts";
import type { OrgMemberRow } from "./org-db.ts";

const log = createLogger("org");

/** The longest first message accepted; the chat's own limits apply beyond it. */
export const ORG_FIRST_MESSAGE_MAX = 20_000;

export interface CreateAgentInput {
  project: string;
  providerId: string;
  title: unknown;
  icon?: unknown;
  superiorSessionId?: string | null;
  departmentId?: string | null;
  firstMessage?: string;
}

export interface CreateAgentResult {
  member: OrgMemberRow;
  sessionId: string;
  /** Null when no first message was asked for. */
  firstMessage: { sent: boolean; error?: string } | null;
}

/** What creating an agent needs from the rest of PPM; tests pass their own. */
export interface CreateAgentEnv {
  providerExists(providerId: string): boolean;
  createChat(input: { providerId: string; projectName: string; projectPath: string; title: string }): Promise<{ id: string; providerId: string }>;
  announceCreated(input: { sessionId: string; providerId: string; projectName: string; title: string }): void;
  /** Removes a chat created for an agent that was then refused. Best effort. */
  discardChat(providerId: string, sessionId: string): Promise<void>;
  sendFirstMessage(sessionId: string, text: string, to: { projectName: string; providerId: string }): Promise<{ ok: true } | { ok: false; error: string }>;
}

const realEnv: CreateAgentEnv = {
  // The list the new-chat picker shows: registered providers, the internal mock one left out.
  providerExists: (id) => providerRegistry.list().some((p) => p.id === id),
  createChat: async ({ providerId, projectName, projectPath, title }) => {
    const session = await createProjectChatSession({ providerId, projectName, projectPath, title, adoptWarmSpare: false });
    try {
      if (!getSessionProjectPath(session.id)) setSessionMetadata(session.id, projectName, projectPath);
      // A provider names a chat only later, if at all; the chart and the session list read this one.
      setSessionTitle(session.id, title);
    } catch (e) {
      await realEnv.discardChat(session.providerId, session.id);
      throw e;
    }
    return { id: session.id, providerId: session.providerId };
  },
  announceCreated: (input) => {
    // Loaded on use: the global socket loads after the services.
    void import("../../server/ws/chat-inject.ts")
      .then(({ announceSessionCreated }) => announceSessionCreated({
        ...input, spawnedBy: null, depth: 0, createdAt: new Date().toISOString(),
      }))
      .catch((e) => log.warn(`could not announce a new agent chat: ${(e as Error).message}`));
  },
  discardChat: async (providerId, sessionId) => {
    await chatService.deleteSession(providerId, sessionId)
      .catch((e) => log.warn(`could not remove chat ${sessionId} left by a refused agent: ${(e as Error).message}`));
    try { deleteSessionTitle(sessionId); deleteSessionMetadata(sessionId); } catch (e) { log.warn(`could not drop the records of chat ${sessionId}: ${(e as Error).message}`); }
  },
  sendFirstMessage: async (sessionId, text, to) => {
    const control = chatControl();
    if (!control) return { ok: false, error: "Chats cannot be messaged from here" };
    const out = await control.sendUserMessage(sessionId, text, { origin: "ppm_ui", projectName: to.projectName, providerId: to.providerId });
    return out.ok ? { ok: true } : { ok: false, error: out.error };
  },
};

let env: CreateAgentEnv = realEnv;

/** Swaps the environment (tests); null puts the real one back. */
export function setCreateAgentEnv(next: CreateAgentEnv | null): void {
  env = next ?? realEnv;
}

export async function createOrgAgent(input: CreateAgentInput): Promise<CreateAgentResult> {
  if (!env.providerExists(input.providerId)) throw new OrgError("providerId is not a provider PPM knows");
  const first = input.firstMessage?.trim() || null;
  if (first && first.length > ORG_FIRST_MESSAGE_MAX) throw new OrgError(`The first message may be at most ${ORG_FIRST_MESSAGE_MAX} characters`);
  const project = orgService.checkNewAgent(input);
  // `checkNewAgent` accepted it, so it cleans to a title.
  const title = cleanOrgLabel(input.title, ORG_TITLE_MAX)!;

  let chat: { id: string; providerId: string };
  try {
    chat = await env.createChat({ providerId: input.providerId, projectName: project.name, projectPath: project.path, title });
  } catch (e) {
    throw new OrgError(`The chat could not be created: ${(e as Error).message}`, 400);
  }
  let member: OrgMemberRow;
  let roleGiven = false;
  try {
    member = orgService.addMember({
      project: project.name, sessionId: chat.id, title: input.title, icon: input.icon,
      superiorSessionId: input.superiorSessionId, departmentId: input.departmentId, providerId: chat.providerId,
      createdBy: { kind: "user" },
    });
    roleGiven = true;
    env.announceCreated({ sessionId: chat.id, providerId: chat.providerId, projectName: project.name, title });
  } catch (e) {
    // Anything that goes wrong once the chat exists takes the chat, and its role if it got one, with it.
    if (roleGiven) {
      try { orgService.removeMember(chat.id); } catch (removeError) { log.warn(`could not take the role off chat ${chat.id}: ${(removeError as Error).message}`); }
    }
    await env.discardChat(chat.providerId, chat.id);
    throw e;
  }

  if (!first) return { member, sessionId: chat.id, firstMessage: null };
  const sent = await env.sendFirstMessage(chat.id, first, { projectName: project.name, providerId: chat.providerId });
  if (!sent.ok) log.warn(`agent ${chat.id} was created but its first message was not sent: ${sent.error}`);
  return { member, sessionId: chat.id, firstMessage: sent.ok ? { sent: true } : { sent: false, error: sent.error } };
}
