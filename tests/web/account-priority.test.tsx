/**
 * Settings → Accounts priority: which Claude account chats try first. The server decides (`claude_accounts.rs`);
 * these check that the card says what the server stored, that the dialog sends one whole number in range and nothing
 * else, and that the card only offers the field where Settings asks for it.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { installDom, mount, uninstallDom } from "./helpers/react-dom";

installDom();
const { act } = await import("react");
const priority = await import("../../src/shared/account-priority");
const { AccountPriorityRow } = await import("../../src/web/components/settings/accounts/account-priority");
const { AccountPriorityDialog } = await import("../../src/web/components/settings/accounts/account-priority-dialog");
const { AccountCard } = await import("../../src/web/components/settings/accounts/account-card");

afterAll(uninstallDom);

const typeInto = async (input: HTMLInputElement, value: string) => {
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    setter.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
};

describe("priority helpers", () => {
  it("reads a priority as the router does: 0 unless a whole number, an out-of-range one as the nearest end", () => {
    expect(priority.priorityOf({ priority: 10 })).toBe(10);
    expect(priority.priorityOf({ priority: -5 })).toBe(-5);
    expect(priority.priorityOf({})).toBe(0);
    expect(priority.priorityOf(undefined)).toBe(0);
    expect(priority.priorityOf({ priority: 1.5 })).toBe(0);
    expect(priority.priorityOf({ priority: "10" })).toBe(0);
    expect(priority.priorityOf({ priority: 500 })).toBe(100);
    expect(priority.priorityOf({ priority: -500 })).toBe(-100);
  });

  it("accepts only whole numbers from -100 to 100", () => {
    for (const ok of ["0", "10", "-5", "100", "-100", " 7 "]) expect(priority.priorityInputError(ok)).toBe("");
    for (const bad of ["", "abc", "1.5", "101", "-101", "1e1"]) expect(priority.priorityInputError(bad)).not.toBe("");
  });

  it("says in words where an account stands", () => {
    expect(priority.prioritySummary(0)).toBe("Priority 0 (default order)");
    expect(priority.prioritySummary(10)).toBe("Priority 10 · used first");
    expect(priority.prioritySummary(-5)).toBe("Priority -5 · used last");
  });
});

describe("priority row", () => {
  it("shows the stored priority and opens the editor from its button", async () => {
    let opened = 0;
    const view = await mount(<AccountPriorityRow priority={10} onEdit={() => { opened++; }} />);
    expect(view.container.textContent).toContain("Priority 10 · used first");
    const button = view.container.querySelector("button")!;
    expect(button.textContent).toBe("Edit");
    await act(async () => button.click());
    expect(opened).toBe(1);
    await view.unmount();

    const unset = await mount(<AccountPriorityRow priority={0} onEdit={() => {}} />);
    expect(unset.container.querySelector("button")!.textContent).toBe("Set priority");
    await unset.unmount();
  });

  it("uses the 28px / 26px text button, never a 44px minimum", async () => {
    const view = await mount(<AccountPriorityRow priority={0} onEdit={() => {}} />);
    const cls = view.container.querySelector("button")!.className;
    expect(cls).toContain("h-7");
    expect(cls).toContain("max-md:h-[26px]");
    expect(cls).not.toContain("min-h-11");
    await view.unmount();
  });
});

describe("card", () => {
  const entry = { accountId: "a1", accountLabel: "Alden", accountStatus: "active", isOAuth: true, usage: {} } as never;

  it("offers the priority only where Settings passes the editor", async () => {
    const without = await mount(<AccountCard entry={entry} isActive={false} />);
    expect(without.container.textContent).not.toContain("Priority");
    await without.unmount();

    let opened = 0;
    const withIt = await mount(
      <AccountCard entry={entry} isActive={false} accountInfo={{ priority: 10 } as never} onEditPriority={() => { opened++; }} />,
    );
    expect(withIt.container.textContent).toContain("Priority 10 · used first");
    const edit = Array.from(withIt.container.querySelectorAll("button")).find((b) => b.textContent === "Edit")!;
    await act(async () => edit.click());
    expect(opened).toBe(1);
    await withIt.unmount();
  });
});

describe("priority dialog", () => {
  it("sends one whole number and keeps the server's refusal on screen", async () => {
    Object.defineProperty(window, "innerWidth", { value: 390, configurable: true });
    const sent: number[] = [];
    let refuse = true;
    const { unmount } = await mount(
      <AccountPriorityDialog
        accountName="Alden"
        current={0}
        onSave={async (n) => { if (refuse) { refuse = false; throw new Error("Account not found"); } sent.push(n); }}
        onCancel={() => {}}
      />,
    );
    const form = document.querySelector('[data-testid="account-priority-dialog"]') as HTMLFormElement;
    expect(form).not.toBeNull();
    const input = form.querySelector("input") as HTMLInputElement;
    const save = () => Array.from(form.querySelectorAll("button")).find((b) => b.textContent?.includes("Save"))!;

    expect(save().disabled).toBe(true); // unchanged
    await typeInto(input, "1.5");
    expect(save().disabled).toBe(true);
    expect(form.textContent).toContain("Enter a whole number from -100 to 100");
    await typeInto(input, "10");
    expect(save().disabled).toBe(false);

    await act(async () => { save().click(); });
    expect(form.textContent).toContain("Account not found");
    expect(sent).toEqual([]);
    await act(async () => { save().click(); });
    expect(sent).toEqual([10]);

    const classes = Array.from(form.querySelectorAll("button, input")).map((el) => el.className).join(" ");
    expect(classes).not.toContain("min-h-11");
    await unmount();
    Object.defineProperty(window, "innerWidth", { value: 1024, configurable: true });
  });

  /** The two shells differ in what wraps the form: the sheet is a `rounded-t-2xl` panel on the root, a Radix dialog has a role. */
  it("is a bottom sheet on a phone and a centred dialog on a desktop", async () => {
    // Radix's focus scope watches the DOM and the test DOM has no observer; a stand-in lives only inside this test, so
    // a test file that runs later in the same process never sees it.
    const g = globalThis as unknown as { MutationObserver?: unknown };
    const hadObserver = "MutationObserver" in g;
    const realObserver = g.MutationObserver;
    try {
      Object.defineProperty(window, "innerWidth", { value: 390, configurable: true });
      const phone = await mount(<AccountPriorityDialog accountName="Alden" current={0} onSave={async () => {}} onCancel={() => {}} />);
      const sheet = document.querySelector('[data-testid="account-priority-dialog"]')!.closest(".rounded-t-2xl");
      expect(sheet).not.toBeNull();
      expect(document.querySelector('[role="dialog"]')).toBeNull();
      await phone.unmount();

      Object.defineProperty(window, "innerWidth", { value: 1024, configurable: true });
      g.MutationObserver ??= class { observe() {} disconnect() {} takeRecords() { return []; } };
      const desktop = await mount(<AccountPriorityDialog accountName="Alden" current={0} onSave={async () => {}} onCancel={() => {}} />);
      const form = document.querySelector('[data-testid="account-priority-dialog"]')!;
      expect(form.closest('[role="dialog"]')).not.toBeNull();
      expect(form.closest(".rounded-t-2xl")).toBeNull();
      await desktop.unmount();
    } finally {
      if (hadObserver) g.MutationObserver = realObserver;
      else delete g.MutationObserver;
      Object.defineProperty(window, "innerWidth", { value: 1024, configurable: true });
    }
  });
});
