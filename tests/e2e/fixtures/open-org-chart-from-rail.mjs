// Opens the Agent team (org chart) window from the desktop rail, on either rail:
// - the Classic rail draws it as a footer button `[data-rail-util="org-chart"]`;
// - the pinned rail names its items by rail id: `w:team` when the user pinned it (a footer button,
//   `[data-rail-util="w:team"]`), otherwise it sits in "⋯ More" as `[data-more-item="w:team"]`. A pinned
//   item that does not fit a short window also moves into More.
// Team appears only once the org feed says the feature is on, after the rail itself is drawn. So the
// helper keeps looking in both places until the deadline: a More menu opened before a pinned Team was
// drawn holds no Team item, and is closed again (Escape) before the rail button is clicked.
const TEAM_DIRECT = [
  '[data-rail-util="org-chart"]:visible',
  '[data-rail-util="w:team"]:visible',
  '[data-rail-item="w:team"]:visible',
].join(', ');
const MORE_BUTTON = '[data-rail-item="more"]:visible';
const MORE_MENU = '[data-rail-more-menu]:visible';
const MORE_TEAM = '[data-more-item="w:team"]:visible';

export async function openOrgChartFromRail(page, { timeout = 30000 } = {}) {
  const deadline = Date.now() + timeout;
  await page.locator(`${TEAM_DIRECT}, ${MORE_BUTTON}`).first().waitFor({ timeout });
  while (Date.now() < deadline) {
    const menuOpen = (await page.locator(MORE_MENU).count()) > 0;
    if (menuOpen && await page.locator(MORE_TEAM).count()) return page.locator(MORE_TEAM).first().click();
    if (await page.locator(TEAM_DIRECT).count()) {
      if (menuOpen) await page.keyboard.press('Escape');
      return page.locator(TEAM_DIRECT).first().click();
    }
    if (!menuOpen && await page.locator(MORE_BUTTON).count()) await page.locator(MORE_BUTTON).click();
    else if (menuOpen) await page.keyboard.press('Escape'); // reopened on the next pass with what the rail holds then
    await page.waitForTimeout(250);
  }
  throw new Error('Agent team is neither on the rail nor in "⋯ More" (is the agent org feature on?)');
}
