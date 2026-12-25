import assert from 'node:assert/strict';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { need, until } from './rules-matrix-runtime.mjs';
import { openOrgChartFromRail } from './open-org-chart-from-rail.mjs';

export async function launchBrowser(rig) {
  const { chromium } = await import(pathToFileURL(need('PPM_PLAYWRIGHT_MODULE')).href);
  const oldTemp = process.env.TEMP, oldTmp = process.env.TMP;
  process.env.TEMP = rig.env.TEMP;
  process.env.TMP = rig.env.TMP;
  try {
    return await chromium.launch({ headless: true, env: { ...process.env, HOME: rig.home, USERPROFILE: rig.home,
      APPDATA: rig.env.APPDATA, LOCALAPPDATA: rig.env.LOCALAPPDATA },
      ...(process.env.CHROME ? { executablePath: process.env.CHROME } : { channel: 'chrome' }) });
  } finally {
    if (oldTemp === undefined) delete process.env.TEMP; else process.env.TEMP = oldTemp;
    if (oldTmp === undefined) delete process.env.TMP; else process.env.TMP = oldTmp;
  }
}
export async function webDecide(rig, browser, item, surface, action) {
  const mobile = surface === 'phone-390';
  const context = await browser.newContext({ viewport: { width: mobile ? 390 : 1440, height: mobile ? 844 : 1000 }, isMobile: mobile, hasTouch: mobile, serviceWorkers: 'block' });
  await context.addInitScript(token => {
    localStorage.setItem('ppm-auth-token', token);
    localStorage.setItem('ppm-onboarding-v1', JSON.stringify({ version: 1, status: 'dismissed', completed: [], skipped: [] }));
  }, rig.token);
  const page = await context.newPage();
  page.setDefaultTimeout(10000);
  const errors = [];
  page.on('pageerror', e => errors.push(e.message));
  const label = `${item.kind}-${item.provider}-${item.migration}-${surface}-${action}`;
  try {
    let target;
    if (surface === 'settings') {
      await page.goto(rig.base + '/?openSettings=assistant');
      await page.getByTestId('assistant-settings-tab-managers').click();
      await page.getByRole('button', { name: 'Edit the matrix rules', exact: true }).click();
      if (item.scopeKind === 'global') {
        await page.getByTestId('manager-rules-view-layers').click();
        target = page.locator('[data-testid="org-rules-held"][data-layer="global"]:visible');
      } else target = page.locator('[data-rules-change]:visible');
    } else if (surface === 'rules') {
      if (item.scopeKind === 'project') {
        await page.goto(rig.base + '/?openSettings=assistant');
        await page.getByTestId('assistant-settings-tab-managers').click();
        await page.getByRole('button', { name: 'Edit the matrix rules', exact: true }).click();
        await page.getByTestId('manager-rules-view-layers').click();
      } else {
      await page.goto(rig.base + '/');
      await openOrgChartFromRail(page);
      const subject = page.locator(`[data-org-node="${item.subject}"]:visible`).first();
      // Expand the actual tree controls until the selected receiver is visible.
      for (let i = 0; i < 5 && !await subject.isVisible(); i++) {
        const toggles = page.locator('[data-org-toggle-row][aria-expanded="false"]:visible');
        if (await toggles.count()) await toggles.first().click();
        else await page.waitForTimeout(200);
      }
      await subject.click();
      await page.locator('[data-org-action="merged-rules"]:visible').click();
      }
      target = page.locator(`[data-testid="org-rules-held"][data-layer="${item.scopeKind}"]:visible`);
    } else {
      await page.goto(rig.base + '/waiting');
      if (mobile) await page.locator(`[data-waiting-item="${item.cardId}"]`).tap();
      target = page.locator('[data-assistant-card="rules_change"][data-card-status="open"]:visible').first();
    }
    await target.waitFor();
    assert.ok((await target.textContent()).includes('Matrix proposed rule'), 'visible proposed line');
    if (item.kind === 'assistant-global' && action === 'approve' && ['desktop-1440', 'phone-390'].includes(surface)) {
      await page.screenshot({ path: join(rig.out, label + '.png') });
    }
    const button = surface === 'rules' || (surface === 'settings' && item.scopeKind === 'global')
      ? target.getByTestId(action === 'approve' ? 'org-rules-approve' : 'org-rules-keep')
      : target.getByRole('button', { name: action === 'approve' ? 'Approve change' : 'Revert', exact: true });
    const responsePromise = page.waitForResponse(r => r.request().method() === 'POST' && r.url().includes('/decision'));
    if (mobile) await button.tap(); else await button.click();
    const response = await responsePromise;
    const body = await response.json();
    assert.ok(response.ok(), `decision HTTP ${response.status()}: ${body.error ?? JSON.stringify(body)}`);
    await until('card closes', () => ['answered', 'resolved'].includes(item.status()));
    if (surface === 'settings' || surface === 'rules') await target.waitFor({ state: 'hidden' });
    else await until('open card leaves browser', async () => !await target.isVisible());
    assert.equal(await page.locator('[data-sonner-toast][data-type="error"]:visible, [role="alert"]:visible').count(), 0, 'no error toast or alert');
    assert.deepEqual(errors, [], 'no browser errors');
  } catch (error) {
    await page.screenshot({ path: join(rig.out, label + '.png') }).catch(() => {});
    throw error;
  } finally { await context.close(); }
}
