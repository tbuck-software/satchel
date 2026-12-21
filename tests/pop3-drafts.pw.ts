import { expect, test } from './mock-contract.fixture';
import type { Page } from '@playwright/test';

/* POP3 keeps drafts on this device only, so its Drafts are the Drafts view, not a mailbox. */
const LOCAL = 'Allotment rota for May';
const WORK = 'Wochenrückblick KW 31';

function sidebar(page: Page) {
  const accounts = page.getByRole('navigation', { name: 'Accounts', exact: true });
  return {
    drafts: page.locator('aside').getByRole('button', { name: 'Drafts', exact: true }),
    inbox: page.locator('aside').getByRole('button', { name: /^Inbox/ }).first(),
    account: (name: RegExp) => accounts.getByRole('button', { name }).click(),
    list: page.locator('.drafts'),
  };
}

test('the sidebar Drafts row lists only the drafts of a POP3 account', async ({ page }) => {
  await page.goto('/?mockPop3');
  const { drafts, account, list } = sidebar(page);
  await account(/^Old mail/);
  await drafts.click();
  await expect(page).toHaveURL(/\/drafts/);
  await expect(list).toContainText(LOCAL);
  await expect(list).not.toContainText(WORK);
  await expect(drafts).toHaveClass(/nav-item--active/);
});

test('an account pick leaves Drafts for that account\'s Inbox', async ({ page }) => {
  await page.goto('/?mockPop3');
  const { drafts, inbox, account, list } = sidebar(page);
  await account(/^Old mail/);
  await drafts.click();
  await expect(list).toContainText(LOCAL);

  await account(/^Work/);
  await expect(page).toHaveURL(/\/inbox/);
  await expect(inbox).toHaveClass(/nav-item--active/);
  await expect(drafts).not.toHaveClass(/nav-item--active/);

  await account(/^Old mail/);
  await expect(page).toHaveURL(/\/inbox/);
  await expect(inbox).toHaveClass(/nav-item--active/);

  // The mixed aggregate shows the local drafts next to the server's, unasked.
  await account(/^All accounts/);
  await expect(page).toHaveURL(/\/inbox/);
  await drafts.click();
  await expect(page).toHaveURL(/\/drafts/);
  await expect(list).toContainText(LOCAL);
  await expect(list).toContainText(WORK);
});

test('the folder browser opens the Drafts view for the Drafts folder of a POP3 account', async ({ page }) => {
  await page.goto('/?mockPop3');
  await page.locator('aside [data-folders-trigger]').click();
  const folders = page.locator('.account-block', { hasText: 'tom@pop.example' });
  await folders.getByRole('button', { name: 'Drafts' }).first().click();
  await expect(page).toHaveURL(/\/drafts/);
  await expect(page.locator('.drafts')).toContainText(LOCAL);
});

test.describe('on a phone', () => {
  test.use({ viewport: { width: 390, height: 844 }, userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 Mobile/15E148' });

  test('an account tap keeps the mailbox switcher open on that account\'s Inbox', async ({ page }) => {
    await page.goto('/?mockPop3');
    const open = () => page.locator('.list-pane').getByRole('button', { name: /switch mailbox/i }).click();
    const switcher = page.getByRole('dialog', { name: 'Mailboxes', exact: true });
    const account = (name: RegExp) => switcher.getByRole('navigation', { name: 'Accounts', exact: true })
      .getByRole('button', { name }).click();
    await open();
    await account(/^Work/);
    await switcher.getByRole('button', { name: 'Drafts', exact: true }).click();
    await expect(switcher).toHaveCount(0);

    await open();
    await account(/^Old mail/);
    await expect(page).toHaveURL(/\/inbox/);
    await expect(switcher).toBeVisible();
    await switcher.getByRole('button', { name: 'Drafts', exact: true }).click();
    await expect(page).toHaveURL(/\/drafts/);
    await expect(page.locator('.drafts')).toContainText(LOCAL);
  });
});
