/**
 * Card clarity (ppm/280): every button on a decision card says what it does; one that cannot be undone
 * is drawn as a warning and acts only on a second press that repeats what it does; a press names the
 * card's version, so one drawn before `report_update` rewrote the card is refused by the server; and
 * `report_update` gets a card like every PPM tool. The card shapes are the ones
 * `ppm-server/src/assistant/report_tools.rs` stores.
 */
import { afterAll, afterEach, expect, it } from "bun:test";
import { click, installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { CardChoices } = await import("../../src/web/components/assistant/cards/card-choices");
const { ToolCard } = await import("../../src/web/components/chat/tool-cards");
const { ppmToolHasOwnLine, ppmToolIcon } = await import("../../src/web/lib/ppm-tool-call");
const { cardVersion, decisionTiles } = await import("../../src/web/lib/decision-set/decision-set-model");
const { sendDecision } = await import("../../src/web/lib/decision-set/decision-set-send");
const { okDoes, okIrreversible, CONFIRM_IRREVERSIBLE } = await import("../../src/shared/assistant-cards");
const { CARD_TOOLS } = await import("../../src/shared/card-withdraw");
const { ppmToolOn } = await import("../../src/shared/ppm-tools");
type Card = import("../../src/shared/assistant-cards").AssistantCard;

let view: Mounted | null = null;
afterEach(async () => { await view?.unmount(); view = null; });

const OPTIONS = [
  { id: "back", label: "Restore 1.4", description: "Puts 1.4 back now; the site is down about 30 minutes.", irreversible: true },
  { id: "wait", label: "Patch 1.5", description: "Keeps 1.5 up; a patch by 20:00." },
];

function card(payload: Record<string, unknown>, over: Partial<Card> = {}): Card {
  return {
    id: "c1234567-0000-4000-8000-000000000000", kind: "urgent", projectKey: "/p", projectName: "nxsys", sessionId: "mgr-1",
    title: "Site down", body: "", status: "open", payload, okOffered: true, createdAt: 1, updatedAt: 1, ...over,
  } as unknown as Card;
}

it("an irreversible choice asks again with what it does; a plain one answers at once", async () => {
  const pressed: Array<[string, boolean]> = [];
  view = await mount(<CardChoices options={OPTIONS} pressable disabled={false} onChoose={(id, confirmed) => pressed.push([id, confirmed])} />);
  const c = view.container;
  const back = c.querySelector("[data-card-choice='back']")!;
  expect(back.hasAttribute("data-irreversible")).toBe(true);
  expect(back.textContent).toContain("Puts 1.4 back now; the site is down about 30 minutes.");
  expect(back.textContent).toContain("Cannot be undone");
  await click(back);
  expect(pressed).toEqual([]);
  const ask = c.querySelector("[data-card-confirm]")!;
  expect(ask.textContent).toContain("This cannot be undone. “Restore 1.4”: Puts 1.4 back now; the site is down about 30 minutes.");
  const cancel = [...ask.querySelectorAll("button")].find((b) => b.textContent?.startsWith("Cancel"))!;
  await click(cancel);
  expect(c.querySelector("[data-card-confirm]")).toBeNull();
  expect(pressed).toEqual([]);
  await click(back);
  const yes = [...c.querySelectorAll("[data-card-confirm] button")].find((b) => b.textContent?.startsWith("Yes, do it"))!;
  await click(yes);
  expect(pressed).toEqual([["back", true]]);
  await click(c.querySelector("[data-card-choice='wait']"));
  expect(pressed).toEqual([["back", true], ["wait", false]]);
});

it("an OK says what it does: its own does, or sending the draft", () => {
  expect(okDoes({ does: " Deletes the bucket now. " })).toBe("Deletes the bucket now.");
  expect(okDoes({ draft: { to: "Jim", text: "Hi", sha256: "0" } })).toBe("Sends this message to Jim.");
  expect(okDoes({})).toBeUndefined();
  expect(okIrreversible({ irreversible: true })).toBe(true);
  expect(okIrreversible({ irreversible: true, options: OPTIONS })).toBe(false);
});

it("the decision set marks an irreversible tile and a rewritten card is a new version", () => {
  const tiles = decisionTiles(card({ options: OPTIONS }));
  expect(tiles.map((t) => [t.key, t.irreversible ?? false])).toEqual([["choose:back", true], ["choose:wait", false]]);
  const ok = decisionTiles(card({ does: "Deletes the bucket now.", irreversible: true }));
  expect(ok[0]).toMatchObject({ key: "ok", description: "Deletes the bucket now.", irreversible: true });
  expect(cardVersion(card({ options: OPTIONS, rev: 1 }))).not.toBe(cardVersion(card({ options: OPTIONS, rev: 2 })));
});

it("the decision set asks the user before an irreversible press and only then sends it confirmed, with the card's version", async () => {
  const calls: unknown[][] = [];
  let refuse = true;
  const api = {
    ok: async () => ({ card: card({}) }),
    choose: async (...args: unknown[]) => {
      calls.push(args);
      if (refuse && args[3] !== true) throw Object.assign(new Error(CONFIRM_IRREVERSIBLE), { confirm: true });
      return { card: card({ options: OPTIONS }, { status: "answered" }) };
    },
    reply: async () => ({ card: card({}) }),
    refusal: (e: unknown) => ({ error: (e as Error).message, question: "This cannot be undone. “Restore 1.4”: Puts 1.4 back now" }),
  };
  const c = card({ options: OPTIONS, rev: 3 });
  // "Send all" never confirms it for the user.
  const first = await sendDecision(c, { kind: "choose", optionId: "back" }, api, { confirmStale: true });
  expect(first).toMatchObject({ status: "confirm", question: "This cannot be undone. “Restore 1.4”: Puts 1.4 back now" });
  const second = await sendDecision(c, { kind: "choose", optionId: "back" }, api, { confirmAge: true });
  expect(second.status).toBe("sent");
  expect(calls).toEqual([[c.id, "back", 3, false], [c.id, "back", 3, true]]);
  refuse = false;
});

it("report_update gets a card: a readable name and one line from its call and answer", async () => {
  expect(ppmToolIcon("mcp__ppm-sessions__report_update")).toBe("report");
  expect(ppmToolHasOwnLine("report_update")).toBe(true);
  const input = { card: "c1234567", reason: "19:10: restore ready", options: OPTIONS };
  view = await mount(
    <ToolCard
      tool={{ type: "tool_use", tool: "mcp__ppm-sessions__report_update", input, toolUseId: "t1" } as never}
      result={{ type: "tool_result", output: JSON.stringify([{ type: "text", text: JSON.stringify({ cardId: "c1234567-0000", rev: 2, note: "Updated" }) }]), isError: false, toolUseId: "t1" } as never}
      completed
    />,
  );
  expect(view.container.querySelector("[data-ppm-tool-summary]")?.textContent).toBe("Updated card c1234567 · options changed · version 3 · 19:10: restore ready");
  await view.unmount();
  // Codex's name, and an error: still a line from the input, never "undefined".
  view = await mount(
    <ToolCard
      tool={{ type: "tool_use", tool: "ppm_sessions:report_update", input: { server: "ppm_sessions", tool: "report_update", arguments: { card: "c1234567", reason: "x", body: "b" } }, toolUseId: "t2" } as never}
      result={{ type: "tool_result", output: "That card no longer waits", isError: true, toolUseId: "t2" } as never}
      completed
    />,
  );
  const text = view.container.textContent ?? "";
  expect(view.container.querySelector("[data-ppm-tool-summary]")?.textContent).toContain("c1234567");
  expect(text).not.toContain("undefined");
});

it("report_update is a card tool, on unless the user turns it off", () => {
  expect(CARD_TOOLS as readonly string[]).toContain("report_update");
  expect(ppmToolOn({}, "report_update")).toBe(true);
  expect(ppmToolOn({ ppm_tools: { report_update: false } }, "report_update")).toBe(false);
});
