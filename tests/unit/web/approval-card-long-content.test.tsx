/**
 * A long approval card stays answerable: its answer row sticks to the bottom of whatever scrolls
 * it (unless the card around it already sticks a row there), and a long text scrolls inside a cap
 * that one press lifts, showing every character. The layout itself is measured in a browser by
 * tests/e2e/long-approval-card-scroll-e2e.mjs; this checks the switches.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { installDom, uninstallDom, mount, click, type Mounted } from "../../helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { ApprovalActions, ApprovalActionsStickyContext, CappedBlock } = await import("../../../src/web/components/chat/approval-card-long-content");
const { CollabApprovalCard } = await import("../../../src/web/components/chat/collab-approval-card");
const { DbExecuteApprovalCard } = await import("../../../src/web/components/chat/db-execute-approval-card");

let view: Mounted | null = null;
afterEach(async () => { await view?.unmount(); view = null; });

/** happy-dom lays nothing out, so a block is made to report a height taller than its cap. */
function pretendOverflow(scrollHeight: number, clientHeight: number): () => void {
  const proto = HTMLElement.prototype as unknown as Record<string, unknown>;
  const saved = ["scrollHeight", "clientHeight"].map((k) => [k, Object.getOwnPropertyDescriptor(proto, k)] as const);
  Object.defineProperty(proto, "scrollHeight", { configurable: true, get: () => scrollHeight });
  Object.defineProperty(proto, "clientHeight", { configurable: true, get: () => clientHeight });
  return () => {
    for (const [k, d] of saved) {
      if (d) Object.defineProperty(proto, k, d);
      else delete proto[k];
    }
  };
}

const SCRIPT = Array.from({ length: 150 }, (_, i) => `console.log("line ${i + 1}");`).join("\n");

describe("ApprovalActions", () => {
  it("sticks to the bottom of the scroller by default", async () => {
    view = await mount(<ApprovalActions><button type="button">Allow</button></ApprovalActions>);
    const row = view.container.querySelector("[data-approval-actions]")!;
    expect(row.getAttribute("data-approval-actions")).toBe("sticky");
    expect(row.className).toContain("sticky");
    expect(row.className).toContain("bottom-0");
  });

  it("stays in the flow inside a card that already sticks its own row to the same edge", async () => {
    view = await mount(
      <ApprovalActionsStickyContext.Provider value={false}>
        <ApprovalActions><button type="button">Submit</button></ApprovalActions>
      </ApprovalActionsStickyContext.Provider>,
    );
    const row = view.container.querySelector("[data-approval-actions]")!;
    expect(row.className).not.toContain("sticky");
  });
});

describe("CappedBlock", () => {
  it("shows no button when the text fits under its cap", async () => {
    view = await mount(<CappedBlock text="short" capClassName="max-h-80 overflow-y-auto">short</CappedBlock>);
    expect(view.container.querySelector("[data-capped-block-toggle]")).toBeNull();
    expect(view.container.querySelector("pre")!.className).toContain("max-h-80");
  });

  it("caps a long text, then shows all of it and folds it again", async () => {
    const restore = pretendOverflow(4000, 320);
    try {
      view = await mount(<CappedBlock text={SCRIPT} capClassName="max-h-80 overflow-y-auto">{SCRIPT}</CappedBlock>);
      const block = view.container.querySelector("pre")!;
      const toggle = () => view!.container.querySelector<HTMLButtonElement>("[data-capped-block-toggle]")!;
      expect(block.getAttribute("data-capped-block")).toBe("capped");
      expect(block.className).toContain("max-h-80");
      // Capped is still everything: the cap scrolls, it does not cut.
      expect(block.textContent).toBe(SCRIPT);
      expect(toggle().textContent).toBe("Show all 150 lines");
      expect(toggle().getAttribute("aria-expanded")).toBe("false");

      await click(toggle());
      expect(block.getAttribute("data-capped-block")).toBe("open");
      expect(block.className).not.toContain("max-h-80");
      expect(toggle().textContent).toBe("Collapse");
      expect(toggle().getAttribute("aria-expanded")).toBe("true");

      await click(toggle());
      expect(block.className).toContain("max-h-80");
    } finally {
      restore();
    }
  });
});

describe("cards with long content", () => {
  it("a script schedule card keeps its answers in the sticky row and its script whole behind the cap", async () => {
    const restore = pretendOverflow(4000, 320);
    try {
      view = await mount(<CollabApprovalCard requestId="r1" input={{
        kind: "schedule", action: "create_script",
        summary: {
          headline: "Create the script schedule \"watch\"",
          facts: [{ label: "Description (the AI's words, not checked)", value: "Runs every minute. ".repeat(30) }],
          body: { label: "Script (runs exactly as shown)", text: SCRIPT, format: "code" },
        },
      }} />);
      const row = view.container.querySelector("[data-approval-actions]")!;
      expect([...row.querySelectorAll("button")].map((b) => b.textContent)).toEqual(["Allow once", "Deny"]);
      const script = [...view.container.querySelectorAll("pre")].find((p) => p.textContent === SCRIPT);
      expect(script).toBeTruthy();
      // The script and the long description each get their own Show all.
      const toggles = [...view.container.querySelectorAll("[data-capped-block-toggle]")].map((b) => b.textContent);
      expect(toggles).toContain("Show all 150 lines");
      expect(toggles).toContain("Show all");
    } finally {
      restore();
    }
  });

  it("a database change keeps the password and Run once in the sticky row, at the button standard", async () => {
    view = await mount(<DbExecuteApprovalCard requestId="r2" input={{
      connectionId: 1, connectionName: "prod", dbType: "postgres", group: null, color: null, readonly: false,
      sql: "UPDATE t SET x = 1;\n".repeat(150), reason: "Backfill the flag", passwordRequired: true,
    }} />);
    const row = view.container.querySelector("[data-approval-actions]")!;
    expect(row.querySelector("input[type=password]")).toBeTruthy();
    const run = [...row.querySelectorAll("button")].find((b) => b.textContent === "Run once")!;
    expect(run.className).toContain("h-7");
    expect(run.className).not.toContain("h-11");
  });
});
