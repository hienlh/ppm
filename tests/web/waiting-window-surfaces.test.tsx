import { afterAll, expect, test } from "bun:test";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { installDom, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const { WaitingRow } = await import("../../src/web/components/assistant/waiting/waiting-row");
const { WaitingChoiceTile } = await import("../../src/web/components/assistant/waiting/waiting-choice-tile");
const { Kbd } = await import("../../src/web/components/assistant/waiting/waiting-kbd");
type Card = import("../../src/shared/assistant-cards").AssistantCard;
afterAll(uninstallDom);

// "Waiting on you" has two surfaces: `bg-bg` is the window (header, list, detail, answer area) and `bg-panel` is whatever sits
// on it (the row being read, the answer tiles, fields, key caps). These tests pin that, so a tint or a third level cannot creep back.

const NOW = Date.now();
const card = { id: "c1", kind: "needs_decision", title: "Decide", body: "", projectName: "Nxsys", projectKey: null, sessionId: "m", status: "open",
  createdAt: NOW - 60_000, updatedAt: NOW, answer: null, okOffered: true, payload: {} } as unknown as Card;
const classes = (el: Element) => (el.getAttribute("class") ?? "").split(/\s+/);

test("the open row is the raised surface with a hairline, not a tint; a closed row has no fill", async () => {
  for (const selected of [true, false]) {
    const view = await mount(<WaitingRow card={card} selected={selected} unread={false} onSelect={() => {}} now={NOW} />);
    try {
      const row = view.container.querySelector("[data-waiting-item]")!;
      const c = classes(row);
      expect(c.includes("bg-panel")).toBe(selected);
      expect(c.includes("bg-accent-wash")).toBe(false);
      expect(row.getAttribute("aria-current")).toBe(String(selected));
    } finally { await view.unmount(); }
  }
});

test("an answer tile is the raised surface; picking it only changes its border; its number cap sits on the window colour", async () => {
  for (const selected of [true, false]) {
    const view = await mount(<WaitingChoiceTile index={0} label="OK" description="go" selected={selected} onSelect={() => {}} />);
    try {
      const tile = view.container.querySelector("[data-question-option]")!;
      const c = classes(tile);
      expect(c).toContain("bg-panel");
      expect(c).not.toContain("bg-panel-2");
      expect(c).not.toContain("bg-accent-wash");
      expect(c.includes("border-primary")).toBe(selected);
      const number = tile.querySelector("span[aria-hidden]")!;
      expect(classes(number).includes("bg-bg")).toBe(!selected);
    } finally { await view.unmount(); }
  }
});

test("a key cap is the raised surface", async () => {
  const view = await mount(<Kbd readable>A</Kbd>);
  try {
    const c = classes(view.container.querySelector("kbd")!);
    expect(c).toContain("bg-panel");
    expect(c).not.toContain("bg-panel-2");
  } finally { await view.unmount(); }
});

test("the window's own files fill with bg-bg or bg-panel only: no panel-2, no tinted selection, no panel-coloured pane or answer area", () => {
  const dir = join(import.meta.dir, "../../src/web/components/assistant/waiting");
  const files = readdirSync(dir).filter((f) => f.endsWith(".tsx"));
  expect(files.length).toBeGreaterThan(5);
  for (const f of files) {
    // The one allowed mention is the window's own override of the shared parts (checked below), and the comment above it.
    const text = readFileSync(join(dir, f), "utf8").split("\n").filter((l) => !l.includes("[&_.bg-panel-2]") && !l.trimStart().startsWith("//")).join("\n");
    expect(text.includes("bg-panel-2")).toBe(false);
  }
  const pane = readFileSync(join(dir, "waiting-list-pane.tsx"), "utf8");
  expect(pane).toMatch(/<aside className=\{cn\("flex min-h-0 flex-col bg-bg"/);
  expect(readFileSync(join(dir, "waiting-decision-view.tsx"), "utf8")).toMatch(/border-t border-border-soft bg-bg" data-pinned-actions/);
  expect(readFileSync(join(dir, "waiting-rail.tsx"), "utf8")).toMatch(/border-r border-border-soft bg-bg py-2/);
  // The shared card parts the window draws (working chat, draft) ask for panel-2; inside the window that is the same raised surface.
  expect(readFileSync(join(dir, "waiting-window.tsx"), "utf8")).toContain("[&_.bg-panel-2]:bg-panel");
});
