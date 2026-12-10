import { expect, test } from './mock-contract.fixture';
import type { Page } from '@playwright/test';

/* POP3 keeps drafts on this device only, so its Drafts are the Drafts view, not a mailbox. */
const LOCAL = 'Allotment rota for May';
const WORK = 'Wochenrückblick KW 31';

function sidebar(page: Page) {
  const accounts = page.getByRole('navigation', { name: 'Accounts', exact: true });
  return {
    drafts: page.locator('aside').getByRole('button', { name: 'Drafts', exact: true }),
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

test('Drafts stay on screen when the account scope changes', async ({ page }) => {
  await page.goto('/?mockPop3');
  const { drafts, account, list } = sidebar(page);
  await account(/^Old mail/);
  await drafts.click();
  await expect(list).toContainText(LOCAL);

  await account(/^Work/);
  await expect(page).toHaveURL(/\/inbox/);
  await expect(drafts).toHaveClass(/nav-item--active/);

  await account(/^Old mail/);
  await expect(page).toHaveURL(/\/drafts/);
  await expect(list).toContainText(LOCAL);

  await account(/^Work/);
  await expect(page).toHaveURL(/\/inbox/);
  // The mixed aggregate shows the local drafts next to the server's, unasked.
  await account(/^All accounts/);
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
