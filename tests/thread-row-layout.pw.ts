import { expect, test } from './mock-contract.fixture';

test('keeps inbox columns aligned after resizing and hovering a row', async ({ page }) => {
  await page.goto('/');
  const rows = page.locator('.thread-row');
  await expect(rows.nth(1)).toBeVisible();

  const divider = page.getByRole('separator', { name: 'Adjust the message list width' });
  await expect(divider).toBeVisible();
  const first = rows.first();
  const second = rows.nth(1);
  const alignment = () => rows.evaluateAll((elements) => elements.slice(0, 2).map((row) => {
    const start = row.getBoundingClientRect().left;
    return [
      row.querySelector('.thread-row__avatar')!.getBoundingClientRect().left - start,
      row.querySelector('.thread-row-header')!.getBoundingClientRect().left - start,
    ];
  }));
  const surface = second.locator('[data-swipe-surface]');
  const actions = second.locator('.list-row-meta__actions');

  // Cross the compact-row container query in both directions. The desktop
  // WebKit can leave the old paint on an idle composited row until hover.
  await divider.press('Home');
  await expect(surface).toHaveCSS('padding-left', '9px');
  await expect.poll(alignment).toEqual([[9, 54], [9, 54]]);
  await divider.press('Shift+ArrowRight');
  await expect(surface).toHaveCSS('padding-left', '12px');
  await expect.poll(alignment).toEqual([[12, 60], [12, 60]]);

  await second.hover();
  await expect(actions).toHaveCSS('opacity', '1');
  expect(await alignment()).toEqual([[12, 60], [12, 60]]);
  await second.locator('.thread-row-header').click();
  await expect(second).toHaveAttribute('aria-selected', 'true');
  await divider.hover();
  await expect(actions).toHaveCSS('opacity', '0');
  expect(await alignment()).toEqual([[12, 60], [12, 60]]);

  // No layer is needed for either resting row, including the open one.
  for (const row of [first, second]) {
    const restingSurface = row.locator('[data-swipe-surface]');
    await expect(restingSurface).toHaveCSS('transform', 'none');
    await expect(restingSurface).toHaveCSS('will-change', 'auto');
  }

  await divider.press('Home');
  await expect.poll(alignment).toEqual([[9, 54], [9, 54]]);
});
