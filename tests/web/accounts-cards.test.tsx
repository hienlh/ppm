/**
 * Settings → Accounts as cards, the other face of the table: the same rows and handlers for all three
 * providers, nothing said twice, and the synced `accountsView` choice (the table unless asked).
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, setSystemTime } from "bun:test";
import { act } from "react";
import { installDom, installGlobal, mount, click, uninstallDom, type Mounted } from "./helpers/react-dom";
import { CLAUDE_ACCOUNTS, CLAUDE_USAGE, NOW, info, local, usage, bucket } from "./accounts-view-fixtures";

installDom();
const puts: Record<string, unknown>[] = [];
let serverPrefs: Record<string, unknown> = {};
installGlobal("fetch", (input: RequestInfo | URL, init?: RequestInit) => {
  const prefs = String(input).includes("/api/settings/ui-prefs");
  if (prefs && init?.method === "PUT") puts.push(JSON.parse(String(init.body)));
  return Promise.resolve(Response.json({ ok: true, data: prefs ? serverPrefs : {} }));
});
setSystemTime(new Date(NOW));
const { claudeRows } = await import("../../src/web/lib/accounts-view/claude-account-rows");
const { codexRows } = await import("../../src/web/lib/accounts-view/codex-account-rows");
const { antigravityRows } = await import("../../src/web/lib/accounts-view/antigravity-account-rows");
const { AccountsCards } = await import("../../src/web/components/settings/accounts/accounts-cards");
const { AccountsList, AccountsViewToggle } = await import("../../src/web/components/settings/accounts/accounts-list");
const { ClaudeAccountExtras, CodexAccountExtras } = await import("../../src/web/components/settings/accounts/account-provider-extras");
const { AccountUsageCapsRow, CapReachedChip } = await import("../../src/web/components/settings/accounts/account-usage-caps");
const { useSettingsStore } = await import("../../src/web/stores/settings-store");
type Actions = import("../../src/web/components/settings/accounts/account-row-actions").AccountRowActions;
type Row = import("../../src/web/lib/accounts-view/account-row-model").AccountRow;
type Provider = import("../../src/web/lib/accounts-view/account-row-model").AccountProvider;

let view: Mounted | null = null;
beforeEach(() => { puts.length = 0; serverPrefs = {}; useSettingsStore.setState({ accountsView: "table" }); });
afterEach(async () => { await view?.unmount(); view = null; });
afterAll(() => { setSystemTime(); uninstallDom(); });

const noChats = () => [];
const quiet: Actions = { toggle() {}, remove() {} };
const cards = async (provider: Provider, rows: Row[], actions: Actions = quiet, more: { openId?: string; onOpenChange?: (id: string | null) => void } = {}) => {
  view = await mount(<AccountsCards provider={provider} rows={rows} openId={more.openId ?? null} onOpenChange={more.onOpenChange ?? (() => {})} actions={actions} chatsOf={noChats} />);
  return view.container;
};
const card = (id: string) => view!.container.querySelector<HTMLElement>(`[data-account-id="${id}"]`)!;
const button = (id: string, name: string) => [...card(id).querySelectorAll<HTMLElement>("button")]
  .find((b) => b.getAttribute("aria-label") === name || b.textContent?.trim() === name) ?? null;
const times = (text: string, part: string) => text.split(part).length - 1;

function spy() {
  const calls: string[] = [];
  const rec = (name: string) => (row: Row) => { calls.push(`${name}:${row.id}`); };
  const actions: Actions = {
    toggle: rec("toggle"), remove: rec("remove"), rename: rec("rename"), export: rec("export"), profile: rec("profile"),
    signIn: rec("signIn"), refreshUsage: rec("refresh"), setPriority: rec("priority"),
    renderResets: (r) => <i>resets of {r.id}</i>, renderDailyGuard: (r) => <i>guard of {r.id}</i>,
    renderCaps: (r) => <i>caps of {r.id}</i>, renderRowChips: (r) => <i>chip of {r.id}</i>, renderExtra: (r) => <i>extra of {r.id}</i>,
  };
  return { calls, actions };
}

describe("Claude cards", () => {
  const rows = claudeRows(CLAUDE_ACCOUNTS.map((a) => (a.id === "work" ? { ...a, profileData: {} as never } : a)), CLAUDE_USAGE, "work", NOW);

  it("draws one card per account with every window the table reads", async () => {
    const c = await cards("claude", rows);
    expect(c.querySelectorAll("[data-account-id]").length).toBe(7);
    expect(card("work").querySelectorAll('[data-testid="account-usage-bar"]').length).toBe(3);
    expect(card("work").textContent).toContain("Fable weekly");
    expect(card("work").textContent).toContain("Active");
    expect(card("studio").querySelector('[data-state="near"]')).not.toBeNull();
    expect(card("lab").querySelector('[data-testid="account-sign-in-ends"]')!.className).toContain("text-warning");
    expect(card("teamb").textContent).toContain("Usage could not be read");
    expect(card("oldpro").querySelector('[data-testid="account-sign-in-ends"]')).toBeNull();
  });

  it("says once why an account is held, whether by its limit or by a cap", async () => {
    const message = "Weekly usage is over the cap of 50%";
    const capped = info("capped", { usageCaps: { weekly: 50 }, capState: { blocked: { window: "weekly", capPct: 50, usedPct: 60, resetsAt: local("2026-12-27 09:00"), message } } as never });
    const all = [...CLAUDE_ACCOUNTS, capped];
    const held = claudeRows(all, [...CLAUDE_USAGE, usage("capped", { weekly: bucket(60, "2026-12-27 09:00") })], null, NOW);
    const capsOf = (r: Row) => all.find((a) => a.id === r.id)!;
    await cards("claude", held, {
      ...quiet,
      renderCaps: (r) => <AccountUsageCapsRow caps={capsOf(r).usageCaps} state={capsOf(r).capState} windows={["weekly"]} onEdit={() => {}} />,
      renderRowChips: (r) => <CapReachedChip state={capsOf(r).capState} />,
    });
    expect(times(card("night").textContent!, "On hold until")).toBe(1);
    expect(card("night").textContent).toContain("weekly limit reached");
    expect(card("capped").querySelector('[data-testid="account-hold"]')).toBeNull();
    expect(card("capped").querySelectorAll('[data-testid="cap-held-back"]').length).toBe(1);
  });

  it("says once that usage reads are rate-limited", async () => {
    const slow = info("slow", { usageCooldownSeconds: 600, usageCooldownSource: "usage_endpoint" } as never);
    await cards("claude", claudeRows([slow], [usage("slow", { weekly: bucket(5, null) })], null, NOW), {
      ...quiet, renderExtra: () => <ClaudeAccountExtras entry={usage("slow", {})} info={slow} />,
    });
    expect(times(card("slow").textContent!, "Usage reads are rate-limited")).toBe(1);
  });

  it("every action reaches the handler the table uses, and every slot is drawn", async () => {
    const { calls, actions } = spy();
    await cards("claude", rows, actions);
    for (const name of ["Disable account", "Rename account", "Export this account", "View profile", "Refresh usage", "Set priority", "Remove account"]) {
      expect([name, !!button("work", name)]).toEqual([name, true]);
      await click(button("work", name)!);
    }
    await click(button("spare", "Enable account")!);
    await click(button("oldpro", "Sign in again") ?? [...card("oldpro").querySelectorAll<HTMLElement>("*")].filter((e) => e.textContent === "Sign in again").pop()!);
    expect(calls).toEqual(["toggle:work", "rename:work", "export:work", "profile:work", "refresh:work", "priority:work", "remove:work", "toggle:spare", "signIn:oldpro"]);
    for (const slot of ["resets", "guard", "caps", "chip", "extra"]) expect(card("work").textContent).toContain(`${slot} of work`);
  });

  it("offers no button for what an account cannot do", async () => {
    await cards("claude", rows, spy().actions);
    expect(button("studio", "View profile")).toBeNull();
    expect(button("oldpro", "Export this account")).toBeNull();
  });

  it("shows an account asked for by scrolling to its card, once per request", async () => {
    const asked: (string | null)[] = [];
    const scrolled: string[] = [];
    const proto = (window as unknown as { HTMLElement: { prototype: { scrollIntoView?: () => void } } }).HTMLElement.prototype;
    const real = proto.scrollIntoView;
    proto.scrollIntoView = function (this: HTMLElement) { scrolled.push(this.getAttribute("data-account-id")!); };
    try {
      await cards("claude", rows, quiet, { openId: "lab", onOpenChange: (id) => asked.push(id) });
      await act(async () => { await new Promise((r) => setTimeout(r, 150)); });
      expect(scrolled).toEqual(["lab"]);
      expect(asked).toEqual([null]);
    } finally {
      proto.scrollIntoView = real;
    }
  });
});

describe("Codex and Antigravity cards", () => {
  it("a Codex account: its plan, its windows, and a credit hold said once", async () => {
    const hold = { reason: "workspace credits", until: Math.floor(NOW / 1000) + 3600 };
    const accounts = [
      { id: "biz", label: "Biz", type: "chatgpt", status: "active", planType: "business", creditHold: hold },
      { id: "key", label: "Key", type: "apiKey", status: "active" },
    ] as never as Parameters<typeof codexRows>[0];
    const { actions } = spy();
    await cards("codex", codexRows(accounts, { biz: { weekly: bucket(40, "2026-12-30 16:00"), sevenDay: 0.4 } as never }, null, NOW), {
      ...actions, renderExtra: (r) => <CodexAccountExtras creditHold={r.id === "biz" ? (hold as never) : undefined} />,
    });
    expect(card("biz").querySelectorAll('[data-testid="account-usage-bar"]').length).toBe(1);
    expect(times(card("biz").textContent!, "workspace credits")).toBe(1);
    expect(card("biz").querySelector('[data-testid="account-hold"]')).toBeNull();
    expect(times(card("key").textContent!, "API key")).toBe(1);
    // Codex has neither a rename nor a priority.
    expect([button("biz", "Rename account"), button("biz", "Set priority")]).toEqual([null, null]);
  });

  it("an Antigravity account: a bar per model group, and no delete on the machine's own sign-in", async () => {
    const accounts = [
      { id: "default", label: "me", email: "me@example.com", status: "active" as const },
      { id: "g1", label: "Second", email: "two@example.com", planType: "Pro", status: "active" as const },
    ];
    const read = { lastFetchedAt: new Date(NOW).toISOString(), session: bucket(20, "2026-12-26 02:00", 5), weekly: bucket(30, "2026-12-30 16:00") };
    await cards("antigravity", antigravityRows(accounts, { default: read, g1: read }, null, NOW), spy().actions);
    expect(card("g1").textContent).toContain("Gemini · Weekly");
    expect(card("g1").textContent).toContain("Google · Pro");
    expect(card("g1").textContent).toContain("two@example.com");
    expect(button("default", "Remove account")).toBeNull();
    expect(button("g1", "Remove account")).not.toBeNull();
  });
});

describe("the choice between table and cards", () => {
  const list = () => (
    <>
      <AccountsViewToggle />
      <AccountsList provider="claude" rows={claudeRows(CLAUDE_ACCOUNTS, CLAUDE_USAGE, null, NOW)} openId={null} onOpenChange={() => {}} actions={quiet} chatsOf={noChats} />
    </>
  );
  const shown = () => ["accounts-table", "accounts-cards"].filter((id) => view!.container.querySelector(`[data-testid="${id}"]`));

  it("is the table until Cards is pressed, and the press is saved for every device", async () => {
    view = await mount(list());
    expect(shown()).toEqual(["accounts-table"]);
    await click(view.container.querySelector('[data-view="cards"]')!);
    expect(shown()).toEqual(["accounts-cards"]);
    await act(async () => { await new Promise((r) => setTimeout(r, 450)); }); // the push waits 400 ms
    expect(puts.some((p) => p.accountsView === "cards")).toBe(true);
  });

  it("follows the server's value and ignores one it does not know", async () => {
    serverPrefs = { accountsView: "cards" };
    await useSettingsStore.getState().fetchServerInfo();
    await new Promise((r) => setTimeout(r, 20));
    expect(useSettingsStore.getState().accountsView).toBe("cards");
    useSettingsStore.setState({ accountsView: "table" });
    serverPrefs = { accountsView: "tiles" };
    await useSettingsStore.getState().fetchServerInfo();
    await new Promise((r) => setTimeout(r, 20));
    expect(useSettingsStore.getState().accountsView).toBe("table");
  });
});
