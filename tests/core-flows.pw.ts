import type { Locator, Page } from '@playwright/test';
import { expect, test } from './mock-contract.fixture';

test.beforeEach(async ({ page }) => {
  await page.goto('/');
  await expect(page.getByText('Staging login 500 after deployment', { exact: true }).first()).toBeVisible();
});

test('renders the inbox and opens a thread', async ({ page }) => {
  await page.getByRole('button', { name: 'Filter and view', exact: true }).click();
  await page.getByRole('menuitemradio', { name: 'List', exact: true }).click();
  await page.getByText('Google Cloud billing threshold reached', { exact: true }).first().click();
  await expect(page.getByText('Your configured billing threshold for Project Atlas has been reached.').first()).toBeVisible();
});

/** The active conversation carries an unsent draft, shown as its card; a fresh reply needs it gone. */
async function discardActiveDraft(page: Page) {
  await page.locator('.draft-card').getByRole('button', { name: 'Discard', exact: true }).click();
  await expect(page.locator('.draft-card')).toHaveCount(0);
  await expect(page.locator('.reply-bar')).toBeVisible();
}

test('opens a reply composer for the active conversation once its draft is discarded', async ({ page }) => {
  await discardActiveDraft(page);
  await page.locator('.reply-bar').getByRole('button', { name: /^Reply to / }).click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  await expect(composer).toBeVisible();
  // The window carries the subject; the addressing folds into one line that opens the fields.
  await expect(composer.getByText('Re: Staging login 500 after deployment', { exact: true })).toBeVisible();
  const addressing = composer.getByTestId('compose-addressing');
  await expect(addressing).toContainText('Sarah Kim');
  await addressing.click();
  await expect(composer.getByRole('combobox', { name: 'To', exact: true })).toBeFocused();
  await expect(composer.getByLabel('Subject', { exact: true })).toHaveValue('Re: Staging login 500 after deployment');
});

test('sending a reply keeps the conversation open until Done is pressed', async ({ page }) => {
  const subject = 'Staging login 500 after deployment';
  const threadId = await page.evaluate(async () => {
    const modulePath = '/src/stores/threads.ts';
    const { useThreadsStore } = await import(modulePath);
    return useThreadsStore().activeThreadId;
  });
  expect(threadId).toBeTruthy();

  await discardActiveDraft(page);
  await page.locator('.reply-bar').getByRole('button', { name: /^Reply to / }).click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  await composer.locator('.ProseMirror').first().fill('Reply sent, but investigation remains open.');
  await composer.getByRole('button', { name: 'Send', exact: true }).click();
  await expect(composer).toHaveCount(0);
  await expect(page.getByText('Reply sent, but investigation remains open.', { exact: true }).first()).toBeVisible();

  const state = () => page.evaluate(async (id) => {
    const modulePath = '/src/services/backend/threads.ts';
    const { backendGetThread } = await import(modulePath);
    return (await backendGetThread(id)).workflow_state;
  }, threadId);
  expect(await state()).toBe('inbox');
  await page.locator('.thread-toolbar').getByRole('button', { name: 'Done', exact: true }).click();
  await expect.poll(state).toBe('done');
  await expect(page.locator('.list-pane').getByText(subject, { exact: true })).toHaveCount(0);
});

test('dismisses the sent composer while mailbox refreshes are still on hold', async ({ page }) => {
  await discardActiveDraft(page);
  await page.locator('.reply-bar').getByRole('button', { name: /^Reply to / }).click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  const reply = 'The editor can leave while the mailbox catches up.';
  await composer.locator('.ProseMirror').first().fill(reply);
  await expect(composer.getByRole('button', { name: 'Send', exact: true })).toBeEnabled();

  // Gate the actual reads after the composer has opened. Opening the gate
  // runs the original store methods instead of forging ready results.
  await page.evaluate(async () => {
    const accountsPath = '/src/stores/accounts.ts';
    const threadsPath = '/src/stores/threads.ts';
    const messagesPath = '/src/stores/messages.ts';
    const [{ useAccountsStore }, { useThreadsStore }, { useMessagesStore }] = await Promise.all([
      import(accountsPath), import(threadsPath), import(messagesPath),
    ]);
    const accounts = useAccountsStore();
    const threads = useThreadsStore();
    const messages = useMessagesStore();
    const release = new EventTarget();
    const gate = new Promise<void>(resolve => release.addEventListener('release', () => resolve(), { once: true }));
    const waitFor = <Args extends unknown[]>(read: (...args: Args) => Promise<unknown>) =>
      async (...args: Args) => { await gate; return read(...args); };
    accounts.load = waitFor(accounts.load);
    threads.load = waitFor(threads.load);
    threads.refreshHead = waitFor(threads.refreshHead);
    threads.refreshThreads = waitFor(threads.refreshThreads);
    messages.loadByThread = waitFor(messages.loadByThread);
    messages.refreshThread = waitFor(messages.refreshThread);
    window.addEventListener('satchel-test-release-send-reads', () => release.dispatchEvent(new Event('release')), { once: true });
  });

  await composer.getByRole('button', { name: 'Send', exact: true }).click();
  try {
    await expect(composer).toHaveCount(0, { timeout: 5000 });
  } finally {
    await page.evaluate(() => window.dispatchEvent(new Event('satchel-test-release-send-reads')));
  }
  await expect(page.getByText(reply, { exact: true }).first()).toBeVisible();
});

test('tabs from addressing through the subject to the message body', async ({ page }) => {
  await page.goto('/compose');
  // From sits beside Send; the column starts at To.
  await expect(page.locator('.footer').getByLabel('Sender', { exact: true })).toBeVisible();
  const to = page.getByPlaceholder('Name or email').first();
  await to.focus();
  await expect(to).toBeFocused();
  await to.fill('person@example.com');
  await page.keyboard.press('Enter');
  await page.keyboard.press('Tab');
  await expect(page.getByRole('button', { name: 'Cc/Bcc', exact: true })).toBeFocused();
  await page.keyboard.press('Tab');
  await expect(page.getByLabel('Subject', { exact: true })).toBeFocused();
  await page.keyboard.press('Tab');
  await expect(page.locator('.ProseMirror')).toBeFocused();
});

test('keeps long composer text from covering the conversation history', async ({ page }) => {
  await discardActiveDraft(page);
  await page.getByRole('button', { name: 'Reply', exact: true }).first().click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  const editor = composer.locator('.ProseMirror').first();
  const history = composer.locator('[data-composer-history]');

  await editor.fill(Array.from({ length: 12 }, (_, index) => `Absatz ${index + 1}`).join('\n\n'));

  const editorBox = await editor.boundingBox();
  const historyBox = await history.boundingBox();
  expect(editorBox).not.toBeNull();
  expect(historyBox).not.toBeNull();
  expect(editorBox!.y + editorBox!.height).toBeLessThanOrEqual(historyBox!.y);
  // The reply quotes the whole thread, so there is no second view of it.
  await expect(history).toContainText('Sarah Kim');
  await expect(composer.getByRole('button', { name: /Show conversation/ })).toHaveCount(0);
});

test('archives the active thread and advances to the next one', async ({ page }) => {
  // The detail-pane action, not the hover quick action a priority-card row
  // also carries. Scoped to the toolbar: Done reads its shortcut from the
  // title now, so both buttons answer to the same accessible name.
  await page.locator('.thread-toolbar').getByRole('button', { name: 'Done' }).click();
  await expect(page.getByText('Staging login 500 after deployment', { exact: true })).toHaveCount(0);
  await expect(page.getByTitle('More actions')).toBeVisible();
});

test('searches the local mailbox deterministically', async ({ page }) => {
  await page.keyboard.press('ControlOrMeta+k');
  const search = page.getByLabel('Search term');
  await search.fill('Invoice March');
  const results = page.getByRole('listbox', { name: 'Search results' });
  await expect(
    results.getByText('Invoice March (waiting for vendor correction)', { exact: true }),
  ).toBeVisible();
});

test('filters the list by account and restores the global scope', async ({ page }) => {
  const filter = page.locator('.list-pane').getByRole('button', { name: 'Filter and view' });
  await filter.click();
  const menu = page.getByRole('menu', { name: 'Filter and view' });
  const account = menu.getByRole('menuitemcheckbox').nth(1);
  const accountEmail = await account.getAttribute('title');
  await account.click();
  await expect(menu).toHaveCount(0);
  await expect(page.locator('.pane-header')).toContainText(accountEmail!);

  await filter.click();
  await expect(menu.getByRole('menuitemcheckbox').nth(1)).toHaveAttribute('aria-checked', 'true');
  await menu.getByRole('menuitemcheckbox', { name: 'All accounts' }).click();
  await expect(page.locator('.pane-header')).toContainText('All accounts');
  await expect(filter).toBeFocused();
});

test('composes from the sidebar button', async ({ page }) => {
  await page.locator('aside').first().getByRole('button', { name: 'New message' }).click();
  await expect(page.getByRole('dialog', { name: 'Compose email' })).toBeVisible();
});

test('reports no hits instead of failing silently', async ({ page }) => {
  await page.keyboard.press('ControlOrMeta+k');
  await page.getByLabel('Search term').fill('zzz-definitely-not-in-this-mailbox');
  await expect(page.getByText('No hits found.')).toBeVisible();
});

test('opens a search hit in the thread view', async ({ page }) => {
  await page.keyboard.press('ControlOrMeta+k');
  await page.getByLabel('Search term').fill('Invoice March');
  const results = page.getByRole('listbox', { name: 'Search results' });
  await results.getByRole('option').first().click();
  await expect(page.getByRole('listbox', { name: 'Search results' })).toHaveCount(0);
  await expect(page.getByTitle('More actions')).toBeVisible();
});

test('offers commands in the omni panel while the query is empty', async ({ page }) => {
  await page.keyboard.press('ControlOrMeta+k');
  const panel = page.getByRole('dialog', { name: 'Search and commands' });
  await expect(panel).toBeVisible();
  await expect(panel.getByRole('option', { name: 'Compose new email' })).toBeVisible();
});

/**
 * The list once ended under a fade, so the last visible command looked
 * disabled. Without it, arrow keys have to bring a whole row clear of the
 * footer's rule, and the way back to the top has to bring the heading too.
 */
test('scrolls the selected command clear of the omni footer', async ({ page }) => {
  await page.keyboard.press('ControlOrMeta+k');
  const panel = page.getByRole('dialog', { name: 'Search and commands' });
  await expect(panel.getByRole('option', { name: 'Compose new email' })).toBeVisible();
  const selected = panel.locator('[role="option"][aria-selected="true"]');
  const footer = panel.locator('footer.hints');
  const clearance = async () => {
    const [row, foot] = await Promise.all([selected.boundingBox(), footer.boundingBox()]);
    return row && foot ? foot.y - (row.y + row.height) : Number.NaN;
  };

  // Up from the first command wraps to the last one.
  await page.keyboard.press('ArrowUp');
  await expect.poll(clearance).toBeGreaterThanOrEqual(11.5);

  await page.keyboard.press('ArrowDown');
  await expect.poll(() => panel.locator('.results-region').evaluate((el) => el.scrollTop)).toBe(0);
  await expect(panel.getByText('Narrow mail with')).toBeInViewport();
});

test('hands a palette query over to the list search', async ({ page }) => {
  await page.keyboard.press('ControlOrMeta+k');
  await page.getByLabel('Search term').fill('Invoice');
  await page.getByRole('option', { name: /Show all results in the list/ }).click();
  await expect(page.getByRole('searchbox', { name: 'Search this list' })).toHaveValue('Invoice');
  const results = page.getByRole('region', { name: 'Search results' });
  await expect(results.getByRole('button', { name: 'All mail', pressed: true })).toBeVisible();
  await expect(results.getByText('Invoice March (waiting for vendor correction)').first()).toBeVisible();
});

test('searches the list in place and gives it back on Escape', async ({ page }) => {
  await page.keyboard.press('/');
  const field = page.getByRole('searchbox', { name: 'Search this list' });
  await expect(field).toBeFocused();
  await field.fill('Google');
  const results = page.getByRole('region', { name: 'Search results' });
  await expect(results.getByText('4 results')).toBeVisible();
  await expect(results.getByText('Google Maps Platform key restriction reminder')).toBeVisible();
  await expect(results.getByText('Staging login 500 after deployment')).toHaveCount(0);

  // Down hands the keyboard to the hits; j walks them and the reader follows.
  await page.keyboard.press('ArrowDown');
  await page.keyboard.press('j');
  await expect(page.locator('.detail-pane h1, .detail-pane h2').filter({ hasText: 'Google AI Studio quota warning' }).first()).toBeVisible();

  await page.keyboard.press('Escape');
  await expect(results).toHaveCount(0);
  await expect(field).toHaveValue('');
  await expect(page.getByText('Staging login 500 after deployment', { exact: true }).first()).toBeVisible();
});

test('keeps the full search page one step behind the list search', async ({ page }) => {
  const field = page.getByRole('searchbox', { name: 'Search this list' });
  await field.fill('Invoice');
  await page.getByRole('region', { name: 'Search results' }).getByRole('button', { name: 'Advanced' }).click();
  await expect(page.getByRole('heading', { name: 'Search', exact: true })).toBeVisible();
  await expect(page.getByLabel('Search term')).toHaveValue('Invoice');
});

/**
 * The overlays put entries on the history stack so the back gesture can close
 * them. That once reclaimed the entry when a panel was closed from the UI —
 * and an overlay that closes *because* it navigated had its destination undone
 * a tick later. This pins the destination, not the mechanism.
 */
test('stays on the page an overlay navigated to', async ({ page }) => {
  await page.locator('aside').first().getByRole('button', { name: 'Calendar', exact: true }).click();
  await expect(page).toHaveURL(/\/calendar/);
  const panel = page.getByRole('dialog', { name: 'Search and commands' });
  // The calendar loads lazily; keep asking until the palette answers.
  await expect(async () => {
    await page.keyboard.press('ControlOrMeta+k');
    await expect(panel).toBeVisible({ timeout: 1000 });
  }).toPass();
  await page.getByLabel('Search term').fill('Invoice');
  await page.getByRole('option', { name: /Show all results in the list/ }).click();
  const field = page.getByRole('searchbox', { name: 'Search this list' });
  await expect(field).toHaveValue('Invoice');

  // Long enough for a rewind scheduled on the next tick to have fired.
  await page.waitForTimeout(500);
  await expect(page).toHaveURL(/\/inbox/);
  await expect(field).toHaveValue('Invoice');
});

/*
 * Send, cancel and undo run against the mock command transport
 * (`src/services/backend/mock.ts`), which `dev:mock` puts behind
 * `services/backend/transport`. The store code above it is the code the app
 * ships — there is no longer a mock branch that skips the call. The failure
 * test below is what proves the call actually happens.
 */
test('sends a reply and shows it in the conversation', async ({ page }) => {
  await page.getByRole('button', { name: 'Reply', exact: true }).first().click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  await composer.locator('.ProseMirror').first().fill('The OAuth fix is live on staging.');

  await composer.getByRole('button', { name: 'Send', exact: true }).click();

  await expect(composer).toHaveCount(0);
  await expect(page.getByText('The OAuth fix is live on staging.').first()).toBeVisible();
});

/**
 * The negative half. `?backendFailure=send_message` makes the transport reject
 * exactly that command; a suite that never reaches the backend would stay green
 * here, which is how a broken send path used to pass every gate.
 */
test('keeps the draft and reports the failure when the send command refuses', async ({ page }) => {
  await page.goto('/?backendFailure=send_message');
  await expect(page.getByText('Staging login 500 after deployment', { exact: true }).first()).toBeVisible();

  await page.getByRole('button', { name: 'Reply', exact: true }).first().click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  await composer.locator('.ProseMirror').first().fill('This one must not silently vanish.');
  await composer.getByRole('button', { name: 'Send', exact: true }).click();

  await expect(composer).toBeVisible();
  await expect(page.getByText(/Sending failed:/).first()).toBeVisible();
});

test('cancels a queued outbox item', async ({ page }) => {
  await page.goto('/outbox?mockOutbox=failed');
  const queued = page.getByRole('listitem').filter({ hasText: 'Angebot Websiterelaunch' });
  await expect(queued).toHaveCount(1);

  await queued.getByRole('button', { name: 'Discard', exact: true }).click();

  await expect(queued).toHaveCount(0);
});

test('reverts an archive through the undo affordance', async ({ page }) => {
  await page.locator('.thread-toolbar').getByRole('button', { name: 'Done' }).click();
  await expect(page.getByText('Staging login 500 after deployment', { exact: true })).toHaveCount(0);

  await page.getByRole('button', { name: /undo, \d+ seconds remaining/ }).click();

  await expect(page.getByText('Staging login 500 after deployment', { exact: true }).first()).toBeVisible();
});

/**
 * Shortcuts used to act on the inbox's active thread from every page: `e` in
 * Settings archived a mail nobody was looking at.
 */
test('leaves the active thread alone when e is pressed in Settings', async ({ page }) => {
  await page.getByRole('button', { name: 'Settings' }).click();
  const settings = page.getByRole('dialog', { name: 'Settings' });
  await expect(settings).toBeVisible();

  await page.keyboard.press('e');
  await page.keyboard.press('#');

  await expect(page.getByRole('button', { name: /undo, \d+ seconds remaining/ })).toHaveCount(0);
  await page.keyboard.press('Escape');
  await expect(settings).toHaveCount(0);
  await expect(page.getByText('Staging login 500 after deployment', { exact: true }).first()).toBeVisible();
});

/** Enter and Space on the toolbar menu, arrows through it, Escape back to the trigger. */
test('works the More menu from the keyboard', async ({ page }) => {
  const more = page.getByRole('button', { name: 'More actions' });
  await more.focus();
  await page.keyboard.press('Enter');

  const menu = page.getByRole('menu', { name: 'More actions' });
  await expect(menu).toBeVisible();
  await expect(menu.getByRole('menuitem', { name: 'File…' })).toBeFocused();
  await page.keyboard.press('ArrowDown');
  await expect(menu.getByRole('menuitem', { name: /^Mark as (un)?read$/ })).toBeFocused();

  await page.keyboard.press('Escape');
  await expect(menu).toHaveCount(0);
  await expect(more).toBeFocused();
  await expect(page.getByText('Staging login 500 after deployment', { exact: true }).first()).toBeVisible();
});

/**
 * The mock transport throws on a command it has no answer for, and says so on
 * the console. Without this the suite would quietly drift back into proving
 * nothing as soon as a store starts calling something new.
 */
test('asks the backend for nothing it cannot answer', async ({ page }) => {
  const unimplemented: string[] = [];
  page.on('console', (message) => {
    if (message.text().includes('unimplemented command')) unimplemented.push(message.text());
  });

  await page.goto('/');
  await page.getByText('Google Cloud billing threshold reached', { exact: true }).first().click();
  await page.keyboard.press('ControlOrMeta+k');
  await page.getByLabel('Search term').fill('Invoice');
  await page.keyboard.press('Escape');
  await page.getByRole('searchbox', { name: 'Search this list' }).fill('Invoice');
  await expect(page.getByRole('region', { name: 'Search results' })).toBeVisible();
  await page.goto('/outbox');
  await page.goto('/drafts');

  expect(unimplemented).toEqual([]);
});

test('discards a failed move from the outbox', async ({ page }) => {
  await page.goto('/outbox?mockOutbox=failed');
  const move = page.getByRole('listitem').filter({ hasText: 'Project archive' });
  await move.click();
  await expect(page.getByText('Discard stops retrying this move and returns the conversation to its last confirmed folder. It does not delete any email.')).toBeVisible();
  await move.getByRole('button', { name: 'Discard', exact: true }).click();
  await expect(move).toHaveCount(0);
  await expect(page.getByText('Project archive', { exact: true })).toHaveCount(0);
});

test('opening a scheduled draft cancels sending before editing', async ({ page }) => {
  await page.goto('/drafts');
  const scheduled = page.getByRole('listitem').filter({ hasText: 'Wochenrückblick KW 31' });
  await scheduled.locator('.row__open').dblclick();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  await expect(composer).toBeVisible({ timeout: 30_000 });
  // The live region repeats the toast for screen readers; assert the visible toast.
  await expect(page.locator('.toast__message').filter({ hasText: 'Sending was cancelled so you can edit this draft. Choose Send later again to schedule the revised message.' })).toBeVisible();
  const queued = await page.evaluate(async () => {
    const modulePath = '/src/services/backend/outbox.ts';
    const { backendListOutbox } = await import(modulePath);
    return (await backendListOutbox()).some((item: { id: string }) => item.id === 'ob-scheduled');
  });
  expect(queued).toBe(false);
});


test('requires an explicit opt-in for third-party contact pictures and remembers it', async ({ page }) => {
  // Settings is a dialog over the mail: a reload lands in the mail, so each
  // check opens the section again from its link.
  const consent = page.getByRole('switch', { name: 'Allow third-party contact pictures' });
  // A cold dev server serves the lazy section behind the idle prefetch; on CI that took over 5 s.
  const openSection = async () => {
    await page.goto('/settings?section=contacts');
    await expect(consent).toBeVisible({ timeout: 30_000 });
  };
  await openSection();
  await expect(consent).not.toBeChecked();
  await expect(page.getByText(/share address hashes with Gravatar and sender domains with Google and Cloudflare/)).toBeVisible();
  await page.getByText("Allow third-party contact pictures", { exact: true }).click();
  await expect(consent).toBeChecked();
  await openSection();
  await expect(consent).toBeChecked();
  await page.getByText("Allow third-party contact pictures", { exact: true }).click();
  await expect(consent).not.toBeChecked();
  await openSection();
  await expect(consent).not.toBeChecked();
});

test('normalizes localized reply chains for display while retaining reply spelling', async ({ page }) => {
  await page.route(/\/src\/data\/mock\.ts(?:\?.*)?$/, async (route) => {
    const response = await route.fetch();
    const body = (await response.text()).replace(
      /subject: (['"])(?:Re: )?Staging login 500 after deployment\1/g,
      'subject: "SV: Odp: Antw: Staging login 500 after deployment"',
    );
    await route.fulfill({ response, body });
  });
  await page.reload();
  await expect(page.getByRole('heading', { name: 'Staging login 500 after deployment', exact: true })).toBeVisible();
  await discardActiveDraft(page);
  await page.locator('.reply-bar').getByRole('button', { name: /^Reply to / }).click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  await composer.getByTestId('compose-addressing').click();
  await expect(composer.getByLabel('Subject', { exact: true }))
    .toHaveValue('SV: Staging login 500 after deployment');
});

// #164: Settings had no filter, and Esc did nothing there on the desktop.
test('filters Settings from the keyboard and leaves them with Escape', async ({ page }) => {
  await page.getByRole('button', { name: 'Settings' }).click();
  const settings = page.getByRole('dialog', { name: 'Settings' });
  await expect(settings).toBeVisible();
  const nav = settings.getByRole('navigation', { name: 'Settings' });
  // The URL changes before the lazy settings view mounts and claims `/`.
  const filter = nav.getByRole('searchbox', { name: 'Filter settings' });
  await expect(filter).toBeVisible();

  await page.keyboard.press('/');
  await expect(filter).toBeFocused();
  await page.keyboard.type('undo');
  await expect(nav.getByRole('button', { name: /^Composing/ })).toBeVisible();
  await expect(nav.getByRole('button', { name: /^Swipe gestures/ })).toHaveCount(0);
  await page.keyboard.press('Enter');
  await expect(nav.getByRole('button', { name: /^Composing/ })).toHaveAttribute('aria-current', 'page');

  // The first Escape empties the filter, the second leaves Settings.
  await page.keyboard.press('Escape');
  await expect(nav.getByRole('button', { name: /^Swipe gestures/ })).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(settings).toHaveCount(0);
});

/** Whether the centre of `locator` is the element itself, not something on top of it. */
async function isUncovered(locator: Locator) {
  return locator.evaluate((element) => {
    const rect = element.getBoundingClientRect();
    return element.contains(document.elementFromPoint(rect.left + rect.width / 2, rect.top + rect.height / 2));
  });
}

/**
 * `?mockOutbox=failed` starts with two error toasts (a failed move, a failed
 * send). The stack sat in the corner where the reply bar and the composer's
 * send row end, and at 900x700 it took the click meant for Send.
 */
test('keeps error toasts off the draft card and the send button', async ({ page }) => {
  await page.goto('/?mockOutbox=failed');
  await expect(page.locator('.toast--error').first()).toBeVisible();
  // Queue failures announce themselves for seven seconds. Keep them up until
  // the composer has opened, so its send row is checked against them.
  await page.evaluate(async () => {
    const modulePath = '/src/composables/useToast.ts';
    const { useToast } = await import(modulePath) as { useToast: () => { state: { toasts: { expiresAt: number }[] } } };
    for (const item of useToast().state.toasts) item.expiresAt = Date.now() + 60_000;
  });
  // The active thread carries an unsent draft, shown in full as its card.
  const resume = page.locator('.draft-card').getByRole('button', { name: 'Continue editing', exact: true });
  await resume.scrollIntoViewIfNeeded();
  await expect.poll(() => isUncovered(resume)).toBe(true);

  await page.setViewportSize({ width: 900, height: 700 });
  await page.getByText('Staging login 500 after deployment', { exact: true }).first().click();
  await resume.scrollIntoViewIfNeeded();
  // The card ends the reader in the stack's corner here; the card must win.
  await expect.poll(() => isUncovered(resume)).toBe(true);
  await resume.click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  await expect(page.locator('.toast--error').first()).toBeVisible();
  const send = composer.getByRole('button', { name: 'Send', exact: true });
  await expect.poll(() => isUncovered(send)).toBe(true);
});

test('keeps error toasts off the reply bar of a thread without a draft', async ({ page }) => {
  await page.goto('/thread/th-2?mockOutbox=failed');
  await expect(page.locator('.toast--error').first()).toBeVisible();
  await expect.poll(() => isUncovered(page.locator('.reply-bar').getByRole('button', { name: /^Reply to / }))).toBe(true);
});

/**
 * A thread with an unsent draft shows that draft once, in full: its card
 * under the messages it answers, with addressee, subject and body, and no
 * reply bar under it offering the same draft again. `r` goes back into the
 * draft instead of starting a second reply beside it.
 */
test('shows an unsent draft once, in full, and resumes it with r', async ({ page }) => {
  const card = page.locator('.draft-card');
  await expect(card).toHaveCount(1);
  await expect(card).toContainText('Der OAuth-Fix ist auf Staging.');
  await expect(card.locator('.draft-card__subject')).toHaveText('Re: Staging login 500 after deployment');
  await expect(card.getByRole('button', { name: 'Continue your draft to Sarah Kim', exact: true })).toBeVisible();
  await expect(page.locator('.reply-bar')).toHaveCount(0);
  await expect(page.locator('.thread-toolbar').getByRole('button', { name: 'Reply', exact: true })).toHaveCount(0);

  await page.locator('.thread-reading-column h1').click();
  await page.keyboard.press('r');
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  await expect(composer).toBeVisible();
  await expect(composer).toContainText('Der OAuth-Fix ist auf Staging.');
});

/**
 * The reader is one column: the avatars stand on its left edge, and the
 * draft card, the reply bar and the toolbar's first button keep to the same
 * line. The bar used to hang into the gutter, wider than the
 * messages above it.
 */
test('keeps the draft card, the reply bar and the toolbar on the reading column', async ({ page }) => {
  const column = await page.locator('.thread-reading-column').boundingBox();
  const sent = await page.locator('.message-surface .message-header').first().boundingBox();
  const draft = await page.locator('.draft-card').boundingBox();
  const done = await page.locator('.thread-toolbar__done').boundingBox();
  if (!column || !sent || !draft || !done) throw new Error('reader not laid out');

  expect(Math.abs(sent.x - column.x)).toBeLessThanOrEqual(1);
  expect(Math.abs(draft.x - column.x)).toBeLessThanOrEqual(1);
  expect(Math.abs(draft.x + draft.width - (column.x + column.width))).toBeLessThanOrEqual(1);
  expect(Math.abs(done.x - column.x)).toBeLessThanOrEqual(1);

  await page.goto('/thread/th-2');
  const plainColumn = await page.locator('.thread-reading-column').boundingBox();
  const bar = await page.locator('.reply-bar').boundingBox();
  if (!plainColumn || !bar) throw new Error('reply bar not laid out');
  expect(Math.abs(bar.x - plainColumn.x)).toBeLessThanOrEqual(1);
  expect(Math.abs(bar.x + bar.width - (plainColumn.x + plainColumn.width))).toBeLessThanOrEqual(1);
});

/**
 * Each section shares a grid row with its neighbour. With the default
 * `align-content` the taller column's surplus went to the shorter section's
 * heading track: "Mailbox focused" showed its title and, 300px further down
 * and out of view, its list.
 */
test('puts every shortcut list right under its heading', async ({ page }) => {
  await page.keyboard.press('?');
  const sections = page.locator('.groups > section');
  await expect(sections.first()).toBeVisible();

  const layout = await sections.evaluateAll((nodes) => nodes.map((node) => {
    const heading = node.querySelector('h4')!.getBoundingClientRect();
    const list = node.querySelector('ul')!.getBoundingClientRect();
    return {
      title: node.querySelector('h4')!.textContent ?? '',
      heading: heading.height,
      gap: list.top - heading.bottom,
    };
  }));

  expect(layout.length).toBeGreaterThan(3);
  for (const { title, heading, gap } of layout) {
    expect(heading, title).toBeLessThan(40);
    expect(gap, title).toBeLessThan(16);
  }
});

