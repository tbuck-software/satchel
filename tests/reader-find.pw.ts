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

  await page.keyboard.press('ControlOrMeta+A');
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

test('Cmd/Ctrl+F after a click on plain mail text focuses the find field', async ({ page }) => {
  await openQuotaThread(page);
  await page.frameLocator('iframe.satchel-email-document').getByText('Quota resets at midnight UTC').click();
  await page.keyboard.press('ControlOrMeta+F');
  await expect(bar(page)).toBeVisible();
  await expect(bar(page).getByRole('searchbox')).toBeFocused();
  await expect(palette(page)).toHaveCount(0);

  // Escape closes the bar from a button in it too, and hands the keyboard back to the reader.
  await bar(page).getByRole('button', { name: 'Next match' }).focus();
  await page.keyboard.press('Escape');
  await expect(bar(page)).toHaveCount(0);
  await expect(page.locator('h1', { hasText: 'Google AI Studio quota warning' })).toBeVisible();
});

test('marks plain-text matches that sit screens apart and scrolls each into view', async ({ page }) => {
  await page.goto('/thread/th-3');
  await expect(page.locator('h1', { hasText: 'Team standup notes' })).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText('Agenda item 70', { exact: false })).toBeAttached();

  await page.keyboard.press('ControlOrMeta+F');
  await page.keyboard.type('cache invalidation');
  await expect(bar(page).getByRole('status')).toHaveText('1 of 2');

  // The marks need a rule in the app's own stylesheet, or plain text shows none.
  const styled = await page.evaluate(() => Array.from(document.styleSheets).some((sheet) => {
    try { return Array.from(sheet.cssRules).some((rule) => rule.cssText.includes('::highlight(satchel-find-current)')); } catch { return false; }
  }));
  expect(styled).toBe(true);

  const currentInView = () => page.evaluate(() => {
    const highlights = (CSS as unknown as { highlights?: Map<string, Set<Range>> }).highlights;
    const current = highlights?.get('satchel-find-current');
    const range = current ? Array.from(current)[0] : undefined;
    const scroller = document.querySelector('.thread-reading-content');
    if (!range || !scroller) return null;
    const box = range.getBoundingClientRect();
    const area = scroller.getBoundingClientRect();
    return { top: box.top >= area.top, bottom: box.bottom <= area.bottom, text: range.toString() };
  });
  await expect.poll(currentInView).toEqual({ top: true, bottom: true, text: 'cache invalidation' });

  await page.keyboard.press('Enter');
  await expect(bar(page).getByRole('status')).toHaveText('2 of 2');
  await expect.poll(currentInView).toEqual({ top: true, bottom: true, text: 'cache invalidation' });
});

test('finds text in a folded earlier message and unfolds it to show the match', async ({ page }) => {
  await page.goto('/thread/th-30');
  await expect(page.locator('h1', { hasText: 'Release notes for 4.2' })).toBeVisible({ timeout: 15_000 });
  const earlier = page.locator('[data-thread-message-id="m-th-30-sent"]');
  await expect(earlier).toHaveAttribute('aria-expanded', 'false');

  await page.keyboard.press('ControlOrMeta+F');
  await page.keyboard.type('add the migration');
  await expect(bar(page).getByRole('status')).toHaveText('1 of 1');
  await expect(earlier).toHaveAttribute('aria-expanded', 'true');
  await expect(earlier.getByText('add the migration notes')).toBeVisible();
});

/** What every mail frame and the app document hold as find marks (or, without the API, selected). */
async function markedTexts(page: Page): Promise<string[]> {
  return page.evaluate(() => {
    const read = (win: Window) => {
      const registry = (win as unknown as { CSS?: { highlights?: Map<string, Iterable<Range>> } }).CSS?.highlights;
      const all = registry?.get('satchel-find');
      if (all) return Array.from(all, (range) => range.toString());
      const selected = win.getSelection()?.toString() ?? '';
      return selected ? [selected] : [];
    };
    const frames = Array.from(document.querySelectorAll<HTMLIFrameElement>('iframe.satchel-email-document'))
      .flatMap((frame) => (frame.contentWindow ? read(frame.contentWindow) : []));
    return [...read(window), ...frames];
  });
}

test('finds text in expanded plain-text quoted history and marks it there', async ({ page }) => {
  await page.goto('/thread/th-3');
  await expect(page.getByText('Agenda item 70', { exact: false })).toBeAttached();
  const details = page.locator('details.quote-part');
  await expect(details).not.toHaveAttribute('open', '');

  await page.keyboard.press('ControlOrMeta+F');
  await page.keyboard.type('delivery reference 48271');
  await expect(bar(page).getByRole('status')).toHaveText('1 of 1');
  await expect(details).toHaveAttribute('open', '');
  await expect.poll(() => markedTexts(page)).toContain('delivery reference 48271');
});

test('finds text in expanded HTML quoted history inside its frame', async ({ page }) => {
  await openQuotaThread(page);
  const details = page.locator('details.quote-part');
  await expect(details).not.toHaveAttribute('open', '');

  await page.keyboard.press('ControlOrMeta+F');
  await page.keyboard.type('ticket reference 77310');
  await expect(bar(page).getByRole('status')).toHaveText('1 of 1');
  await expect(details).toHaveAttribute('open', '');
  await expect.poll(() => markedTexts(page)).toContain('ticket reference 77310');
});

test('finds an attachment by its name and by the text in it, and says which file', async ({ page }) => {
  await page.goto('/thread/th-1');
  await expect(page.locator('h1', { hasText: 'Staging login 500 after deployment' })).toBeVisible({ timeout: 15_000 });
  const where = bar(page).locator('[data-thread-find-where]');
  const card = page.locator('[data-reader-attachment-card="a-1"]');

  await page.keyboard.press('ControlOrMeta+F');
  await page.keyboard.type('invalid_grant');
  await expect(bar(page).getByRole('status')).toHaveText('1 of 1');
  await expect(where).toHaveText('In attachment error-log.txt');
  await expect(card).toHaveAttribute('data-find-current', '');
  await expect(card).toBeInViewport();

  await page.keyboard.press('ControlOrMeta+A');
  await page.keyboard.type('error-log');
  await expect(where).toHaveText('In attachment error-log.txt');
  await expect.poll(() => markedTexts(page)).toContain('error-log');

  await page.keyboard.press('Escape');
  await expect(card).not.toHaveAttribute('data-find-current', '');
});

test('finds a file in a message that has not been opened yet', async ({ page }) => {
  await page.goto('/thread/th-30');
  await expect(page.locator('h1', { hasText: 'Release notes for 4.2' })).toBeVisible({ timeout: 15_000 });
  const earlier = page.locator('[data-thread-message-id="m-th-30-sent"]');
  await expect(earlier).toHaveAttribute('aria-expanded', 'false');

  await page.keyboard.press('ControlOrMeta+F');
  await page.keyboard.type('upgrade-checklist');
  await expect(bar(page).locator('[data-thread-find-where]')).toHaveText('In attachment upgrade-checklist.txt');
  await expect(earlier).toHaveAttribute('aria-expanded', 'true');
  await expect(page.locator('[data-reader-attachment-card="a-30"]')).toHaveAttribute('data-find-current', '');
});

test('keeps the find buttons beside the field on a phone', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto('/thread/th-1');
  await expect(page.locator('h1', { hasText: 'Staging login 500 after deployment' })).toBeVisible({ timeout: 15_000 });
  await page.keyboard.press('ControlOrMeta+F');
  const field = await bar(page).getByRole('searchbox').boundingBox();
  const close = await bar(page).getByRole('button', { name: 'Close find' }).boundingBox();
  expect(close!.y).toBeLessThan(field!.y + field!.height);
});

test('reading a folded message for Find fetches no remote image', async ({ page }) => {
  const remote: string[] = [];
  page.on('request', (request) => {
    if (new URL(request.url()).hostname === 'tracker.example.test') remote.push(request.url());
  });
  await page.goto('/thread/th-31');
  await expect(page.locator('h1', { hasText: 'Floor plan for the new office' })).toBeVisible({ timeout: 15_000 });
  const earlier = page.locator('[data-thread-message-id="m-th-31-sent"]');
  await expect(earlier).toHaveAttribute('aria-expanded', 'false');

  await page.keyboard.press('ControlOrMeta+F');
  await page.keyboard.type('move to the window');
  await expect(bar(page).getByRole('status')).toHaveText('1 of 1');
  await expect(earlier).toHaveAttribute('aria-expanded', 'true');
  await page.waitForTimeout(500);
  expect(remote).toEqual([]);
});
