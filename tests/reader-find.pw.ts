import { expect, test, type Page } from './mock-contract.fixture';

/*
 * Cmd/Ctrl+F in an open conversation searches it. The mail body lives in a
 * frame sandboxed without `allow-scripts`; the parent paints the matches, so
 * this has to hold in WebKit (the shipped engine) as well as Chromium.
 */
async function openQuotaThread(page: Page) {
  await page.goto('/');
  await page.getByText('Google AI Studio quota warning', { exact: true }).first().click();
  await expect(page.locator('h1', { hasText: 'Google AI Studio quota warning' })).toBeVisible({ timeout: 15_000 });
  await expect(page.frameLocator('iframe.satchel-email-document').getByText('Quota resets at midnight UTC')).toBeVisible();
}

const bar = (page: Page) => page.getByRole('search', { name: 'Find in this conversation' });
const palette = (page: Page) => page.getByRole('dialog', { name: 'Search and commands' });

test('Cmd/Ctrl+F finds in the open mail, marks the match inside the frame and steps through them', async ({ page }) => {
  await openQuotaThread(page);

  await page.keyboard.press('ControlOrMeta+F');
  await expect(bar(page)).toBeVisible();
  await expect(palette(page)).toHaveCount(0);
  await expect(bar(page).getByRole('searchbox')).toBeFocused();

  await page.keyboard.type('midnight');
  await expect(bar(page).getByRole('status')).toHaveText('1 of 1');

  const painted = await page.locator('iframe.satchel-email-document').first().evaluate((element) => {
    const frame = element as HTMLIFrameElement;
    const registry = (frame.contentWindow as unknown as { CSS?: { highlights?: Map<string, { size: number }> } }).CSS?.highlights;
    return registry
      ? { api: true, all: registry.get('satchel-find')?.size ?? 0, current: registry.get('satchel-find-current')?.size ?? 0 }
      : { api: false, selected: frame.contentDocument?.getSelection()?.toString() ?? '' };
  });
  if (painted.api) expect(painted).toEqual({ api: true, all: 1, current: 1 });
  else expect(painted).toEqual({ api: false, selected: 'midnight' });

  await page.keyboard.press('Enter');
  await expect(bar(page).getByRole('status')).toHaveText('1 of 1');
});

test('reports a miss and clears the marks when the bar closes', async ({ page }) => {
  await openQuotaThread(page);
  await page.keyboard.press('ControlOrMeta+F');
  await page.keyboard.type('no such words');
  await expect(bar(page).getByRole('status')).toHaveText('No matches');

  await page.keyboard.press('Control+A');
  await page.keyboard.type('quota');
  await expect(bar(page).getByRole('status')).toContainText(' of ');

  await page.keyboard.press('Escape');
  await expect(bar(page)).toHaveCount(0);
  const left = await page.locator('iframe.satchel-email-document').first().evaluate((element) => {
    const win = (element as HTMLIFrameElement).contentWindow as unknown as { CSS?: { highlights?: Map<string, unknown> } };
    return win.CSS?.highlights?.has('satchel-find') ?? false;
  });
  expect(left).toBe(false);
});

test('Cmd/Ctrl+K opens the palette with a conversation open, and Cmd/Ctrl+F does too without one', async ({ page }) => {
  await openQuotaThread(page);
  await page.keyboard.press('ControlOrMeta+K');
  await expect(palette(page)).toBeVisible();
  await expect(bar(page)).toHaveCount(0);
  await page.keyboard.press('Escape');

  await page.goto('/contacts');
  await expect(page.getByRole('searchbox', { name: 'Search contacts' })).toBeVisible();
  await page.keyboard.press('ControlOrMeta+F');
  await expect(palette(page)).toBeVisible();
});
