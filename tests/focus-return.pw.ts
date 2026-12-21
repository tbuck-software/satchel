import type { Locator } from '@playwright/test';
import { expect, test, type Page } from './mock-contract.fixture';

/*
 * Closing a dialog, menu or sheet that a pointer opened puts focus back on its trigger.
 * WebKit does not focus a clicked button, so this only means something in `webkit-mail`.
 */

const SUBJECT = 'Staging login 500 after deployment';
const row = (page: Page) => page.getByRole('option', { name: new RegExp(SUBJECT) }).first();
const menu = (page: Page, name: string) => page.getByRole('menu', { name, exact: true });
const dialog = (page: Page, name: string | RegExp) => page.getByRole('dialog', { name, exact: typeof name === 'string' });

/** Escape and expect the surface gone with focus on `trigger`. */
async function dismiss(page: Page, surface: Locator, trigger: Locator) {
  await page.keyboard.press('Escape');
  await expect(surface).toHaveCount(0);
  await expect(trigger).toBeFocused();
}

/** Dismiss a flyout from inside it: a click leaves focus on the parent row in Chromium only. */
async function dismissFlyout(page: Page, flyout: Locator, trigger: Locator) {
  await expect(flyout).toBeVisible();
  await flyout.getByRole('menuitem').first().focus();
  await dismiss(page, flyout, trigger);
}

async function openThread(page: Page) {
  await page.goto('/thread/th-1');
  await expect(page.getByRole('heading', { name: SUBJECT, exact: true })).toBeVisible();
}

test('a thread row menu and its sender flyout return to the row', async ({ page }) => {
  await page.goto('/');
  const actions = menu(page, 'Actions for this email');
  await row(page).click({ button: 'right' });
  await expect(actions).toBeVisible();
  await dismiss(page, actions, row(page));

  await row(page).click({ button: 'right' });
  const sender = actions.getByRole('menuitem', { name: 'Sort sender into…' });
  await sender.click();
  const flyout = page.getByRole('menu', { name: /^Sort .*@/ });
  await dismissFlyout(page, flyout, sender);
  await dismiss(page, actions, row(page));
});

test('the thread toolbar menu and its flyouts return to their rows', async ({ page }) => {
  await openThread(page);
  const more = page.locator('.thread-toolbar, header').getByRole('button', { name: 'More actions', exact: true }).first();
  const actions = menu(page, 'More actions');
  await more.click();
  await expect(actions).toBeVisible();
  await dismiss(page, actions, more);

  await more.click();
  const print = actions.getByRole('menuitem', { name: 'Print & export' });
  await print.click();
  const flyout = menu(page, 'Print & export');
  await dismissFlyout(page, flyout, print);
  await dismiss(page, actions, more);
});

test('a flyout opened by hover or ArrowRight returns to its row', async ({ page }) => {
  await openThread(page);
  await page.getByRole('button', { name: 'More actions', exact: true }).first().click();
  const actions = menu(page, 'More actions');
  const print = actions.getByRole('menuitem', { name: 'Print & export' });
  await print.hover();
  const flyout = menu(page, 'Print & export');
  await expect(flyout).toBeVisible();
  await flyout.getByRole('menuitem').first().focus();
  await dismiss(page, flyout, print);

  const senderRow = actions.getByRole('menuitem', { name: 'Sender', exact: true });
  await senderRow.focus();
  await page.keyboard.press('ArrowRight');
  const sender = menu(page, 'Sender');
  await expect(sender).toBeVisible();
  await dismiss(page, sender, senderRow);
});

test('the selection toolbar menu returns to its button', async ({ page }) => {
  await page.goto('/');
  await row(page).click({ modifiers: ['ControlOrMeta'] });
  const tools = page.getByRole('group', { name: /selected/ });
  const more = tools.getByRole('button', { name: 'More actions' });
  const actions = menu(page, 'More actions');
  await more.click();
  await expect(actions).toBeVisible();
  await dismiss(page, actions, more);
});

test('the message sender and display menus return to their buttons', async ({ page }) => {
  await openThread(page);
  const sender = page.getByRole('button', { name: 'Sort Sarah Kim into…' }).first();
  const senderMenu = page.getByRole('menu', { name: 'Sort Sarah Kim into…' });
  await sender.click();
  await expect(senderMenu).toBeVisible();
  await dismiss(page, senderMenu, sender);

  await page.goto('/thread/th-16');
  const showAs = page.getByRole('button', { name: 'Show as' }).first();
  await showAs.click();
  await expect(menu(page, 'Show as')).toBeVisible();
  await dismiss(page, menu(page, 'Show as'), showAs);
});

test('a sidebar account menu returns to the account', async ({ page }) => {
  await page.goto('/?mockVisibility=1');
  const account = page.getByRole('navigation', { name: 'Accounts', exact: true }).getByRole('button', { name: /^Personal/ });
  await account.click({ button: 'right' });
  const accountMenu = menu(page, 'Personal');
  await expect(accountMenu).toBeVisible();
  await dismiss(page, accountMenu, account);
});

test('the folder browser returns to All folders', async ({ page }) => {
  await page.goto('/');
  const all = page.getByRole('button', { name: /^All folders/ }).first();
  await all.click();
  const close = page.getByRole('button', { name: 'Close folder picker' });
  await close.click();
  await expect(close).toHaveCount(0);
  await expect(all).toBeFocused();
});

test('a dialog from a click closed by Enter does not open its trigger again', async ({ page }) => {
  await openThread(page);
  const details = page.locator('.recipient-summary:visible').first();
  await details.click();
  const sheet = dialog(page, 'Message details');
  const close = sheet.getByRole('button', { name: 'Close', exact: true });
  await close.focus();
  await page.keyboard.down('Enter');
  await expect(sheet).toHaveCount(0);
  await expect(details).toBeFocused();
  await page.keyboard.up('Enter');
  await page.waitForTimeout(300);
  await expect(sheet).toHaveCount(0);
});

test('a palette opened by shortcut after a click does not return to that click', async ({ page }) => {
  await openThread(page);
  // A click that opens nothing keeps focus off its button in WebKit.
  const collapse = page.getByRole('button', { name: 'Collapse message' }).first();
  await collapse.click();
  const before = await page.evaluate(() => document.activeElement?.outerHTML.slice(0, 120));
  await page.keyboard.press('ControlOrMeta+k');
  const palette = dialog(page, 'Search and commands');
  await expect(palette).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(palette).toHaveCount(0);
  expect(await page.evaluate(() => document.activeElement?.outerHTML.slice(0, 120))).toBe(before);
});

test('calendar event details and quick create return to the chip and the day', async ({ page }) => {
  await page.goto('/calendar');
  const chip = page.locator('.month__events button').first();
  await chip.click();
  const card = page.locator('.cal-popover');
  await expect(card).toBeVisible();
  await dismiss(page, card, chip);

  const cell = page.locator('.month__cell').filter({ hasNot: page.locator('.month__events button') }).nth(8);
  const events = cell.locator('.month__events');
  const box = (await events.boundingBox())!;
  await page.mouse.click(box.x + box.width / 2, box.y + box.height - 4);
  await expect(card.getByRole('textbox').first()).toBeFocused();
  // WebKit applies the field's `autofocus` at its next frame, which Escape here would outrun.
  await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  await dismiss(page, card, cell);
});

test('week quick create returns to its day column', async ({ page }) => {
  await page.goto('/calendar');
  await expect(page.locator('.month__cell').first()).toBeVisible();
  await page.keyboard.press('2');
  const column = page.locator('.week__col').nth(2);
  await expect(column).toBeVisible();
  // A grid scroll closes the popover, so settle the scroll before the click rather than during it.
  await column.evaluate((element) => {
    element.scrollIntoView({ block: 'start' });
    return new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
  });
  await expect(column).toHaveAccessibleName(/^Events on \S+/);
  await expect(column).toHaveRole('group');
  await column.click({ position: { x: 12, y: 12 } });
  const card = page.locator('.cal-popover');
  await expect(card.getByRole('textbox').first()).toBeFocused();
  await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  await dismiss(page, card, column);
});

test.describe('on a phone', () => {
  test.use({ viewport: { width: 390, height: 844 } });

  test('sheets return to what opened them', async ({ page }) => {
    await page.goto('/');
    const mailbox = page.locator('.list-pane').getByRole('button', { name: /switch mailbox/i });
    await mailbox.click();
    const switcher = dialog(page, 'Mailboxes');
    await expect(switcher).toBeVisible();
    await dismiss(page, switcher, mailbox);

    await row(page).click();
    const more = page.getByRole('button', { name: 'More', exact: true });
    await more.click();
    const threadSheet = page.getByRole('dialog').filter({ has: page.getByRole('menu') });
    await expect(threadSheet).toBeVisible();
    await dismiss(page, threadSheet, more);

    const messageMore = page.getByRole('button', { name: 'Message actions' }).last();
    await messageMore.click();
    const messageSheet = dialog(page, 'Message actions');
    await expect(messageSheet).toBeVisible();
    await dismiss(page, messageSheet, messageMore);
  });

  test('a profile opened from message details unwinds one sheet at a time', async ({ page }) => {
    await openThread(page);
    const summary = page.getByRole('button', { name: 'Show details for Sarah Kim' }).first();
    await summary.click();
    const details = dialog(page, 'Message details');
    const person = details.locator('.recipient-person--interactive').first();
    await person.click();
    const profile = page.getByRole('dialog', { name: /contact|person|profile/i });
    await expect(profile).toBeVisible();
    await dismiss(page, profile, person);
    await dismiss(page, details, summary);
  });

  test('the signature menu and availability return to More', async ({ page }) => {
    await page.goto('/compose?mockSignatures=1');
    const more = page.locator('.more-summary');
    await more.click();
    await page.getByTestId('compose-signature-choice').click();
    const signatures = menu(page, 'Switch signature');
    await expect(signatures).toBeVisible();
    await dismiss(page, signatures, more);

    await more.click();
    await page.getByTestId('compose-insert-availability-panel').click();
    const availability = page.getByRole('dialog').filter({ hasText: /availability|free/i });
    await expect(availability).toBeVisible();
    await dismiss(page, availability, more);
  });
});

test('the desktop signature menu returns to the signature switch', async ({ page }) => {
  await page.goto('/compose?mockSignatures=1');
  const signature = page.locator('[data-composer-signature]');
  await signature.hover();
  const toggle = signature.getByRole('button', { name: /signature/i }).or(signature.locator('.sig-switch-btn')).first();
  await toggle.click();
  const signatures = menu(page, 'Switch signature');
  await expect(signatures).toBeVisible();
  await dismiss(page, signatures, toggle);
});

test('the sync progress sheet takes focus and returns it on every opening', async ({ page }) => {
  await page.goto('/?mockImportPhase=folder&mockOutbox=0');
  const status = page.locator('aside .sync-progress').getByRole('button');
  const details = dialog(page, 'Mail sync');
  // The sheet stays mounted after the first time.
  for (let opening = 0; opening < 2; opening += 1) {
    await status.click();
    await expect(details.getByRole('button', { name: 'Close', exact: true })).toBeFocused();
    await dismiss(page, details, status);
  }
});

/** Holds a lazy chunk back until the returned function is called. */
async function holdChunk(page: Page, file: string) {
  let release!: () => void;
  const gate = new Promise<void>((resolve) => { release = resolve; });
  await page.route((url) => url.pathname.endsWith(`/${file}`), async (route) => {
    await gate;
    await route.continue();
  });
  return release;
}

test('a palette cancelled before its chunk arrived does not claim the next one', async ({ page }) => {
  const arrive = await holdChunk(page, 'OmniSearch.vue');
  await page.goto('/');
  await expect(row(page)).toBeVisible();
  const button = page.locator('aside').getByRole('button', { name: /^Search & commands/ });
  const palette = dialog(page, 'Search and commands');
  await button.click();
  await page.keyboard.press('Escape');
  await expect(button).toBeFocused();
  await row(page).focus();
  await page.keyboard.press('ControlOrMeta+k');
  await expect(palette).toHaveCount(0);
  arrive();
  await expect(palette).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(palette).toHaveCount(0);
  await expect(row(page)).toBeFocused();
});

for (const [name, file, open, title] of [
  ['palette', 'OmniSearch.vue', 'ControlOrMeta+k', 'Search and commands'],
  ['shortcut list', 'ShortcutHelper.vue', 'Shift+?', 'Keyboard shortcuts'],
  // No shortcut: the sidebar button.
  ['settings dialog', 'SettingsModal.vue', '', 'Settings'],
] as const) {
  test(`one Back closes a ${name} asked for before its chunk was there`, async ({ page }) => {
    const arrive = await holdChunk(page, file);
    await page.goto('/');
    await expect(row(page)).toBeVisible();
    const level = () => page.evaluate(() => (history.state as { satchelLevel?: number } | null)?.satchelLevel ?? 0);
    if (open) await page.keyboard.press(open);
    else await page.locator('aside').getByRole('button', { name: 'Settings', exact: true }).click();
    await expect.poll(level).toBeGreaterThan(0);
    expect(await level()).toBe(1);
    arrive();
    const surface = dialog(page, title);
    await expect(surface).toBeVisible();
    expect(await level()).toBe(1);
    await page.goBack();
    await expect(surface).toHaveCount(0);
  });
}

test('Escape while a menu is loading cancels it', async ({ page }) => {
  const arrive = await holdChunk(page, 'SidebarAccountMenu.vue');
  await page.goto('/?mockVisibility=1');
  const account = page.getByRole('navigation', { name: 'Accounts', exact: true }).getByRole('button', { name: /^Personal/ });
  const accountMenu = menu(page, 'Personal');
  await account.click({ button: 'right' });
  await page.keyboard.press('Escape');
  const loaded = page.waitForResponse((response) => response.url().includes('/SidebarAccountMenu.vue'));
  arrive();
  await loaded;
  await page.waitForTimeout(300);
  await expect(accountMenu).toHaveCount(0);
  await expect(account).toBeFocused();
  await account.click({ button: 'right' });
  await dismiss(page, accountMenu, account);
});

test('a menu still loading is withdrawn by navigating elsewhere', async ({ page }) => {
  const arrive = await holdChunk(page, 'SidebarAccountMenu.vue');
  await page.goto('/?mockVisibility=1');
  const account = page.getByRole('navigation', { name: 'Accounts', exact: true }).getByRole('button', { name: /^Personal/ });
  await account.click({ button: 'right' });
  await page.locator('aside').getByRole('button', { name: /^Outbox/ }).click();
  await expect(page).toHaveURL(/\/outbox/);
  const loaded = page.waitForResponse((response) => response.url().includes('/SidebarAccountMenu.vue'));
  arrive();
  await loaded;
  await page.waitForTimeout(300);
  await expect(menu(page, 'Personal')).toHaveCount(0);
  await expect(account).not.toBeFocused();
});

test('a thread row menu still loading is withdrawn by a press elsewhere', async ({ page }) => {
  const arrive = await holdChunk(page, 'ContextMenu.vue');
  await page.goto('/');
  await row(page).click({ button: 'right' });
  // The list, and with it the row that asked, stays on screen.
  const other = page.getByRole('option').filter({ hasNotText: SUBJECT }).first();
  await other.click();
  await expect(other).toHaveAttribute('aria-current', 'true');
  const loaded = page.waitForResponse((response) => response.url().includes('/ContextMenu.vue'));
  arrive();
  await loaded;
  await page.waitForTimeout(300);
  await expect(page.getByRole('menu')).toHaveCount(0);
});

test('cancelling a loading list filter menu leaves focus where the user tabbed to', async ({ page }) => {
  const arrive = await holdChunk(page, 'ListFilterMenuPanel.vue');
  await page.goto('/');
  await expect(row(page)).toBeVisible();
  const filter = page.getByRole('button', { name: 'Filter and view', exact: true });
  await filter.click();
  const elsewhere = page.locator('aside').getByRole('button', { name: /^Search & commands/ });
  await elsewhere.focus();
  await page.keyboard.press('Escape');
  await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  await expect(elsewhere).toBeFocused();
  arrive();
  await expect(menu(page, 'Filter and view')).toHaveCount(0);
});

test('Escape in the message file window cancels a confirmation that is still loading', async ({ page }) => {
  const arrive = await holdChunk(page, 'ExternalLinkDialog.vue');
  await page.goto(`/viewer.html?p=${Buffer.from('/tmp/statement.eml').toString('base64url')}`);
  const link = page.locator('.satchel-email-hotspot').first();
  const confirm = page.getByRole('alertdialog');
  await link.click();
  await page.keyboard.press('Escape');
  const loaded = page.waitForResponse((response) => response.url().includes('/ExternalLinkDialog.vue'));
  arrive();
  await loaded;
  await page.waitForTimeout(300);
  await expect(confirm).toHaveCount(0);
  await expect(link).toBeFocused();
  await link.click();
  await expect(confirm).toBeVisible();
});

test('closing a whole menu stack returns to the menu button', async ({ page }) => {
  await openThread(page);
  const more = page.getByRole('button', { name: 'More actions', exact: true }).first();
  await more.focus();
  await page.keyboard.press('Enter');
  const copy = menu(page, 'More actions').getByRole('menuitem', { name: 'Copy', exact: true });
  await copy.focus();
  await page.keyboard.press('Enter');
  const latest = menu(page, 'Copy').getByRole('menuitem', { name: /^Latest email/ });
  await latest.focus();
  await page.keyboard.press('Enter');
  // Both leave transitions are over, so nothing is left to lose focus with.
  await expect(page.locator('.context-menu')).toHaveCount(0);
  await expect(more).toBeFocused();
});

test('a failure sheet left with Tab keeps focus where the user took it', async ({ page }, testInfo) => {
  await page.goto('/?mockOutbox=failed');
  await expect(row(page)).toBeVisible();
  const status = page.locator('.sync-button');
  await status.click();
  const failures = dialog(page, 'Needs attention');
  await expect(failures.getByRole('button').first()).toBeFocused();
  // WebKit on macOS tabs to buttons only with Option.
  await page.keyboard.press(testInfo.project.name === 'webkit-mail' ? 'Alt+Shift+Tab' : 'Shift+Tab');
  const taken = () => page.evaluate(() => document.activeElement?.outerHTML.slice(0, 160));
  expect(await page.evaluate(() => document.activeElement?.closest('.sheet-root') !== null)).toBe(false);
  const outside = await taken();
  await page.keyboard.press('Escape');
  await expect(failures).toHaveCount(0);
  await page.waitForTimeout(100);
  expect(await taken()).toBe(outside);
});

test('a choice that navigates leaves focus on the page, not on what opened the surface', async ({ page }) => {
  await page.goto('/');
  await expect(row(page)).toBeVisible();
  const button = page.locator('aside').getByRole('button', { name: /^Search & commands/ });
  await button.click();
  const palette = dialog(page, 'Search and commands');
  await palette.getByRole('textbox').or(palette.getByRole('combobox')).first().fill('Go to Done');
  await expect(palette.getByRole('option', { name: /Go to Done/ }).first()).toBeVisible();
  await page.keyboard.press('Enter');
  await expect(palette).toHaveCount(0);
  await expect(page.locator('main')).toBeFocused();

  await page.getByRole('button', { name: /^All folders/ }).first().click();
  const panel = page.locator('.panel');
  await panel.locator('.folder-btn').first().click();
  await expect(panel).toHaveCount(0);
  await expect(page.locator('main')).toBeFocused();
});

test('focus moved to the cell behind event details stays there', async ({ page }) => {
  await page.goto('/calendar');
  const chip = page.locator('.month__events button').first();
  const cell = page.locator('.month__cell').filter({ has: page.locator('.month__events button') }).first();
  await chip.click();
  const card = page.locator('.cal-popover');
  await card.getByRole('button').first().focus();
  await cell.focus();
  await page.keyboard.press('Escape');
  await expect(card).toHaveCount(0);
  await expect(cell).toBeFocused();
});

/** The hotspots over a mail rendered in the fidelity harness. */
async function renderLinks(page: Page, bodyHtml: string) {
  await page.goto('/render-fidelity.html');
  await page.waitForFunction(() => typeof window.__setSatchelRenderFidelityPayload === 'function');
  await page.evaluate((html) => window.__setSatchelRenderFidelityPayload!({
    id: 'focus-return', label: 'Focus return', subject: 'Links', fromAddress: 'sender@example.test',
    bodyHtml: html, attachments: [], meta: [],
  }), bodyHtml);
  return page.locator('.satchel-email-hotspot');
}

// The label names another host, so opening asks first.
const RISKY = '<a href="https://login.example.net/x">https://bank.example.com</a>';

test('the mail link menu returns to the link', async ({ page }) => {
  const link = (await renderLinks(page, `<p>Hello.</p>${RISKY}`)).first();
  await link.click({ button: 'right' });
  const actions = menu(page, 'Message actions');
  await expect(actions).toBeVisible();
  await dismiss(page, actions, link);
});

for (const mode of ['dialog', 'touch sheet'] as const) {
  test(`cancelling the link confirmation returns to the link from the ${mode}`, async ({ page }) => {
    if (mode === 'touch sheet') {
      await page.setViewportSize({ width: 390, height: 844 });
      // The confirmation is a sheet where the pointer cannot hover.
      await page.addInitScript(() => {
        const matchMedia = window.matchMedia.bind(window);
        window.matchMedia = (query) => matchMedia(query === '(hover: hover)' ? 'not all' : query);
      });
    }
    const link = (await renderLinks(page, `<p>Hello.</p>${RISKY}`)).first();
    await link.click();
    const confirm = page.getByRole('alertdialog');
    await expect(page.locator('.link-sheet')).toHaveCount(mode === 'touch sheet' ? 1 : 0);
    await confirm.getByRole('button', { name: 'Cancel', exact: true }).click();
    await expect(confirm).toHaveCount(0);
    await expect(link).toBeFocused();
  });
}

test('the touch link sheet slides up on every opening, the first one included, and down on closing', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.addInitScript(() => {
    const matchMedia = window.matchMedia.bind(window);
    window.matchMedia = (query) => matchMedia(query === '(hover: hover)' ? 'not all' : query);
  });
  const slides = await countSlides(page);
  const link = (await renderLinks(page, `<p>Hello.</p>${RISKY}`)).first();
  const confirm = page.getByRole('alertdialog');
  for (const opening of ['first', 'second']) {
    await link.click();
    await expect.poll(() => page.evaluate(() => document.documentElement.dataset.slides), { message: `${opening} opening` }).toBe('1');
    await slides();
    await confirm.getByRole('button', { name: 'Cancel', exact: true }).click();
    // Focus is back while the sheet is still on its way down.
    await expect(link).toBeFocused();
    await expect.poll(() => page.evaluate(() => document.documentElement.dataset.slides), { message: `${opening} closing` }).toBe('1');
    await expect(confirm).toHaveCount(0);
    await slides();
  }
});

test('a wrapped link returns to its named hotspot from the second line', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const label = 'https://bank.example.com/' + 'a-rather-long-segment/'.repeat(4);
  const hotspots = await renderLinks(page, `<p style="width:220px;word-break:break-all"><a href="https://login.example.net/x">${label}</a></p>`);
  const continuation = page.locator('.satchel-email-hotspot[aria-hidden="true"]').first();
  await continuation.click();
  const confirm = page.getByRole('alertdialog');
  await confirm.getByRole('button', { name: 'Cancel', exact: true }).click();
  await expect(confirm).toHaveCount(0);
  await expect(hotspots.and(page.locator('[aria-label]'))).toBeFocused();
});

// A text mail's link is a plain anchor, which WebKit never focuses on click; an HTML one is a hotspot.
for (const [kind, file, selector] of [['text', 'statement-plain.eml', '.plain-text-link'], ['HTML', 'statement.eml', '.satchel-email-hotspot']] as const) {
  test(`the message file window returns to a ${kind} link after cancelling`, async ({ page }) => {
    await page.goto(`/viewer.html?p=${Buffer.from(`/tmp/${file}`).toString('base64url')}`);
    const link = page.locator(selector).first();
    const confirm = page.getByRole('alertdialog');
    await link.click();
    await confirm.getByRole('button', { name: 'Cancel', exact: true }).click();
    await expect(confirm).toHaveCount(0);
    await expect(link).toBeFocused();

    await link.click();
    await expect(confirm).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(confirm).toHaveCount(0);
    await expect(link).toBeFocused();
  });
}

test('the message file window returns to its link when the confirmation loads late', async ({ page }) => {
  const arrive = await holdChunk(page, 'ExternalLinkDialog.vue');
  await page.goto(`/viewer.html?p=${Buffer.from('/tmp/statement.eml').toString('base64url')}`);
  const link = page.locator('.satchel-email-hotspot').first();
  const confirm = page.getByRole('alertdialog');
  await link.click();
  await page.waitForTimeout(100);
  await expect(confirm).toHaveCount(0);
  arrive();
  await confirm.getByRole('button', { name: 'Cancel', exact: true }).click();
  await expect(confirm).toHaveCount(0);
  await expect(link).toBeFocused();
});

/** Counts the sheet slides that ran to their end; read and reset with the returned function. */
async function countSlides(page: Page) {
  await page.addInitScript(() => {
    document.addEventListener('transitionend', (event) => {
      if ((event.target as Element).matches('.sheet-panel') && event.propertyName === 'transform') {
        document.documentElement.dataset.slides = String(Number(document.documentElement.dataset.slides ?? 0) + 1);
      }
    }, true);
  });
  return () => page.evaluate(() => {
    const count = Number(document.documentElement.dataset.slides ?? 0);
    delete document.documentElement.dataset.slides;
    return count;
  });
}

test.describe('on a phone shell', () => {
  // The mock reads the platform from the user agent; the image guard is a phone's.
  test.use({ viewport: { width: 390, height: 844 }, userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 Mobile/15E148' });

  test('the image choices sheet returns to its button', async ({ page }) => {
    // The banner asks for the sheet's chunk as it renders; the click comes before it lands.
    const arrive = await holdChunk(page, 'ImagePolicyChoices.vue');
    await page.goto('/');
    await expect(row(page)).toBeVisible();
    // A topic feed has no message menu to hold the choices, so the sheet is its own.
    await page.evaluate(async () => {
      const path = '/src/services/backend/mock.ts';
      const { sendCommand } = await import(path);
      await sendCommand('add_topic_items', { input: { topic_id: 'topic-mock-1', item_type: 'thread', item_ids: ['th-16'] } });
      history.pushState({}, '', '/topics/topic-mock-1');
      dispatchEvent(new PopStateEvent('popstate'));
    });
    const choices = page.getByRole('button', { name: 'Always load images', exact: true }).first();
    await expect(choices).toBeVisible();
    // By keyboard: the topic scrolls to its end again after loading, which can move the button
    // between aiming a click and sending it.
    await choices.focus();
    await page.keyboard.press('Enter');
    await page.waitForTimeout(100);
    arrive();
    const sheet = dialog(page, 'Always load images');
    await expect(sheet).toBeVisible();
    await dismiss(page, sheet, choices);
  });

  test('Escape while the mailbox switcher is loading cancels it', async ({ page }) => {
    const arrive = await holdChunk(page, 'MailboxSwitcherSheet.vue');
    await page.goto('/');
    await expect(row(page)).toBeVisible();
    const mailbox = page.locator('.list-pane').getByRole('button', { name: /switch mailbox/i });
    const switcher = dialog(page, 'Mailboxes');
    // Twice: the sheet stays mounted once asked for, and the second request needs cancelling too.
    for (let attempt = 0; attempt < 2; attempt += 1) {
      await mailbox.click();
      await page.keyboard.press('Escape');
      await expect(mailbox).toBeFocused();
    }
    const loaded = page.waitForResponse((response) => response.url().includes('/MailboxSwitcherSheet.vue'));
    arrive();
    await loaded;
    await page.waitForTimeout(300);
    await expect(switcher).toHaveCount(0);
    await expect(mailbox).toBeFocused();
    await mailbox.click();
    await dismiss(page, switcher, mailbox);
  });

  // Its parent used to unmount the closed sheet, so there was nothing left to slide.
  test('the failure sheet slides down on closing and can be opened again meanwhile', async ({ page }) => {
    const slides = await countSlides(page);
    await page.goto('/?mockOutbox=failed');
    const chip = page.getByRole('button', { name: '2 to review', exact: true }).filter({ visible: true });
    const failures = dialog(page, 'Needs attention');
    const slid = (message: string) => expect.poll(() => page.evaluate(() => document.documentElement.dataset.slides), { message }).toBe('1');
    await chip.click();
    await slid('opening');
    await slides();
    await page.keyboard.press('Escape');
    await slid('closing');
    await expect(failures).toHaveCount(0);

    await chip.click();
    await expect(failures).toBeVisible();
    await page.keyboard.press('Escape');
    await chip.click();
    await expect(failures).toHaveCount(1);
    await expect(failures.getByRole('button').first()).toBeFocused();
  });

  test('the failure sheet slides down after the status that opened it cleared', async ({ page }) => {
    const slides = await countSlides(page);
    await page.goto('/?mockOutbox=failed');
    const chip = page.getByRole('button', { name: '2 to review', exact: true }).filter({ visible: true });
    const failures = dialog(page, 'Needs attention');
    await chip.click();
    await expect.poll(() => page.evaluate(() => document.documentElement.dataset.slides)).toBe('1');
    await slides();
    await page.evaluate(async () => {
      const outbox = '/src/stores/outbox.ts';
      const connection = '/src/stores/connection.ts';
      const { useOutboxStore } = await import(outbox);
      const { useConnectionStore } = await import(connection);
      useOutboxStore().items = [];
      Object.assign(useConnectionStore(), { failedSends: 0, failedRemoteMutations: 0 });
    });
    await expect(chip).toHaveCount(0);
    await page.keyboard.press('Escape');
    await expect.poll(() => page.evaluate(() => document.documentElement.dataset.slides)).toBe('1');
    await expect(failures).toHaveCount(0);
  });

  test('closing the folder picker returns to All folders in the mailbox sheet', async ({ page }) => {
    await page.goto('/');
    const mailbox = page.locator('.list-pane').getByRole('button', { name: /switch mailbox/i });
    await mailbox.click();
    const switcher = dialog(page, 'Mailboxes');
    const all = switcher.getByRole('button', { name: /^All folders/ });
    await all.click();
    const close = switcher.getByRole('button', { name: 'Close folder picker' });
    await close.click();
    await expect(close).toHaveCount(0);
    await expect(all).toBeFocused();
    await dismiss(page, switcher, mailbox);
  });

  test('a sheet entered after the failure sheet keeps its focus', async ({ page }) => {
    await page.goto('/?mockOutbox=failed');
    const chip = page.getByRole('button', { name: '2 to review', exact: true }).filter({ visible: true });
    const mailbox = page.locator('.list-pane').getByRole('button', { name: /switch mailbox/i });
    const switcher = dialog(page, 'Mailboxes');
    await mailbox.click();
    await dismiss(page, switcher, mailbox);
    await chip.click();
    const failures = dialog(page, 'Needs attention');
    await expect(failures).toBeVisible();
    // Close and open the next sheet before the chip's delayed fallback has run.
    await page.evaluate(async () => {
      const button = (selector: string) => document.querySelector<HTMLElement>(selector)!;
      button('.sheet-panel .icon-button').click();
      button('.list-pane [aria-label*="witch mailbox"], .list-pane [title*="witch mailbox"]').click();
      await new Promise((resolve) => setTimeout(resolve));
      button('.mailbox-sheet button').focus();
    });
    await page.waitForTimeout(300);
    expect(await page.evaluate(() => document.activeElement?.closest('.mailbox-sheet') !== null)).toBe(true);
  });
});

test('a composer whose chunk failed to load opens on retry', async ({ page }) => {
  let failed = false;
  await page.route((url) => url.pathname.endsWith('/ComposerHost.vue'), async (route) => {
    if (failed) return route.continue();
    failed = true;
    return route.abort();
  });
  await openThread(page);
  await page.keyboard.press('r');
  const notice = page.locator('.toast', { hasText: "Couldn't load this window." });
  await expect(notice).toBeVisible();
  // One notice for one failure.
  await expect(page.getByText('Something went wrong.')).toHaveCount(0);
  await notice.getByRole('button', { name: 'Try again', exact: true }).click();
  await expect(page.locator('[data-composer-surface] .compose')).toBeVisible();
  await expect(notice).toHaveCount(0);
});

for (const [way, recover] of [
  ['Compose', (page: Page) => page.locator('aside').first().getByRole('button', { name: 'New message' }).click()],
  ['coming back to the app', (page: Page) => page.evaluate(() => { window.dispatchEvent(new Event('focus')); })],
] as const) {
  test(`a share whose failure notice was dismissed comes back with ${way}`, async ({ page }) => {
    let failed = false;
    await page.route((url) => url.pathname.endsWith('/ComposerHost.vue'), async (route) => {
      if (failed) return route.continue();
      failed = true;
      return route.abort();
    });
    await page.goto('/');
    await expect(row(page)).toBeVisible();
    // What a share hands over: acknowledged natively, so only the composer store holds it.
    await page.evaluate(async () => {
      const path = '/src/stores/composer.ts';
      const { useComposerStore } = await import(path);
      await useComposerStore().open({ mode: 'new', subject: 'Shared subject', body: 'Shared text', unsavedContent: true });
    });
    const notice = page.locator('.toast', { hasText: "Couldn't load this window." });
    await notice.getByRole('button', { name: 'Dismiss message', exact: true }).click();
    await expect(notice).toHaveCount(0);
    await recover(page);
    const composer = page.locator('[data-composer-surface] .compose');
    await expect(composer.getByRole('textbox', { name: 'Subject', exact: true })).toHaveValue('Shared subject');
    await expect(composer).toContainText('Shared text');
  });
}

for (const [name, file, open, title] of [
  ['palette', 'OmniSearch.vue', 'ControlOrMeta+k', 'Search and commands'],
  ['shortcut list', 'ShortcutHelper.vue', 'Shift+?', 'Keyboard shortcuts'],
  ['settings dialog', 'SettingsModal.vue', '', 'Settings'],
] as const) {
  test(`a ${name} that failed to load leaves nothing open behind`, async ({ page }) => {
    let failed = false;
    await page.route((url) => url.pathname.endsWith(`/${file}`), async (route) => {
      if (failed) return route.continue();
      failed = true;
      return route.abort();
    });
    await page.goto('/');
    await expect(row(page)).toBeVisible();
    if (open) await page.keyboard.press(open);
    else await page.locator('aside').getByRole('button', { name: 'Settings', exact: true }).click();
    const notice = page.locator('.toast', { hasText: "Couldn't load this window." });
    await expect(notice).toBeVisible();
    // An open flag without a dialog would hold the back stack and swallow the mail keys.
    expect(await page.evaluate(async () => {
      const path = '/src/stores/ui.ts';
      const { useUiStore } = await import(path);
      const ui = useUiStore();
      return [ui.overlayDepth, ui.modalOpen, ui.inputMode];
    })).toEqual([0, false, 'normal']);
    await notice.getByRole('button', { name: 'Try again', exact: true }).click();
    await expect(dialog(page, title)).toBeVisible();
    await expect(notice).toHaveCount(0);
  });
}

for (const [way, move] of [
  ['a navigation', (page: Page) => page.locator('aside').getByRole('button', { name: /^Outbox/ }).click()],
  ['a press elsewhere', (page: Page) => page.getByRole('option').filter({ hasNotText: SUBJECT }).first().click()],
] as const) {
  test(`a folder browser still loading is withdrawn by ${way}`, async ({ page }) => {
    const arrive = await holdChunk(page, 'FolderBrowserPanel.vue');
    await page.goto('/');
    await expect(row(page)).toBeVisible();
    await page.locator('aside [data-folders-trigger]').click();
    await move(page);
    const loaded = page.waitForResponse((response) => response.url().includes('/FolderBrowserPanel.vue'));
    arrive();
    await loaded;
    await page.waitForTimeout(300);
    await expect(page.locator('.panel')).toHaveCount(0);
  });
}
