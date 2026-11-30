/**
 * What the user is told when an AI changes the team without asking (`org-change-events.ts`): one
 * note card naming the chat that did it, each field as it was and as it is, the new agent's first
 * rules, the way to undo it, and a link to the agent's chat — the same note on Telegram, shown as
 * "Team changed" rather than as a rules note.
 */
import { describe, expect, it } from "bun:test";
import { orgChangeCard } from "../../../src/services/assistant-cards/org-change-cards.ts";
import type { NewCard } from "../../../src/services/assistant-cards/assistant-cards.service.ts";
import type { OrgChangeEvent } from "../../../src/services/org/org-change-events.ts";
import { formatManagerCard } from "../../../src/services/assistant-telegram/assistant-telegram-card-kinds.ts";
import type { AssistantCard } from "../../../src/shared/assistant-cards.ts";

function cardFor(e: OrgChangeEvent): NewCard {
  const made: NewCard[] = [];
  orgChangeCard({ create: (c: NewCard) => { made.push(c); return null as never; } }, e);
  expect(made).toHaveLength(1);
  return made[0]!;
}

const created: OrgChangeEvent = {
  type: "agent_created", projectName: "ppm", projectKey: "k", agentSessionId: "s-mail", agentProviderId: "codex", agentTitle: "Mail manager",
  byChat: "QL PPM",
  changes: [{ label: "Title", from: null, to: "Mail manager" }, { label: "Reports to", from: null, to: "The project's manager chat" }],
  rules: "- never send without asking\n\n- reply in English",
  warning: "This agent runs every tool without asking.",
};

describe("the note for an agent an AI created", () => {
  it("names the chat, states the role and its first rules, says how to undo it, and opens the agent's chat", () => {
    const card = cardFor(created);
    expect(card).toMatchObject({ kind: "rules_note", projectName: "ppm", projectKey: "k", sessionId: "s-mail" });
    expect(card.title).toBe('QL PPM created the agent "Mail manager"');
    expect(card.body).toContain("archive the agent on the chart");
    expect(card.body).toContain("runs every tool without asking");
    expect(card.payload).toMatchObject({
      teamChange: { project: "ppm", agentSessionId: "s-mail", agentTitle: "Mail manager", providerId: "codex", facts: created.changes },
      added: ["- never send without asking", "- reply in English"],
    });
  });

  it("reaches Telegram as Team changed, with every field and the rules", () => {
    const card = cardFor(created);
    const tg = formatManagerCard({ ...card, provenance: null, okOffered: false, payload: card.payload! } as unknown as AssistantCard, "full");
    expect(tg.html).toContain("👥 <b>Team changed</b> · ppm");
    expect(tg.html).toContain("Title: Mail manager");
    expect(tg.html).toContain("Reports to: The project's manager chat");
    expect(tg.html).toContain("never send without asking");
    // A note asks nothing.
    expect(tg.buttons).toEqual([]);
  });

  it("keeps the fields off a phone set to titles only", () => {
    const card = cardFor(created);
    const tg = formatManagerCard({ ...card, provenance: null, okOffered: false, payload: card.payload! } as unknown as AssistantCard, "title");
    expect(tg.html).toContain("QL PPM created the agent &quot;Mail manager&quot;");
    expect(tg.html).not.toContain("Reports to");
  });
});

describe("the note for an agent an AI changed", () => {
  it("shows each field as it was and as it is now", () => {
    const card = cardFor({
      type: "agent_changed", projectName: "ppm", projectKey: "k", agentSessionId: "s-rev", agentProviderId: "claude", agentTitle: "Reviewer",
      byChat: "PPM Assistant", changes: [{ label: "Reports to", from: "QL Review PR", to: "The project's manager chat" }],
    });
    expect(card.title).toBe('PPM Assistant changed the agent "Reviewer"');
    expect(card.body).toContain("change it back on the chart");
    expect(card.payload?.added).toBeUndefined();
    const tg = formatManagerCard({ ...card, provenance: null, okOffered: false, payload: card.payload! } as unknown as AssistantCard, "full");
    expect(tg.html).toContain("Reports to: QL Review PR → The project's manager chat");
  });
});
