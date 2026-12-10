import { expect, test } from './mock-contract.fixture';

/* Drafts, Outbox and Contacts answer j/k, Enter and Delete like the mail lists. */

test('Drafts: j and k move through the rows, Enter edits, Delete discards and can be undone', async ({ page }) => {
  await page.goto('/drafts');
  const rows = page.locator('[data-page-row]');
  await expect(rows.first()).toBeVisible();

  await page.keyboard.press('k');
  await expect(rows.first()).toBeFocused();
  await page.keyboard.press('j');
  await expect(page.locator('[data-page-row="dr-empty"]')).toBeFocused();
  await page.keyboard.press('j');
  await expect(rows.last()).toBeFocused();
  await page.keyboard.press('k');
  await expect(page.locator('[data-page-row="dr-empty"]')).toBeFocused();

  const offer = page.locator('[data-page-row="dr-offer"]');
  await offer.focus();
  await page.keyboard.press('Enter');
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  await expect(composer).toBeVisible();
  // The composer owns the keyboard: nothing in the list moves behind it.
  await composer.getByRole('button', { name: 'Close composer' }).click();
  await expect(composer).toHaveCount(0);

  await offer.focus();
  await page.keyboard.press('Delete');
  await expect(offer).toHaveCount(0);
  await page.getByRole('button', { name: /undo/i }).first().click();
  await expect(offer).toHaveCount(1);
});

test('Outbox: j and k move the selection, Delete cancels a queued item', async ({ page }) => {
  await page.goto('/outbox?mockOutbox=failed');
  const rows = page.locator('li[data-page-row]');
  await expect(rows.first()).toBeVisible();

  await page.keyboard.press('j');
  await expect(rows.nth(1)).toBeFocused();
  await expect(rows.nth(1)).toHaveAttribute('aria-current', 'true');

  const before = await rows.count();
  expect(before).toBeGreaterThan(1);
  const queued = page.locator('li[data-page-row]').filter({ hasText: 'Angebot Websiterelaunch' });
  await queued.focus();
  await page.keyboard.press('Delete');
  await expect(queued).toHaveCount(0);
  await expect(rows).toHaveCount(before - 1);

  // The row that took the focus is gone: another Delete has no row of its own to act on.
  await page.keyboard.press('Delete');
  // Dispatched, not typed: WebKit on macOS treats a real Backspace on a bare page as History Back.
  await page.evaluate(() => document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Backspace', bubbles: true, cancelable: true })));
  await page.waitForTimeout(400);
  await expect(rows).toHaveCount(before - 1);
});

test('Contacts: j and k move through the rows and Delete asks before removing a stored contact', async ({ page }) => {
  await page.goto('/contacts');
  await page.getByRole('button', { name: 'Add contact' }).click();
  await page.getByLabel('Email address').fill('keyboard@example.test');
  await page.getByLabel('Name (optional)').fill('Keyboard Person');
  await page.getByRole('button', { name: 'Save', exact: true }).click();

  const rows = page.locator('[data-page-row]');
  // Rows are keyed by card id; find the stored one by its address.
  const stored = rows.filter({ hasText: 'keyboard@example.test' });
  await expect(stored).toBeVisible();

  // Closing the dialog hands focus back to its trigger; start from a bare page.
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await page.keyboard.press('j');
  await expect(rows.first()).toBeFocused();
  await stored.focus();
  // Enter opens the person's profile on this page, not an inbox filtered to them.
  await page.keyboard.press('Enter');
  const profile = page.getByRole('dialog').filter({ hasText: 'keyboard@example.test' });
  await expect(profile.first()).toBeVisible();
  await expect(page).toHaveURL(/\/contacts/);
  // Focus moves into the profile, and comes back to the row when it closes.
  await expect(page.locator('.person-profile button').first()).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(profile).toHaveCount(0);
  await expect(stored).toBeFocused();

  await stored.focus();
  await page.keyboard.press('Delete');
  const confirm = page.getByRole('alertdialog').or(page.getByRole('dialog', { name: 'Delete this contact?' }));
  await expect(confirm.first()).toBeVisible();
  await confirm.first().getByRole('button', { name: 'Delete', exact: true }).click();
  await expect(stored).toHaveCount(0);
});
