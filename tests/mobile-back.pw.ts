import { expect, test, type Page } from './mock-contract.fixture';

/*
 * Android's Back and the iOS edge swipe are the browser's own history step,
 * so `goBack` on a phone-sized window is what the device does.
 */
test.use({ viewport: { width: 390, height: 844 } });

const SUBJECT = 'Staging login 500 after deployment';
const mailboxSheet = (page: Page) => page.getByRole('dialog', { name: 'Mailboxes', exact: true });

async function openMailboxSheet(page: Page) {
  await page.locator('.list-pane').getByRole('button', { name: /switch mailbox/i }).click();
  await expect(mailboxSheet(page)).toBeVisible();
}

test('Back closes the sheet, then the conversation, and never skips one', async ({ page }) => {
  await page.goto('/');
  // A sheet closed by hand before navigating once left Back out of step.
  await openMailboxSheet(page);
  await page.keyboard.press('Escape');
  await expect(mailboxSheet(page)).toHaveCount(0);

  await page.getByText(SUBJECT, { exact: true }).first().click();
  await expect(page).toHaveURL(/\/thread\/th-1/);
  await page.getByRole('button', { name: 'Show details for Sarah Kim' }).first().click();
  const details = page.getByRole('dialog', { name: 'Message details', exact: true });
  await expect(details).toBeVisible();

  await page.goBack();
  await expect(details).toHaveCount(0);
  await expect(page).toHaveURL(/\/thread\/th-1/);

  await page.goBack();
  await expect(page).toHaveURL(/\/inbox/);
});

test('Back leaves a mailbox, then stays in the app', async ({ page }) => {
  await page.goto('/');
  await openMailboxSheet(page);
  await mailboxSheet(page).getByRole('button', { name: /^Later/ }).click();
  await expect(mailboxSheet(page)).toHaveCount(0);
  await expect(page.locator('.list-pane')).toContainText('Later');

  await page.goBack();
  await expect(page.locator('.list-pane')).not.toContainText('Later');
  await expect(page).toHaveURL(/\/inbox/);
});

test('Forward after Back returns to the conversation', async ({ page }) => {
  await page.goto('/');
  await openMailboxSheet(page);
  await page.keyboard.press('Escape');
  await expect(mailboxSheet(page)).toHaveCount(0);
  await page.getByText(SUBJECT, { exact: true }).first().click();
  await expect(page).toHaveURL(/\/thread\/th-1/);

  await page.goBack();
  await expect(page).toHaveURL(/\/inbox/);
  await page.goForward();
  await expect(page).toHaveURL(/\/thread\/th-1/);
  // A bounce would come a moment later.
  await page.waitForTimeout(500);
  await expect(page).toHaveURL(/\/thread\/th-1/);
});

test('Back folds the list search away', async ({ page }) => {
  await page.goto('/');
  await page.locator('.list-pane').getByRole('button', { name: 'Search', exact: true }).click();
  const field = page.getByRole('searchbox', { name: 'Search this list' });
  await field.fill('Google');
  await expect(page.getByRole('region', { name: 'Search results' })).toBeVisible();

  await page.goBack();
  await expect(page.getByRole('region', { name: 'Search results' })).toHaveCount(0);
  await expect(field).not.toBeFocused();
  await expect(page).toHaveURL(/\/inbox/);
});
