/**
 * The three providers' account cards are one component (ppm/233): the same parts in the same order, and a part with no
 * data is simply not drawn. The cards here are given what each section gives them: Claude the default rows, Codex its
 * own two-bar rows, Antigravity its group rows with a caps section of its own.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { readFileSync } from "node:fs";
import { installDom, mount, uninstallDom } from "./helpers/react-dom";

installDom();
const { AccountCard } = await import("../../src/web/components/settings/accounts/account-card");
const { CodexUsageRows } = await import("../../src/web/components/settings/accounts/codex-usage-rows");
const { AntigravityBucketRows } = await import("../../src/web/components/settings/accounts/antigravity-bucket-rows");

afterAll(uninstallDom);

const bucket = (utilization: number, windowHours: number) => ({ utilization, windowHours, resetsAt: new Date(Date.now() + 3 * 86_400_000).toISOString() });
const usage = { session: bucket(0.2, 5), weekly: bucket(0.4, 168) };
const entry = (over: Record<string, unknown> = {}) => ({ accountId: "a1", accountLabel: "Lan", accountStatus: "active", isOAuth: true, usage, ...over }) as never;
const guard = { enabled: true, day: 2, cap: 0.4, used: 0.4, blocked: false, message: "m" };
const noop = () => {};

/** What each section passes for the same account. */
const cards = {
  claude: () => <AccountCard entry={entry()} isActive={false} layout="wrap" onToggle={noop} onDelete={noop} dailyGuard={guard} onDailyGuardToggle={noop} onEditCaps={noop} />,
  codex: () => (
    <AccountCard
      entry={entry()}
      isActive={false}
      layout="wrap"
      onToggle={noop}
      onDelete={noop}
      bucketRows={<CodexUsageRows usage={{ fiveHour: 0.2, sevenDay: 0.4, session: usage.session as never, weekly: usage.weekly as never }} />}
      dailyGuard={guard}
      onDailyGuardToggle={noop} onEditCaps={noop}
    />
  ),
  antigravity: () => (
    <AccountCard
      entry={entry()}
      isActive={false}
      layout="wrap"
      onToggle={noop}
      onDelete={noop}
      typeLabel="Google"
      bucketRows={<AntigravityBucketRows usage={{ weekly: usage.weekly as never, session: usage.session as never }} />}
      dailyGuard={guard}
      onDailyGuardToggle={noop} onEditCaps={noop}
    />
  ),
};

/** The landmarks of a card in the order they appear in the document. */
function landmarks(root: HTMLElement): string[] {
  const text = root.textContent ?? "";
  const found: [number, string][] = [
    [text.indexOf("Lan"), "name"],
    [text.indexOf("Weekly"), "usage"],
    [text.indexOf("usage caps"), "caps"],
    [text.indexOf("Daily guard"), "guard"],
  ];
  const aria = [...root.querySelectorAll("[aria-label]")].map((e) => e.getAttribute("aria-label"));
  const order = found.filter(([i]) => i >= 0).sort((a, b) => a[0] - b[0]).map(([, n]) => n);
  return [...order, ...aria.filter((l) => l === "Disable account" || l === "Remove account")];
}

describe("one card for three providers", () => {
  it("draws the name, usage, caps and guard in the same order, with the same switch and delete", async () => {
    const shapes: Record<string, string[]> = {};
    for (const [name, make] of Object.entries(cards)) {
      const view = await mount(make());
      shapes[name] = landmarks(view.container);
      expect(view.container.querySelector('[data-testid="account-card"]')).not.toBeNull();
      await view.unmount();
    }
    expect(shapes.claude).toEqual(["name", "usage", "caps", "guard", "Disable account", "Remove account"]);
    expect(shapes.codex).toEqual(shapes.claude);
    expect(shapes.antigravity).toEqual(shapes.claude);
  });

  it("leaves out the guard when the account has no weekly window, and the usage rows with it", async () => {
    for (const make of Object.values(cards)) {
      const view = await mount(make());
      await view.unmount();
    }
    const view = await mount(<AccountCard entry={entry({ usage: { session: usage.session } })} isActive={false} layout="wrap" onToggle={noop} onDelete={noop} />);
    expect(view.container.textContent).not.toContain("Daily guard");
    expect(view.container.textContent).not.toContain("Weekly");
    await view.unmount();
  });

  it("keeps the Codex and Antigravity sections off the hand-built shell", () => {
    for (const file of ["codex-accounts-section.tsx", "antigravity-accounts-section.tsx"]) {
      const text = readFileSync(new URL("../../src/web/components/settings/accounts/" + file, import.meta.url), "utf8");
      expect(text).toContain("<AccountCard");
      expect(text).not.toContain("AccountCardShell");
    }
  });
});
