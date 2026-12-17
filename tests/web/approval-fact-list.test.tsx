import { afterAll, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { installDom, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const { ApprovalFactList } = await import("../../src/web/components/chat/approval-fact-list");
afterAll(uninstallDom);

// The geometry itself is checked in a real browser by tests/e2e/approval-card-layout-e2e.mjs; these keep its structure from drifting.

test("the rows are laid out by the list's own container: stacked until it is 26rem, then a capped label column and a value column of at least 10rem", async () => {
  const view = await mount(<ApprovalFactList rows={[{ key: "a", label: "ai.codex.account_pool.max_share", value: "30% → 0%" }, { key: "b", label: "Asks because", value: "why", valueClassName: "text-warning" }]} />);
  try {
    const wrap = view.container.querySelector<HTMLElement>("[data-approval-facts]")!;
    expect(wrap.className).toContain("@container");
    const dl = wrap.querySelector("dl")!;
    expect(dl.className).toContain("grid-cols-1");
    expect(dl.className).toContain("@[26rem]:grid-cols-[fit-content(11rem)_minmax(10rem,1fr)]");
    const labels = [...wrap.querySelectorAll<HTMLElement>("[data-fact-label]")];
    const values = [...wrap.querySelectorAll<HTMLElement>("[data-fact-value]")];
    expect(labels.map((l) => l.textContent)).toEqual(["ai.codex.account_pool.max_share", "Asks because"]);
    expect(values.map((v) => v.textContent)).toEqual(["30% → 0%", "why"]);
    // a long unbroken label may break anywhere, so it cannot widen the label column; neither cell may refuse to shrink
    for (const l of labels) { expect(l.className).toContain("[overflow-wrap:anywhere]"); expect(l.className).toContain("min-w-0"); }
    for (const v of values) expect(v.className).toContain("min-w-0");
    expect(values[1]!.className).toContain("text-warning");
  } finally { await view.unmount(); }
});

test("no approval card lays its facts out with an auto-sized label column any more", () => {
  const root = join(import.meta.dir, "../../src/web/components");
  for (const f of ["chat/approval-card.tsx", "assistant/cards/approval-mirror-card.tsx"]) {
    const source = readFileSync(join(root, f), "utf8");
    expect(source).not.toMatch(/grid-cols-\[auto_/);
    expect(source).toContain("ApprovalFactList");
  }
});
