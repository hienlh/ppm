// Shared by the Settings → Accounts e2e scripts since accounts are table rows (ppm/502): what used to be one card is a
// row plus its opened details (a bottom sheet on a phone).

/** The account's row: a table row on a desktop, a two-line row on a phone. */
export function accountRow(page, id) {
  return page.locator(`[data-testid="account-row"][data-account-id="${id}"], [data-testid="account-phone-row"][data-account-id="${id}"]`).first();
}

/**
 * Opens the account and returns its details (`account-detail`): the row opened in place on a desktop, the bottom sheet
 * on a phone. Waits up to `timeout` for the row to appear first (the pane loads its accounts after mounting).
 */
export async function openAccount(page, id, timeout = 20_000) {
  const row = accountRow(page, id);
  await row.waitFor({ timeout });
  const detail = page.locator(`[data-testid="account-detail"][data-account-id="${id}"]`);
  if (await detail.count()) return detail;
  const phone = (await row.getAttribute("data-testid")) === "account-phone-row";
  if (phone) await row.click();
  else await row.locator('[data-testid="account-open"]').click();
  await detail.waitFor({ timeout: 10_000 });
  return detail;
}

/** Closes an opened phone sheet (desktop rows close by opening another). */
export async function closeSheet(page) {
  if (await page.getByTestId("account-sheet").count()) {
    await page.keyboard.press("Escape");
    await page.mouse.click(5, 5);
    await page.getByTestId("account-sheet").waitFor({ state: "detached", timeout: 5_000 }).catch(() => {});
  }
}
