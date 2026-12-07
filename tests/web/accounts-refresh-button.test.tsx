/**
 * Settings → Accounts' refresh button: it asks the server to read Anthropic again (`?refresh=1`), and its icon
 * spins for as long as that takes and at least a moment, with the button disabled meanwhile. Before, it re-read
 * the stored numbers in a few milliseconds and the spin was never seen.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";

installDom();
const { act } = await import("react");
const { useAccountsData } = await import("../../src/web/components/settings/accounts/use-accounts-data");
const { AccountsPaneHeader, MIN_REFRESH_SPIN_MS } = await import("../../src/web/components/settings/accounts/accounts-pane-header");

afterAll(uninstallDom);

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((r) => { resolve = r; });
  return { promise, resolve };
}
const envelope = (data: unknown) =>
  new Response(JSON.stringify({ ok: true, data }), { headers: { "Content-Type": "application/json" } });
const settle = (ms = 20) => act(async () => { await new Promise((r) => setTimeout(r, ms)); });

const USAGE = [{ accountId: "acc-1", accountLabel: "Jim", accountStatus: "active", isOAuth: true, usage: {} }];
const ACCOUNTS = [{ id: "acc-1", label: "Jim", status: "active" }];

describe("useAccountsData refresh", () => {
  it("asks for ?refresh=1 only when refreshing, and stays refreshing until the numbers land", async () => {
    const asked: string[] = [];
    let held: ReturnType<typeof deferred<Response>> | null = null;
    installGlobal("fetch", (input: RequestInfo | URL) => {
      const url = new URL(String(input), "http://localhost");
      if (url.pathname === "/api/accounts/usage") {
        asked.push(url.search);
        if (url.search === "?refresh=1") { held = deferred<Response>(); return held.promise; }
        return Promise.resolve(envelope(USAGE));
      }
      if (url.pathname === "/api/accounts") return Promise.resolve(envelope(ACCOUNTS));
      if (url.pathname === "/api/accounts/active") return Promise.resolve(envelope(ACCOUNTS[0]));
      return Promise.resolve(new Response("not found", { status: 404 }));
    });
    let reload!: (opts?: { refresh?: boolean }) => Promise<void>;
    function Probe() {
      const data = useAccountsData();
      reload = data.reload;
      return <p>{`refreshing=${data.refreshing}`}</p>;
    }
    const view = await mount(<Probe />);
    try {
      await settle();
      expect(asked).toEqual([""]);
      expect(view.container.textContent).toBe("refreshing=false");

      await act(async () => { void reload({ refresh: true }); });
      await settle();
      expect(asked).toEqual(["", "?refresh=1"]);
      expect(view.container.textContent).toBe("refreshing=true");

      await act(async () => { held!.resolve(envelope(USAGE)); });
      await settle();
      expect(view.container.textContent).toBe("refreshing=false");
    } finally {
      await view.unmount();
    }
  });
});

describe("AccountsPaneHeader", () => {
  it("spins and is disabled from the click until the refresh ends, and for at least the minimum", async () => {
    let clicks = 0;
    const view = await mount(
      <AccountsPaneHeader description="d" onRefresh={() => { clicks++; }} refreshing={false} actions={null} />,
    );
    try {
      const button = view.container.querySelector('button[aria-label="Refresh accounts"]') as HTMLButtonElement;
      // The icon component wraps a spinning glyph in a span carrying the class.
      const spinning = () => button.querySelector(".animate-spin") !== null;
      expect(spinning()).toBe(false);
      await act(async () => { button.click(); });
      expect(clicks).toBe(1);
      expect(spinning()).toBe(true);
      expect(button.disabled).toBe(true);
      await settle(MIN_REFRESH_SPIN_MS + 100);
      expect(spinning()).toBe(false);
      expect(button.disabled).toBe(false);
    } finally {
      await view.unmount();
    }
  });
});
