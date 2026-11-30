/**
 * The note an AI's change to the team leaves (`org/org-change-events.ts`): an agent created or
 * changed without asking, told after the fact in PPM and on Telegram. It is a `rules_note` card (a
 * note, never waiting on the user) carrying `payload.teamChange`, which the card views show as
 * "Team changed" with each field as it was and as it is, and which opens the agent's chat.
 */
import type { OrgChangeEvent } from "../org/org-change-events.ts";
import type { AssistantCards } from "./assistant-cards.service.ts";
import { cleanCardBody } from "./card-text-cleaning.ts";

const MAX_LINE = 200;
const MAX_RULE_LINES = 40;

export function orgChangeCard(cards: Pick<AssistantCards, "create">, e: OrgChangeEvent): void {
  const who = cleanCardBody(e.byChat, 80);
  const agent = cleanCardBody(e.agentTitle, 80);
  const title = e.type === "agent_created" ? `${who} created the agent "${agent}"` : `${who} changed the agent "${agent}"`;
  const undo = e.type === "agent_created"
    ? "Done without asking you. To undo it, archive the agent on the chart."
    : "Done without asking you. To undo it, change it back on the chart.";
  const rules = (e.rules ?? "").split(/\r?\n/).filter((l) => l.trim()).slice(0, MAX_RULE_LINES).map((l) => cleanCardBody(l, MAX_LINE));
  cards.create({
    kind: "rules_note",
    projectName: e.projectName, projectPath: null, projectKey: e.projectKey, sessionId: e.agentSessionId,
    title,
    body: e.warning ? `${undo} ${cleanCardBody(e.warning, 300)}` : undo,
    payload: {
      teamChange: {
        project: e.projectName,
        agentSessionId: e.agentSessionId,
        agentTitle: agent,
        providerId: e.agentProviderId,
        facts: e.changes.map((c) => ({ label: cleanCardBody(c.label, 40), from: c.from === null ? null : cleanCardBody(c.from, MAX_LINE), to: cleanCardBody(c.to, MAX_LINE) })),
      },
      ...(rules.length ? { added: rules } : {}),
    },
  });
}
