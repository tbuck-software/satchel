import { expect, test } from './mock-contract.fixture';

test('nightly updates keep the same app and announce a download without moving the sidebar', async ({ page }) => {
  await page.goto('/settings?section=about');
  const toggle = page.getByRole('switch', { name: 'Nightly updates', exact: true });
  // The dev server serves the settings graph last; on a CI runner that takes more than 5 s.
  await expect(toggle).toBeVisible({ timeout: 30_000 });
  await expect(toggle).toBeEnabled();
  await expect(toggle).not.toBeChecked();
  await page.locator('.about-pane .toggle-switch').click();
  await expect(toggle).toBeChecked();
  const footer = page.locator('.sidebar-footer').first();
  const restingFooter = await footer.boundingBox();
  await expect(footer.getByRole('button', { name: 'Update available', exact: true })).toHaveCount(0);

  await page.evaluate(async () => {
    const modulePath = '/src/stores/appUpdate.ts';
    const { useAppUpdateStore } = await import(modulePath);
    const update = useAppUpdateStore();
    update.offerUpdate({ version: '0.1.10-nightly.42', download: async () => {}, restart: async () => {} });
    await update.downloadUpdate();
  });

  const toast = page.locator('.toast').filter({ hasText: 'Satchel 0.1.10-nightly.42 downloaded' });
  await expect(toast.getByRole('button', { name: 'Restart now', exact: true })).toBeVisible();
  expect(await footer.boundingBox()).toEqual(restingFooter);
  await toast.getByRole('button', { name: 'Dismiss message', exact: true }).click();
  await expect(toast).toHaveCount(0);
  await expect(page.locator('.about-pane').getByRole('button', { name: 'Restart to update', exact: true })).toBeVisible();
  // The sidebar offers it too, beside Settings, only now that there is one.
  await expect(footer.getByRole('button', { name: 'Restart to update', exact: true })).toBeVisible();
  expect(await footer.boundingBox()).toEqual(restingFooter);
});

test('sync activity keeps the sidebar geometry stable', async ({ page }) => {
  // An area without the agenda, which loads late and would grow the footer;
  // Settings, which had none either, is a dialog over the mail now.
  await page.goto('/calendar?mockOutbox=failed');
  const sidebar = page.locator('aside').first();
  const footer = sidebar.locator('.sidebar-footer');
  await expect(footer.getByRole('button', { name: 'Calendar', exact: true })).toHaveAttribute('aria-current', 'page');
  const button = sidebar.locator('.sidebar-header .sync-button');
  const fold = sidebar.locator('[data-sidebar-collapse]');
  await expect(button).toBeVisible();
  const restingButton = await button.boundingBox();
  const restingFold = await fold.boundingBox();
  const restingFooter = await footer.boundingBox();
  const restingContent = await sidebar.locator('.sidebar-scroll').boundingBox();

  for (const state of [
    { syncing: true, online: true },
    { syncing: false, online: true },
    { syncing: false, online: false },
    { syncing: false, online: true },
  ]) {
    await page.evaluate(async (nextState) => {
      const root = document.querySelector('#app') as Element & {
        __vue_app__: { config: { globalProperties: {
          $pinia: { _s: Map<string, { $patch: (state: typeof nextState) => void }> };
        } } };
      };
      root.__vue_app__.config.globalProperties.$pinia._s.get('connection')!.$patch(nextState);
      await new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve())));
    }, state);
    expect(await footer.boundingBox()).toEqual(restingFooter);
    expect(await sidebar.locator('.sidebar-scroll').boundingBox()).toEqual(restingContent);
    expect(await button.boundingBox()).toEqual(restingButton);
    expect(await fold.boundingBox()).toEqual(restingFold);
    await expect(button).toHaveAttribute('aria-busy', String(state.syncing));
    // An automatic run neither turns the icon nor tints the button.
    await expect(button.locator('svg')).not.toHaveClass(/sync-button__icon--spinning/);
    // Failures are standing, so it stays in their colour, never the accent.
    await expect(button).toHaveClass(/icon-button--warning/);
    // Existing failures stay reachable while a sync runs or the app is offline.
    await expect(button).toBeEnabled();
  }
  await button.click();
  const failures = page.getByRole('dialog', { name: 'Needs attention', exact: true });
  await expect(failures).toBeVisible();
  await failures.getByRole('button', { name: 'Sync email', exact: true }).click();
  await expect(page.getByRole('status')).toContainText(['Sync finished.']);
});

test('sync and fold sit clear of the traffic lights in the narrow native macOS header', async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('satchel.ui.sidebarWidth', '220'));
  await page.goto('/settings');
  const header = page.locator('.sidebar-header');
  const sync = header.locator('.sync-button');
  const fold = header.locator('[data-sidebar-collapse]');
  await expect(sync).toBeVisible();
  await page.evaluate(() => {
    document.documentElement.dataset.runtimePlatform = 'macos';
    document.documentElement.dataset.windowChrome = 'true';
  });
  // No branding is left in the row: only the two controls.
  await expect(header.locator('h1')).toHaveCount(0);
  const row = (await header.boundingBox())!;
  const syncBox = (await sync.boundingBox())!;
  const foldBox = (await fold.boundingBox())!;
  // The traffic lights end at about 70px; both controls stay right of them.
  expect(syncBox.x).toBeGreaterThanOrEqual(row.x + 80);
  expect(syncBox.x + syncBox.width).toBeLessThanOrEqual(foldBox.x);
  expect(foldBox.x + foldBox.width).toBeLessThanOrEqual(row.x + row.width);
  expect(await header.evaluate((element) => element.scrollWidth <= element.clientWidth)).toBe(true);
});

test('the sidebar folds away and comes back by button and by Ctrl+B, and stays as left', async ({ page }) => {
  await page.goto('/');
  const sidebar = page.locator('aside').first();
  const list = page.locator('.list-pane').first();
  await expect(sidebar).toBeVisible();
  await page.getByRole('button', { name: 'Hide sidebar' }).click();
  await expect(sidebar).toBeHidden();
  // The panes take the room, and the way back is in sight.
  expect((await list.boundingBox())!.x).toBeLessThan(20);
  const expand = page.getByRole('button', { name: 'Show sidebar' });
  await expect(expand).toBeVisible();
  await expect(page.locator('.window-drag-strip--folded .sync-button')).toBeVisible();

  await page.reload();
  await expect(page.getByRole('button', { name: 'Show sidebar' })).toBeVisible();
  await expect(sidebar).toBeHidden();
  await page.getByRole('button', { name: 'Show sidebar' }).click();
  await expect(sidebar).toBeVisible();
  await expect(page.getByRole('button', { name: 'Show sidebar' })).toHaveCount(0);

  await page.locator('body').press('Control+b');
  await expect(sidebar).toBeHidden();
  await page.locator('body').press('Control+b');
  await expect(sidebar).toBeVisible();
});

test('the phone list searches and filters above itself', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto('/');
  const filter = page.locator('.list-pane').getByRole('button', { name: 'Filter and view' });
  await filter.click();
  const menu = page.getByRole('menu', { name: 'Filter and view' });
  await menu.getByRole('menuitemcheckbox', { name: 'All accounts' }).click();
  await expect(page.locator('.list-pane')).toContainText('All accounts');

  // The field waits behind the title row's search button and takes the row.
  const field = page.getByRole('searchbox', { name: 'Search this list' });
  await page.locator('.list-pane').getByRole('button', { name: 'Search', exact: true }).click();
  await expect(field).toBeFocused();
  await field.fill('Google');
  const results = page.getByRole('region', { name: 'Search results' });
  await results.getByText('Google AI Studio quota warning').click();
  await expect(page).toHaveURL(/\/thread\//);
  await page.goBack();
  await expect(field).toHaveValue('Google');
  await expect(results.getByText('Google AI Studio quota warning')).toBeVisible();

});

test('the phone reaches its areas by tab bar and its lists by the mailbox sheet', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto('/');
  await expect(page.getByRole('button', { name: 'Menu', exact: true })).toHaveCount(0);

  const tabs = page.getByRole('navigation', { name: 'Areas', exact: true });
  await expect(tabs.getByRole('button', { name: 'Mail', exact: true })).toHaveAttribute('aria-current', 'page');
  for (const name of ['Mail', 'Calendar', 'Contacts', 'Settings']) {
    const box = await tabs.getByRole('button', { name, exact: true }).boundingBox();
    expect(box!.height).toBeGreaterThanOrEqual(44);
  }
  // The compose button stands above the bar, not on it.
  const fab = await page.locator('.fab').boundingBox();
  expect(fab!.y + fab!.height).toBeLessThanOrEqual((await tabs.boundingBox())!.y);

  await page.locator('.list-pane').getByRole('button', { name: /switch mailbox/i }).click();
  const sheet = page.getByRole('dialog', { name: 'Mailboxes', exact: true });
  await expect(sheet).toBeVisible();
  for (const name of ['Inbox', 'Later', 'Set aside', 'Outbox', 'Done']) {
    await expect(sheet.getByRole('button', { name: new RegExp(`^${name}`) }).first()).toBeVisible();
  }
  await sheet.getByRole('button', { name: /^Later/ }).click();
  await expect(sheet).toHaveCount(0);
  await expect(page.locator('.list-pane')).toContainText('Later');

  await tabs.getByRole('button', { name: 'Calendar', exact: true }).click();
  await expect(page).toHaveURL(/\/calendar/);
  await expect(tabs.getByRole('button', { name: 'Calendar', exact: true })).toHaveAttribute('aria-current', 'page');

  // A thread has its own bottom bar; the tabs step aside there.
  await page.goto('/thread/th-2');
  await expect(page.getByRole('button', { name: 'Back', exact: true })).toBeVisible();
  await expect(tabs).toHaveCount(0);
});

/**
 * Every control of a folder row stays inside that row. Rename and Delete once
 * wrapped onto an implicit second grid row and drew "…öschen" over the next
 * folder, at every width.
 */
async function expectFolderRowsContained(rows: import('@playwright/test').Locator) {
  await expect(rows.first()).toBeVisible();
  const boxes = await rows.evaluateAll((elements) => elements.map((row) => {
    const rect = row.getBoundingClientRect();
    const label = row.querySelector('.folder-btn')!.getBoundingClientRect();
    return {
      row: { left: rect.left, right: rect.right },
      label: { top: label.top, bottom: label.bottom },
      parts: Array.from(row.querySelectorAll('button')).map((button) => {
        const box = button.getBoundingClientRect();
        return {
          name: button.getAttribute('aria-label') ?? button.textContent?.trim() ?? '',
          middle: box.top + box.height / 2,
          left: box.left,
          right: box.right,
          clipped: button.scrollWidth > button.clientWidth + 1,
        };
      }),
    };
  }));
  expect(boxes.some((entry) => entry.parts.length >= 4), 'a row with rename and delete').toBe(true);
  for (const { row, label, parts } of boxes) {
    for (const part of parts) {
      // One line per folder: every control sits beside the label, not under it.
      expect(part.middle, part.name).toBeGreaterThan(label.top);
      expect(part.middle, part.name).toBeLessThan(label.bottom);
      expect(part.left, part.name).toBeGreaterThanOrEqual(row.left - 0.5);
      expect(part.right, part.name).toBeLessThanOrEqual(row.right + 0.5);
      expect(part.clipped, part.name).toBe(false);
    }
  }
}

test('the folder browser keeps every row action inside its row, on the desktop and the phone', async ({ page }) => {
  await page.setViewportSize({ width: 1100, height: 820 });
  await page.goto('/');
  await page.getByRole('button', { name: 'All folders', exact: true }).first().click();
  await expectFolderRowsContained(page.locator('.panel .tree-row'));

  await page.setViewportSize({ width: 393, height: 852 });
  await page.goto('/');
  await page.locator('.list-pane').getByRole('button', { name: /switch mailbox/i }).click();
  const sheet = page.getByRole('dialog', { name: 'Mailboxes', exact: true });
  await sheet.getByRole('button', { name: 'All folders', exact: true }).click();
  await expectFolderRowsContained(sheet.locator('.tree-row'));
});

test('saved wide panes switch to a reachable single-pane layout and back', async ({ page }) => {
  await page.addInitScript(() => {
    localStorage.setItem('satchel.ui.sidebarWidth', '420');
    localStorage.setItem('satchel.ui.threadListWidth', '760');
  });
  await page.setViewportSize({ width: 1100, height: 900 });
  await page.goto('/');
  const inbox = page.locator('.inbox-layout');
  await expect(inbox).toHaveClass(/inbox-layout--single/);
  expect(await inbox.evaluate((element) => element.scrollWidth <= element.clientWidth + 1)).toBe(true);
  await expect(page.locator('.detail-pane')).toHaveCount(0);

  await page.setViewportSize({ width: 1600, height: 900 });
  await expect(inbox).not.toHaveClass(/inbox-layout--single/);
  await expect(page.locator('.detail-pane')).toBeVisible();
  expect(await inbox.evaluate((element) => element.scrollWidth <= element.clientWidth + 1)).toBe(true);
});

for (const width of [390, 900]) {
  test(`search at ${width}px returns to the same results after opening a conversation`, async ({ page }) => {
    await page.setViewportSize({ width, height: 844 });
    await page.goto('/search?q=Google&global=1');
    await page.getByRole('heading', { name: 'Search', exact: true }).waitFor();
    const query = page.getByRole('searchbox');
    await expect(query).toHaveValue('Google');
    const hit = page.locator('.search-scroll .result-row').first();
    await expect(hit).toBeVisible();
    await hit.click();
    await expect(query).not.toBeVisible();
    await page.getByRole('button', { name: 'Back', exact: true }).click();
    await expect(query).toBeVisible();
    await expect(query).toHaveValue('Google');
    await expect(page).toHaveURL(/global=1/);
    await hit.click();
    await expect(query).not.toBeVisible();
    await page.goBack();
    await expect(query).toBeVisible();
    await expect(query).toHaveValue('Google');
  });
}
