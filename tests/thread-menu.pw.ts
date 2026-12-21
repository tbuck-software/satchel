import type { Locator } from '@playwright/test';
import { expect, test } from './mock-contract.fixture';

async function expectFits(menu: Locator) {
  const geometry = await menu.evaluate((element) => {
    const bounds = element.getBoundingClientRect();
    const rows = Array.from(element.querySelectorAll<HTMLElement>('[role^="menuitem"], [role="group"]'));
    return {
      scrollWidth: element.scrollWidth,
      clientWidth: element.clientWidth,
      overflowing: rows
        .filter((node) => node.getBoundingClientRect().right > bounds.right + 0.5)
        .map((node) => node.getAttribute('aria-label') ?? node.textContent?.trim()),
      truncated: Array.from(element.querySelectorAll<HTMLElement>('.menu-item__label'))
        .filter((label) => label.scrollWidth > label.clientWidth)
        .map((label) => label.textContent?.trim()),
    };
  });
  expect(geometry.overflowing).toEqual([]);
  expect(geometry.scrollWidth).toBeLessThanOrEqual(geometry.clientWidth);
  expect(geometry.truncated).toEqual([]);
}

// German labels are the longest; "E-Mails vom Absender aufräumen …" once
// widened the menu's grid track past the menu and made it scroll sideways.
// macOS shortcut glyphs (⇧E), because that is where the app ships.
test('the thread toolbar menu fits its German labels without scrolling sideways', async ({ page }) => {
  await page.addInitScript(() => {
    Object.defineProperty(Navigator.prototype, 'platform', { configurable: true, get: () => 'MacIntel' });
    localStorage.setItem('satchel.onboardingComplete', 'true');
    localStorage.setItem('satchel.locale', 'de');
  });
  await page.goto('/');
  const trigger = page.getByTitle('Weitere Aktionen');
  await expect(trigger).toBeVisible({ timeout: 20_000 });
  await trigger.click();

  const menu = page.getByRole('menu', { name: 'Weitere Aktionen' });
  await expect(menu).toBeVisible();
  await expectFits(menu);

  // Every flyout, with the rows that once overflowed: the sweep row with its ⇧E, the text size.
  for (const name of ['Kopieren', 'Drucken & exportieren', 'Absender', 'Mehr']) {
    await menu.getByRole('menuitem', { name, exact: true }).hover();
    const flyout = page.getByRole('menu', { name, exact: true });
    await expect(flyout).toBeVisible();
    if (name === 'Absender') {
      await expect(flyout.getByRole('menuitem', { name: /E-Mails vom Absender aufräumen/ })).toContainText('⇧');
    }
    if (name === 'Mehr') await expect(flyout.getByRole('group', { name: 'Textgröße' })).toBeVisible();
    await expectFits(flyout);
  }
});

for (const width of [1440, 320]) {
  test(`returns a done conversation to the inbox from its compact header at ${width}px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    await page.goto('/thread/th-done-1');
    const heading = page.getByRole('heading', { name: 'Signed contract is in the shared drive', exact: true });
    await expect(heading).toBeVisible();

    const header = page.locator('.thread-done');
    await expect(header.getByText('Done', { exact: true })).toHaveCount(1);
    await expect(page.locator('.thread-left-list-banner')).toHaveCount(0);
    const returnAction = header.getByRole('button', { name: 'Back to the inbox', exact: true });
    await expect(returnAction).toBeVisible();
    const box = await returnAction.boundingBox();
    expect(box).not.toBeNull();
    expect(box!.x).toBeGreaterThanOrEqual(0);
    expect(box!.x + box!.width).toBeLessThanOrEqual(width);
    if (width === 320) expect(box!.height).toBeGreaterThanOrEqual(44);

    await returnAction.focus();
    await expect(returnAction).toBeFocused();
    await returnAction.press('Enter');
    // Wait for the acknowledged action, not just the optimistic status change.
    await expect(page.getByRole('status').filter({ hasText: 'Email in the inbox' })).toBeVisible();
    await expect(header).toHaveCount(0);
    const workflowState = await page.evaluate(async () => {
      const modulePath = '/src/services/backend/threads.ts';
      const { backendGetThread } = await import(modulePath);
      return (await backendGetThread('th-done-1')).workflow_state;
    });
    expect(workflowState).toBe('inbox');
  });
}
