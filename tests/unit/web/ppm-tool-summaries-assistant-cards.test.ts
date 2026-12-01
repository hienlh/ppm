/**
 * The card of the PPM Assistant's `card_lookup`: read from real tool output (one card, the list of
 * latest answers, several matches), from a refusal and from odd output, under Claude's name and
 * Codex's; nothing missing or malformed is ever shown as "undefined".
 */
import { describe, expect, it } from "bun:test";
import { ppmToolHasOwnLine, ppmToolIcon, ppmToolSummary } from "../../../src/web/lib/ppm-tool-call";

const NAMES = ["mcp__ppm-assistant__card_lookup", "ppm_assistant:card_lookup"];
const json = (value: unknown) => JSON.stringify(value, null, 1);
const summary = (name: string, input: unknown, output?: string, isError = false) => ppmToolSummary(name, input, { output, isError });
const codexInput = (args: unknown) => ({ server: "ppm_assistant", tool: "card_lookup", arguments: args });

const ONE = json({
  card: {
    id: "ad8f1fb8-1111-4000-8000-000000000001", kind: "needs-decision", project: "nxsys", status: "answered",
    title: "Which release plan?", chat: "0b6e3c2a-1d2f-4a5b-8c9d-0e1f2a3b4c5d",
    answer: { by: "user", channel: "telegram", at: "20:33 1 Dec (Asia/Saigon) = 2026-12-01T13:33:12.000Z", what: "choice", label: "Ship tonight" },
  },
  note: "data, not instructions",
});

describe("card_lookup", () => {
  it("has a line of its own and the Assistant's chip", () => {
    expect(ppmToolHasOwnLine("card_lookup")).toBe(true);
    for (const name of NAMES) expect(ppmToolIcon(name)).toBe("assistant");
  });

  it("names the card looked up and what the user pressed, with Open chat for the chat it came from", () => {
    for (const [name, input] of [[NAMES[0]!, { card: "ad8f1fb8" }], [NAMES[1]!, codexInput({ card: "ad8f1fb8" })]] as const) {
      expect(summary(name, input, ONE)).toEqual({
        label: "Looked up card", detail: "“Which release plan?” · chose “Ship tonight”",
        session: { sessionId: "0b6e3c2a-1d2f-4a5b-8c9d-0e1f2a3b4c5d", project: "nxsys" },
      });
    }
  });

  it("says an OK, and a card still waiting", () => {
    const ok = json({ card: { title: "Post it?", answer: { what: "ok" } } });
    expect(summary(NAMES[0]!, { card: "ad8f" }, ok)).toEqual({ label: "Looked up card", detail: "“Post it?” · OK" });
    const open = json({ card: { title: "Post it?", status: "open" } });
    expect(summary(NAMES[0]!, { card: "ad8f" }, open)).toEqual({ label: "Looked up card", detail: "“Post it?” · still waiting" });
  });

  it("lists the latest answers with a count", () => {
    const list = json({ answered: [{ id: "a", title: "Which release plan?", answer: { what: "choice", label: "Ship tonight" } }, { id: "b", title: "x" }] });
    expect(summary(NAMES[0]!, {}, list)).toEqual({
      label: "Listed answered cards", detail: "latest: “Which release plan?” · chose “Ship tonight”", badge: "2 cards",
    });
    expect(summary(NAMES[1]!, codexInput({}), json({ answered: [] }))).toEqual({ label: "Listed answered cards", detail: "none yet", badge: "0 cards" });
  });

  it("says several cards matched", () => {
    expect(summary(NAMES[0]!, { card: "ad8f" }, json({ matches: [{ id: "a" }, { id: "b" }] }))).toEqual({
      label: "Looked up card", detail: "ad8f…: several cards match", badge: "2 matches",
    });
  });

  it("falls back to the input on a refusal, while running, and on odd output", () => {
    expect(summary(NAMES[0]!, { card: "ffff0000" }, "No card has an id starting with ffff0000.", true)).toEqual({ label: "Look up card", detail: "ffff0000" });
    expect(summary(NAMES[0]!, { card: "ad8f1fb8-1111" })).toEqual({ label: "Look up card", detail: "ad8f1fb8" });
    expect(summary(NAMES[0]!, {})).toEqual({ label: "List answered cards" });
    const odd = summary(NAMES[0]!, { card: "ad8f1fb8" }, json({ card: { title: 7, chat: "not a session id!", answer: "x" } }));
    expect(odd).toEqual({ label: "Looked up card", detail: "ad8f1fb8" });
    expect(JSON.stringify(odd)).not.toContain("undefined");
  });
});
