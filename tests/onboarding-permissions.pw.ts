import { expect, test } from './mock-contract.fixture';
import type { Page } from './mock-contract.fixture';

const unimplemented: string[] = [];

test.beforeEach(async ({ page }) => {
  unimplemented.length = 0;
  page.on('console', (message) => {
    if (message.text().includes('mock backend: unimplemented command')) unimplemented.push(message.text());
  });
});
test.afterEach(() => expect(unimplemented).toEqual([]));

async function startGmailSetup(page: Page, query = '') {
  await page.goto(`/${query}`);
  await expect(page.getByText('Staging login 500 after deployment', { exact: true }).first()).toBeVisible();
  await page.evaluate(async () => {
    const path = '/src/stores/ui.ts';
    const { useUiStore } = await import(path);
    useUiStore().openAccountSetup();
  });
  const wizard = page.getByRole('dialog', { name: 'Add email account' });
  await wizard.getByLabel('Email address').fill('new.person@gmail.com');
  await wizard.getByRole('button', { name: 'Sign in securely' }).click();
  await expect(wizard.getByRole('heading', { name: 'Also connect' })).toBeVisible();
  return wizard;
}

test('onboarding offers the optional permissions after the mail sign-in', async ({ page }) => {
  const wizard = await startGmailSetup(page);
  const connect = wizard.getByRole('button', { name: 'Connect', exact: true });
  await expect(connect).toBeDisabled();

  await wizard.getByRole('checkbox', { name: /^Calendar/ }).check();
  await wizard.getByRole('checkbox', { name: /^Contacts/ }).check();
  await connect.click();

  await expect(wizard.getByText('new.person@gmail.com', { exact: true })).toBeVisible();
  // Server rules was left unticked, so no hint asks for it straight away.
  await expect(page.getByTestId('permission-hint')).toHaveCount(0);
});

test('a permission left out on the provider screen is reported', async ({ page }) => {
  const wizard = await startGmailSetup(page, '?mockDeclinePermission=rules');
  await wizard.getByRole('checkbox', { name: /^Calendar/ }).check();
  await wizard.getByRole('checkbox', { name: /^Server rules/ }).check();
  await wizard.getByRole('button', { name: 'Connect', exact: true }).click();

  await expect(wizard.getByRole('listitem').filter({ hasText: 'Server rules' })).toContainText('Not granted');
  await expect(wizard.getByRole('listitem').filter({ hasText: 'Calendar' }).last()).toContainText('Connected');
  await wizard.getByRole('button', { name: 'Continue' }).click();
  await expect(wizard.getByText('new.person@gmail.com', { exact: true })).toBeVisible();
});

test('skipping continues without a second consent', async ({ page }) => {
  const wizard = await startGmailSetup(page);
  await wizard.getByRole('button', { name: 'Skip' }).click();
  await expect(wizard.getByText('new.person@gmail.com', { exact: true })).toBeVisible();
  await expect(page.getByTestId('permission-hint')).toHaveCount(0);
});

test('an account signed in earlier sees a dismissible hint beside its mail', async ({ page }) => {
  await page.goto('/?mockGoogleCalendar');
  const hint = page.getByTestId('permission-hint');
  await expect(hint).toContainText('tom@gmail.example: Calendar editing, Contacts, Server rules');
  // Mail stays usable around it.
  await page.getByText('Staging login 500 after deployment', { exact: true }).first().click();
  await hint.getByRole('button', { name: 'Not now' }).click();
  await expect(hint).toHaveCount(0);
});
