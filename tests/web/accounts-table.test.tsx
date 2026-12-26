/**
 * Settings → Accounts as a table: which columns show at which width, that a row opens in place with
 * its details and rare actions, that each action reaches its handler, and that the detail body stands
 * on its own (the piece a later tiles-and-drawer layout reuses).
 */
import { afterAll, describe, expect, it, setSystemTime } from "bun:test";
import { useState } from "react";
import { installDom, mount, click, uninstallDom } from "./helpers/react-dom";
import { CLAUDE_ACCOUNTS, CLAUDE_USAGE, NOW } from "./accounts-view-fixtures";

installDom();
// The components read the clock themselves ("Refilled" once a reset has passed): hold it at the fixtures' "now".
setSystemTime(new Date(NOW));
const { claudeRows } = await import("../../src/web/lib/accounts-view/claude-account-rows");
const { codexRows } = await import("../../src/web/lib/accounts-view/codex-account-rows");
const { summarizeAccounts } = await import("../../src/web/lib/accounts-view/accounts-summary");
const { tableLayout, tableTier } = await import("../../src/web/components/settings/accounts/accounts-table-layout");
const { AccountsTable } = await import("../../src/web/components/settings/accounts/accounts-table");
const { AccountDetailBody } = await import("../../src/web/components/settings/accounts/account-detail-body");
const { summaryCells } = await import("../../src/web/components/settings/accounts/accounts-summary-strip");
type Actions = import("../../src/web/components/settings/accounts/account-row-actions").AccountRowActions;
type Row = import("../../src/web/lib/accounts-view/account-row-model").AccountRow;

afterAll(() => { setSystemTime(); uninstallDom(); });

const rows = claudeRows(CLAUDE_ACCOUNTS, CLAUDE_USAGE, "work", NOW);

function spyActions() {
  const calls: string[] = [];
  const rec = (name: string) => (row: Row, extra?: string) => { calls.push(extra ? `${name}:${row.id}:${extra}` : `${name}:${row.id}`); };
  const actions: Actions = {
    toggle: rec("toggle"), remove: rec("remove"), rename: rec("rename"), editCaps: rec("caps"), export: rec("export"),
    testToken: rec("test"), profile: rec("profile"), signIn: rec("signIn"), refreshUsage: rec("refresh"), setPriority: rec("setPriority"),
    move: (row, d) => calls.push(`move:${row.id}:${d}`),
  };
  return { calls, actions };
}

const chatsOf = (_p: string, id: string) => (id === "work"
  ? ["QL PPM", "ppm/495", "Nightly"].map((title, i) => ({ provider: "claude" as const, accountId: "work", sessionId: `s${i}`, project: "ppm", title }))
  : []);

function Harness({ width, actions }: { width: number; actions: Actions }) {
  const [openId, setOpenId] = useState<string | null>(null);
  return <AccountsTable provider="claude" rows={rows} openId={openId} onOpenChange={setOpenId} actions={actions} chatsOf={chatsOf} widthOverride={width} />;
}

describe("columns by width", () => {
  it("follows the design's breakpoints", () => {
    expect([1100, 900, 899, 720, 719, 560, 559].map(tableTier)).toEqual(["wide", "wide", "mid", "mid", "narrow", "narrow", "phone"]);
    expect(tableLayout(1000, "claude", rows).columns).toEqual(["rank", "account", "5h", "week", "fable", "resets", "chats", "on", "more"]);
    const mid = tableLayout(800, "claude", rows);
    expect(mid.columns).toEqual(["rank", "account", "5h", "week", "resets", "on", "more"]);
    expect(mid.chatsAsChip && !mid.resetsAsChip).toBe(true);
    const narrow = tableLayout(650, "claude", rows);
    expect(narrow.columns).toEqual(["rank", "account", "5h", "week", "on", "more"]);
    expect(narrow.resetsAsChip).toBe(true);
  });

  it("leaves out what a provider does not have", () => {
    const codex = codexRows([{ id: "x", label: "Biz", type: "chatgpt", status: "active" }], {}, null, NOW);
    expect(tableLayout(1000, "codex", codex).columns).toEqual(["account", "5h", "week", "resets", "chats", "on", "more"]);
    expect(tableLayout(1000, "antigravity", []).columns).not.toContain("resets");
  });
});

describe("table", () => {
  it("draws one row per account with its state, rank and exact reset times", async () => {
    const view = await mount(<Harness width={1000} actions={spyActions().actions} />);
    const c = view.container;
    expect(c.querySelectorAll('[data-testid="account-row"]').length).toBe(7);
    expect([...c.querySelectorAll('[data-testid="account-row"]')].map((r) => r.getAttribute("data-state")))
      .toEqual(["ready", "near", "ready", "held", "relogin", "unknown", "off"]);
    expect(c.textContent).toContain("Fable weekly");
    expect(c.querySelector('[data-account-id="work"] [data-testid="account-next-turn"]')).not.toBeNull();
    expect(c.querySelector('[data-account-id="night"]')!.textContent).toContain("Held until");
    expect(c.querySelector('[data-account-id="spare"]')!.textContent).toContain("Not in rotation");
    const chip = c.querySelector('[data-account-id="work"] [data-testid="account-chats-chip"]')!;
    expect(chip.textContent).toBe("3");
    // It opens a menu: rule 3's chip size, 28px / 26px on a phone, never smaller.
    expect(chip.className).toContain("h-7");
    expect(chip.className).toContain("max-md:h-[26px]");
    await view.unmount();
  });

  it("opens a row in place, and its buttons reach their handlers", async () => {
    const { calls, actions } = spyActions();
    const view = await mount(<Harness width={1000} actions={actions} />);
    const c = view.container;
    await click(c.querySelector('[data-account-id="lab"] [data-testid="account-open"]'));
    const detail = c.querySelector('[data-testid="account-detail"]')!;
    expect(detail.getAttribute("data-account-id")).toBe("lab");
    await click(detail.querySelector('[data-testid="account-move-up"]'));
    await click(detail.querySelector('[data-testid="account-remove"]'));
    const byText = (t: string) => [...detail.querySelectorAll("button")].find((b) => b.textContent?.includes(t)) ?? null;
    await click(byText("Rename"));
    await click(byText("Edit caps"));
    expect(calls).toEqual(["move:lab:up", "remove:lab", "rename:lab", "caps:lab"]);
    // One row open at a time: opening another closes the first.
    await click(c.querySelector('[data-account-id="night"]'));
    expect(c.querySelectorAll('[data-testid="account-detail"]').length).toBe(1);
    expect(c.querySelector('[data-testid="account-detail"]')!.textContent).toContain("On hold until");
    await view.unmount();
  });

  it("offers the fix on a row that cannot be read, and the switch stays apart from opening", async () => {
    const { calls, actions } = spyActions();
    const view = await mount(<Harness width={1000} actions={actions} />);
    const c = view.container;
    const signIn = [...c.querySelectorAll('[data-account-id="oldpro"] button')].find((b) => b.textContent?.includes("Sign in again"));
    await click(signIn ?? null);
    await click(c.querySelector('[data-account-id="spare"] [data-testid="account-switch"]'));
    expect(calls).toEqual(["signIn:oldpro", "toggle:spare"]);
    expect(c.querySelector('[data-testid="account-detail"]')).toBeNull();
    await view.unmount();
  });

  it("at a 1024 px window the chats move beside the name and Fable into the opened row", async () => {
    const view = await mount(<Harness width={800} actions={spyActions().actions} />);
    const c = view.container;
    expect(c.querySelector('[data-testid="accounts-table"]')!.getAttribute("data-tier")).toBe("mid");
    expect(c.textContent).not.toContain("Fable weekly");
    // The chip moves out of its column into the account cell's second line, so the name keeps its own line.
    expect(c.querySelector('[data-account-id="work"] [data-testid="account-name"]')!.parentElement!.querySelector('[data-testid="account-chats-chip"]')).toBeNull();
    expect(c.querySelector('[data-account-id="work"] [data-testid="account-chats-chip"]')).not.toBeNull();
    await view.unmount();
  });
});

describe("detail body on its own", () => {
  it("draws a Codex account without the buttons Codex has no route for", async () => {
    const [row] = codexRows([{ id: "x", label: "Biz", type: "chatgpt", status: "active" }], {
      x: { sevenDay: 0.38, weekly: { utilization: 0.38, resetsAt: "2026-12-28T01:00:00Z", resetsInMinutes: null, resetsInHours: null, windowHours: 168 } },
    }, null, NOW);
    const view = await mount(<AccountDetailBody row={row} actions={spyActions().actions} />);
    const text = view.container.textContent ?? "";
    expect(text).toContain("Weekly");
    expect(text).toContain("Remove");
    for (const absent of ["Rename", "Move up", "Test token", "Profile"]) expect(text).not.toContain(absent);
    await view.unmount();
  });
});

describe("summary cells", () => {
  it("say what the design says", () => {
    const cells = summaryCells(summarizeAccounts(rows, NOW));
    expect(cells.map((c) => c.value).slice(0, 1)).toEqual(["3 of 7"]);
    expect(cells[2].value).toBe("4 on 3 accounts");
    expect(cells[3].value).toBe("2");
    expect(cells[3].sub).toBe("Old Pro sign-in · Team B usage");
  });
});
