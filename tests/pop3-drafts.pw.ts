import { expect, test } from './mock-contract.fixture';

/* POP3 keeps drafts on this device only, so the sidebar row has to open the Drafts view. */
test('the sidebar Drafts row lists the drafts of a POP3 account', async ({ page }) => {
  await page.goto('/?mockPop3');
  const accounts = page.getByRole('navigation', { name: 'Accounts', exact: true });
  await accounts.getByRole('button', { name: /^Old mail/ }).click();
  const drafts = page.locator('aside').getByRole('button', { name: 'Drafts', exact: true });
  await drafts.click();
  await expect(page).toHaveURL(/\/drafts/);
  await expect(page.locator('.drafts')).toContainText('Allotment rota for May');
  await expect(drafts).toHaveClass(/nav-item--active/);
});
