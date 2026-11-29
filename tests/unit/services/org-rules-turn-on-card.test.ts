/**
 * The note filed once, per project, when the agent org chart is turned on: the project's rules now
 * apply to agents and child chats, with a button to the Rules screen. It never marks a decision as
 * waiting: it is a note.
 */
import { describe, expect, it } from "bun:test";
import { rulesEventCard, type EventCardsDeps } from "../../../src/services/assistant-cards/assistant-event-cards.ts";
import type { NewCard } from "../../../src/services/assistant-cards/assistant-cards.service.ts";

function fileCard(event: { agents: number; childChats: number; lines: number }): NewCard {
  const created: NewCard[] = [];
  const deps = { cards: { create: (input: NewCard) => { created.push(input); return {} as never; } }, now: () => 1, openBy: () => [] } as unknown as EventCardsDeps;
  rulesEventCard(deps, { type: "rules_apply_to_team", projectKey: "/work/ppm", projectName: "ppm", sessionId: "s1", ...event });
  expect(created).toHaveLength(1);
  return created[0]!;
}

describe("the rules-now-apply note", () => {
  it("names the project, the number of lines and who they now reach, and points at the Rules screen", () => {
    const card = fileCard({ lines: 16, agents: 3, childChats: 2 });
    expect(card).toMatchObject({
      kind: "rules_note", projectName: "ppm", sessionId: "s1",
      title: "Project rules of ppm (16 lines) now apply to 3 agents and 2 child chats",
      payload: { openRules: { project: "ppm" } },
    });
  });

  it("uses the singular for one", () => {
    expect(fileCard({ lines: 1, agents: 1, childChats: 1 }).title).toBe("Project rules of ppm (1 line) now apply to 1 agent and 1 child chat");
  });
});

describe("the note for a write from outside the page", () => {
  it("names the layer and what the request did, and quotes the lines", () => {
    const created: NewCard[] = [];
    const deps = { cards: { create: (input: NewCard) => { created.push(input); return {} as never; } }, now: () => 1, openBy: () => [] } as unknown as EventCardsDeps;
    rulesEventCard(deps, { type: "rules_layer_foreign", layer: "Global", action: "edit", fetchSite: null, added: ["- new"], removed: ["- old"] });
    expect(created[0]).toMatchObject({
      kind: "rules_note", projectName: null, sessionId: null,
      title: 'Something outside the PPM page edited the "Global" rules',
      payload: { added: ["- new"], removed: ["- old"] },
    });
    expect(created[0]!.body).toContain("no page at all");
  });
});
