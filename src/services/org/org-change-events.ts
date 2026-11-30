/**
 * What an AI did to the team without asking: an agent it created (`create_session` with a `role`)
 * or changed (`org_member_update`). Neither waits for the user any more; each is said once, after
 * the fact, as a note card in PPM and on Telegram that names the chat that did it and what changed
 * (`assistant-cards/org-change-cards.ts`). A change is undone on the chart itself: an agent created
 * by mistake is archived, a moved one moved back, an archived one restored.
 */
import { createLogger } from "../logger.ts";

const log = createLogger("org");

/** One field as it was and as it is now; `from` is null for a new agent. */
export interface OrgFieldChange {
  label: string;
  from: string | null;
  to: string;
}

export interface OrgChangeEvent {
  type: "agent_created" | "agent_changed";
  projectName: string;
  projectKey: string;
  /** The agent the change is about, so the card opens its chat. */
  agentSessionId: string;
  agentProviderId: string | null;
  agentTitle: string;
  /** The chat that made the change, in words ("QL PPM", "PPM Assistant"). */
  byChat: string;
  changes: OrgFieldChange[];
  /** A new agent's first rules, in full; null for none. */
  rules?: string | null;
  /** Said plainly on the card, e.g. that the new agent runs every tool without asking. */
  warning?: string;
}

type Listener = (event: OrgChangeEvent) => void;
const listeners = new Set<Listener>();

export const orgChangeEvents = {
  on(listener: Listener): () => void {
    listeners.add(listener);
    return () => { listeners.delete(listener); };
  },
  emit(event: OrgChangeEvent): void {
    log.info(`${event.type} project=${event.projectName} agent=${event.agentSessionId} by="${event.byChat}" (${event.changes.map((c) => c.label).join(", ")})`);
    for (const listener of listeners) {
      try {
        listener(event);
      } catch (e) {
        log.warn(`a ${event.type} listener failed: ${(e as Error).message}`);
      }
    }
  },
};
