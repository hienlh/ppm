/**
 * Settings → Accounts on a phone (two-line rows, details in a bottom sheet) and the accounts line on
 * the AI Provider page, which says what the Accounts page's summary says.
 */
import { afterAll, describe, expect, it, setSystemTime } from "bun:test";
import { useState } from "react";
import { installDom, mount, click, uninstallDom } from "./helpers/react-dom";
import { CLAUDE_ACCOUNTS, CLAUDE_USAGE, NOW, ZONE } from "./accounts-view-fixtures";

installDom();
// The components read the clock themselves: hold it at the fixtures' "now".
setSystemTime(new Date(NOW));
const { claudeRows } = await import("../../src/web/lib/accounts-view/claude-account-rows");
const { AccountsTable } = await import("../../src/web/components/settings/accounts/accounts-table");
const { accountsStatusText } = await import("../../src/web/components/settings/accounts/accounts-status-callout");
const { formatResetDateTime } = await import("../../src/web/lib/accounts-view/reset-date-time");
type Actions = import("../../src/web/components/settings/accounts/account-row-actions").AccountRowActions;

afterAll(() => { setSystemTime(); uninstallDom(); });

const rows = claudeRows(CLAUDE_ACCOUNTS, CLAUDE_USAGE, "work", NOW);
const actions: Actions = { toggle: () => {}, remove: () => {}, move: () => {} };

function Phone() {
  const [openId, setOpenId] = useState<string | null>(null);
  return <AccountsTable provider="claude" rows={rows} openId={openId} onOpenChange={setOpenId} actions={actions} chatsOf={() => []} widthOverride={360} />;
}

describe("phone", () => {
  it("draws two-line rows and opens the same details in a bottom sheet", async () => {
    const view = await mount(<Phone />);
    const c = view.container;
    expect(c.querySelector('[data-testid="accounts-table"]')!.getAttribute("data-tier")).toBe("phone");
    expect(c.querySelectorAll('[data-testid="account-phone-row"]').length).toBe(7);
    expect(c.querySelector('[data-testid="account-row"]')).toBeNull();
    expect(c.querySelector('[data-account-id="oldpro"]')!.textContent).toContain("tap to sign in");
    // The row's own full-width button opens it; the chats chip above it is a separate button.
    await click(c.querySelector('[data-testid="account-phone-row"][data-account-id="night"] [data-testid="account-open"]'));
    const sheet = document.querySelector('[data-testid="account-sheet"]')!;
    expect(sheet).not.toBeNull();
    expect(sheet.querySelector('[data-testid="account-detail"]')!.getAttribute("data-account-id")).toBe("night");
    expect(sheet.textContent).toContain("On hold until");
    await view.unmount();
  });
});

describe("AI Provider accounts line", () => {
  it("says what the summary says", () => {
    const t = accountsStatusText("claude", rows, NOW);
    expect(t.lead).toBe("Claude accounts: 3 of 7 usable.");
    expect(t.rest).toContain("2 need you");
    expect(formatResetDateTime(rows.find((r) => r.id === "studio")!.windows[0].resetsAt, ZONE)).toBe("Sat 26 Dec 00:15");
  });

  it("an empty provider says so, Codex with its fallback", () => {
    expect(accountsStatusText("codex", [], NOW)).toEqual({ lead: "No Codex accounts.", rest: "Chats use the default ~/.codex sign-in." });
  });
});
