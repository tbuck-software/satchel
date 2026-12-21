import type { Locator, Page } from '@playwright/test';
import { expect, test } from './mock-contract.fixture';

test.use({ deviceScaleFactor: 2 });

for (const theme of ['dark', 'light'] as const) {
  for (const viewport of [{ width: 1440, height: 900 }, { width: 1100, height: 700 }]) {
    for (const mode of ['new', 'reply'] as const) {
      test(`${mode} docks bottom-right, ${theme}, ${viewport.width}x${viewport.height}`, async ({ page }, testInfo) => {
        await page.setViewportSize(viewport);
        await page.addInitScript((value) => localStorage.setItem('satchel.theme', value), theme);
        await page.goto('/?mockSignatures=1');
        await expect(page.getByText('Staging login 500 after deployment', { exact: true }).first()).toBeVisible();
        if (mode === 'new') await page.getByRole('button', { name: 'New message', exact: true }).click();
        else {
          // The fixture thread carries an unsent draft, and Reply resumes it.
          // Discard it first so this checks a fresh reply's layout.
          await page.locator('.reply-bar').getByRole('button', { name: 'Discard this draft', exact: true }).click();
          await page.getByRole('button', { name: 'Reply', exact: true }).first().click();
        }
        const composer = page.getByRole('dialog', { name: 'Compose email' });
        // The cold dev server transforms the lazy composer and editor after the click.
        await expect(composer).toBeVisible({ timeout: 30_000 });
        const writer = composer.locator('.ProseMirror').first();
        await writer.fill(mode === 'new' ? 'Hi Ada,\n\nThe release is ready for review.' : 'Thanks for the update. I will review the deployment today.');
        if (mode === 'new') {
          const recipient = composer.locator('.recipient-row input').first();
          await recipient.fill('ada@example.com');
          await recipient.press('Enter');
        }
        // Toasts expire on their own meanwhile, so a list taken up front goes
        // stale: dismiss whichever is still up until none is.
        const dismiss = page.getByRole('button', { name: 'Dismiss message', exact: true });
        await expect(async () => {
          if (await dismiss.count()) await dismiss.first().click({ timeout: 1_000 });
          await expect(dismiss).toHaveCount(0, { timeout: 0 });
        }).toPass();
        const signature = composer.locator('[data-composer-signature]');
        await expect(signature).toContainText('Kind regards');
        await expect.poll(async () => {
          const box = await composer.boundingBox();
          return box && Math.round(viewport.width - box.x - box.width);
        }).toBe(18);
        await expect.poll(async () => {
          const box = (await composer.boundingBox())!;
          return Math.round(viewport.height - box.y - box.height);
        }).toBe(18);
        await expect.poll(async () => (await composer.boundingBox())!.width).toBeCloseTo(620, 3);
        await expect.poll(async () => (await composer.boundingBox())!.height).toBeCloseTo(540, 3);
        if (mode === 'reply') {
          const history = composer.locator('[data-composer-history]');
          await expect(history).toContainText(/On .+ wrote:/);
          await expect(history.locator('p').first()).not.toContainText(/\d{1,2}:\d{2}:\d{2}/);
          const order = await composer.locator('.body').evaluate((body) => Array.from(body.children).map((element) => element.hasAttribute('data-composer-signature') ? 'signature' : element.hasAttribute('data-composer-history') ? 'history' : 'writing'));
          expect(order.slice(0, 3)).toEqual(['writing', 'signature', 'history']);
          const writerBox = (await writer.boundingBox())!;
          const signatureBox = (await signature.boundingBox())!;
          const historyBox = (await history.boundingBox())!;
          expect(writerBox.y + writerBox.height).toBeLessThanOrEqual(signatureBox.y);
          expect(signatureBox.y - writerBox.y - writerBox.height).toBeLessThan(32);
          expect(signatureBox.y + signatureBox.height).toBeLessThanOrEqual(historyBox.y);
        }
        const send = composer.getByRole('button', { name: 'Send', exact: true });
        const later = composer.getByRole('button', { name: 'Send later…', exact: true });
        await expect(send).toBeEnabled();
        await expect(later).toBeEnabled();
        const signatureBox = (await signature.boundingBox())!;
        const sendBox = (await send.boundingBox())!;
        expect(signatureBox.y + signatureBox.height).toBeLessThanOrEqual(sendBox.y);
        const box = (await composer.boundingBox())!;
        expect(sendBox.y + sendBox.height).toBeLessThan(box.y + box.height);
        await page.screenshot({ path: testInfo.outputPath(`${mode}-${theme}-${viewport.width}x${viewport.height}@2x.png`) });
        await send.focus();
        await page.keyboard.press('Tab');
        await expect(later).toBeFocused();
        await page.keyboard.press('Enter');
        const picker = page.getByRole('menu', { name: 'Send later…', exact: true });
        await expect(picker).toBeVisible();
        await expect(picker).toHaveCSS('opacity', '1');
        await expect(picker).toHaveClass('context-menu');
        await expect(later).toHaveAttribute('aria-haspopup', 'menu');
        const options = picker.getByRole('menuitem');
        await expect(options).toHaveCount(4);
        await expect(options.first()).toBeFocused();
        await expect.poll(async () => {
          const menuBox = (await picker.boundingBox())!;
          const triggerBox = (await later.boundingBox())!;
          return Math.abs(menuBox.y + menuBox.height - triggerBox.y);
        }).toBeLessThan(32);
        await page.keyboard.press('ArrowDown');
        await expect(options.nth(1)).toBeFocused();
        await page.keyboard.press('ArrowUp');
        await expect(options.first()).toBeFocused();
        await expect(later).toHaveAttribute('aria-expanded', 'true');
        await page.screenshot({ path: testInfo.outputPath(`${mode}-send-later-${theme}-${viewport.width}x${viewport.height}@2x.png`) });
        await page.keyboard.press('Escape');
        await expect(picker).toHaveCount(0);
        await expect(later).toBeFocused();
        await expect(later).toHaveAttribute('aria-expanded', 'false');
        await later.press('ArrowDown');
        await expect(picker).toBeVisible();
        await page.keyboard.press('End');
        await page.keyboard.press('Enter');
        const custom = page.getByRole('dialog', { name: 'Send later…', exact: true });
        await expect(custom).toBeVisible();
        await expect(custom.locator('input')).toHaveAttribute('step', '60');
        await page.keyboard.press('Escape');
        await expect(custom).toHaveCount(0);
        await expect(later).toBeFocused();
        await later.press('ArrowDown');
        await expect(options.first()).toBeFocused();
        await page.keyboard.press('Enter');
        await expect(picker).toHaveCount(0);
        await expect(composer.locator('.schedule-info')).toContainText('Scheduled');
        await expect(composer.locator('.split-button__primary')).toContainText('Schedule');
      });
    }
  }
}

for (const variant of ['untouched', 'blank editor change', 'changed subject', 'written reply', 'attachment only'] as const) {
  test(`fresh reply: ${variant} closes with the right draft state`, async ({ page }) => {
    if (variant === 'untouched' || variant === 'blank editor change') await page.clock.install();
    await page.goto('/?mockSignatures=1');
    await page.locator('.reply-bar').getByRole('button', { name: 'Discard this draft', exact: true }).click();
    await expect(page.locator('.reply-bar__frame--draft')).toHaveCount(0);
    await page.getByRole('button', { name: 'Reply', exact: true }).first().click();
    const composer = page.getByRole('dialog', { name: 'Compose email' });
    const writer = composer.locator('.ProseMirror').first();
    await expect(composer.locator('[data-composer-signature]')).toContainText('Kind regards');
    await expect(composer.locator('[data-composer-history]')).toContainText(/On .+ wrote:/);
    await expect(writer).toHaveText('');
    await expect(composer.getByRole('button', { name: 'Send', exact: true })).toBeEnabled();
    const listDrafts = () => page.evaluate(async (mockModule) => {
      const backend = await import(mockModule) as { sendCommand: (command: string) => Promise<Array<{ id: string }>> };
      return (await backend.sendCommand('list_drafts')).map((draft) => draft.id);
    }, '/src/services/backend/mock.ts');
    const before = await listDrafts();
    if (variant === 'blank editor change') {
      await writer.press('Enter');
      await writer.press('Space');
      await expect(writer.locator('p')).toHaveCount(2);
    }
    if (variant === 'changed subject') {
      await composer.getByTestId('compose-addressing').click();
      await composer.getByRole('textbox', { name: 'Subject', exact: true }).fill('Re: Corrected subject');
    }
    if (variant === 'written reply') await writer.fill('An actual reply.');
    if (variant === 'attachment only') {
      await composer.locator('input[type="file"]').setInputFiles({
        name: 'details.txt', mimeType: 'text/plain', buffer: Buffer.from('Reply attachment'),
      });
      await expect(composer.getByText('details.txt', { exact: true })).toBeVisible();
    }
    if (variant === 'untouched' || variant === 'blank editor change') {
      await page.clock.fastForward(10_200);
      expect(await listDrafts()).toEqual(before);
    }
    await composer.getByRole('button', { name: 'Close composer' }).click();
    await expect(composer).toHaveCount(0);
    if (variant === 'untouched' || variant === 'blank editor change') {
      await expect(page.locator('.reply-bar__frame--draft')).toHaveCount(0);
      await expect(page.getByText('Saved as draft.', { exact: true })).toHaveCount(0);
      expect(await listDrafts()).toEqual(before);
    } else {
      const reopen = page.locator('.toast__action').filter({ hasText: 'Continue editing' }).last();
      const saved = await listDrafts();
      expect(saved).toHaveLength(before.length + 1);
      await reopen.click();
      if (variant === 'changed subject') {
        await composer.getByTestId('compose-addressing').click();
        await expect(composer.getByRole('textbox', { name: 'Subject', exact: true })).toHaveValue('Re: Corrected subject');
      }
      if (variant === 'written reply') await expect(writer).toHaveText('An actual reply.');
      if (variant === 'attachment only') await expect(composer.getByText('details.txt', { exact: true })).toBeVisible();
      await composer.getByRole('button', { name: 'Close composer' }).click();
      expect(await listDrafts()).toEqual(saved);
    }
  });
}

test('signature switches in place and survives saving and reopening a reply draft', async ({ page }) => {
  await page.goto('/?mockSignatures=1');
  // Reply resumes the fixture thread's unsent draft; start from a fresh reply.
  await page.locator('.reply-bar').getByRole('button', { name: 'Discard this draft', exact: true }).click();
  await page.getByRole('button', { name: 'Reply', exact: true }).first().click();
  let composer = page.getByRole('dialog', { name: 'Compose email' });
  await composer.locator('.ProseMirror').first().fill('My answer for the saved draft.');
  await expect(composer.locator('[data-composer-signature]')).toContainText('Kind regards');
  await composer.getByRole('button', { name: 'Default', exact: true }).click();
  await page.getByRole('menuitemradio', { name: 'Brief', exact: true }).click();
  await expect(composer.locator('[data-composer-signature]')).toContainText('Thanks,');
  await expect(composer.locator('[data-composer-signature]')).not.toContainText('Kind regards');
  await composer.getByRole('button', { name: 'Close composer' }).click();
  await expect(composer).toHaveCount(0);
  await page.keyboard.press('g');
  await page.keyboard.press('d');
  await page.getByRole('listitem').filter({ hasText: 'My answer for the saved draft.' }).locator('.row__open').dblclick();
  composer = page.getByRole('dialog', { name: 'Compose email' });
  await expect(composer.locator('.ProseMirror').first()).toHaveText('My answer for the saved draft.');
  await expect(composer.locator('[data-composer-signature]')).toContainText('Thanks,');
  await expect(composer.locator('[data-composer-history]')).toContainText(/On .+ wrote:/);
});

test('editable composer lines stay close to the text height', async ({ page }) => {
  // WebKit on macOS draws the caret over the whole line box, not the glyphs:
  // at 1.68 it stood half a line taller than the letters. Linux WebKit and
  // Chromium draw it at font height, so the line box is the part to check.
  await page.goto('/');
  await page.locator('.reply-bar').getByRole('button', { name: 'Discard this draft', exact: true }).click();
  await page.getByRole('button', { name: 'Reply', exact: true }).first().click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  const writer = composer.locator('.ProseMirror').first();
  await writer.fill('One line.');
  // The reply's quote waits folded until it is opened.
  await composer.getByTestId('compose-history-toggle').click();
  for (const editor of [writer, composer.locator('[data-composer-history] .ProseMirror')]) {
    const ratio = await editor.locator('p').first().evaluate((line) =>
      line.getBoundingClientRect().height / parseFloat(getComputedStyle(line).fontSize));
    expect(ratio).toBeLessThanOrEqual(1.4);
  }
});

test('lists in the composer show their markers', async ({ page }) => {
  // Tailwind's preflight sets `list-style: none` on every ul/ol in the app.
  await page.goto('/');
  await page.getByRole('button', { name: 'New message', exact: true }).click();
  const writer = page.getByRole('dialog', { name: 'Compose email' }).locator('.ProseMirror').first();
  await writer.click();
  await page.keyboard.type('- Tenant-ID');
  await page.keyboard.press('Enter');
  await page.keyboard.press('Enter');
  await page.keyboard.type('1. Client-ID');
  await expect(writer.locator('ul')).toHaveCSS('list-style-type', 'disc');
  await expect(writer.locator('ol')).toHaveCSS('list-style-type', 'decimal');
});

test('a draft sent or discarded elsewhere still lets the composer close', async ({ page }) => {
  await page.goto('/');
  await page.getByRole('button', { name: 'New message', exact: true }).click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  const recipient = composer.locator('.recipient-row input').first();
  await recipient.fill('ada@example.com');
  await recipient.press('Enter');
  await composer.locator('.ProseMirror').first().fill('First version.');
  // Saved and reopened, the editor holds the draft's id and revision.
  await composer.getByRole('button', { name: 'Close composer' }).click();
  await page.locator('.toast__action').filter({ hasText: 'Continue editing' }).click();
  await expect(composer.locator('.ProseMirror').first()).toHaveText('First version.');
  // Another window or app sends the draft; this editor still holds it.
  await page.evaluate(async (mockModule) => {
    type Mock = { sendCommand: (command: string, payload?: Record<string, unknown>) => Promise<unknown> };
    const backend = await import(/* @vite-ignore */ mockModule) as Mock;
    const drafts = await backend.sendCommand('list_drafts') as { id: string }[];
    for (const draft of drafts) await backend.sendCommand('delete_draft', { id: draft.id });
  }, '/src/services/backend/mock.ts');
  await composer.locator('.ProseMirror').first().fill('Written after the draft went away.');

  await composer.getByRole('button', { name: 'Close composer' }).click();
  const question = page.getByRole('dialog', { name: 'Close without saving?' });
  await expect(question).toBeVisible();
  await question.getByRole('button', { name: 'Cancel' }).click();
  await expect(composer).toBeVisible();

  // The banner's way out sits inside the composer, not past its edge.
  const composerBox = (await composer.boundingBox())!;
  for (const name of ['Save as new draft', 'Discard my changes']) {
    const box = (await composer.getByRole('button', { name, exact: true }).boundingBox())!;
    expect(box.x + box.width).toBeLessThanOrEqual(composerBox.x + composerBox.width);
  }

  await composer.getByRole('button', { name: 'Close composer' }).click();
  await question.getByRole('button', { name: 'Close without saving' }).click();
  await expect(composer).toHaveCount(0);
});

test('sending a stale draft asks the editor to resolve the conflict', async ({ page }) => {
  await page.goto('/');
  await page.locator('.reply-bar').getByRole('button', { name: /^Continue your draft to / }).click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  const send = composer.getByRole('button', { name: 'Send', exact: true });
  await expect(send).toBeEnabled({ timeout: 20_000 });
  await page.evaluate(async (mockModule) => {
    const backend = await import(mockModule) as { sendCommand: (command: string, payload: { id: string }) => Promise<unknown> };
    await backend.sendCommand('delete_draft', { id: 'dr-offer' });
  }, '/src/services/backend/mock.ts');
  await send.click();

  await expect(composer.getByRole('alert')).toContainText('Draft not saved');
  await expect(composer.getByRole('button', { name: 'Save as new draft' })).toBeVisible();
  await expect(send).toBeDisabled();
});

test('closing an untouched notification reply preserves the typed response', async ({ page }) => {
  await page.goto('/');
  await page.locator('.reply-bar').getByRole('button', { name: 'Discard this draft', exact: true }).click();
  await expect(page.locator('.reply-bar__frame--draft')).toHaveCount(0);
  const response = 'A reply already typed in a notification.';
  await page.evaluate(async (body) => {
    const storePath = '/src/stores/composer.ts';
    const composer = await import(storePath) as {
      useComposerStore(): {
        open(input: { mode: 'new'; body: string; unsavedContent: boolean }): Promise<boolean>;
      };
    };
    await composer.useComposerStore().open({
      mode: 'new', body, unsavedContent: true,
    });
  }, response);

  const composer = page.getByRole('dialog', { name: 'Compose email' });
  await expect(composer.locator('.ProseMirror').first()).toHaveText(response);
  await composer.getByRole('button', { name: 'Close composer' }).click();
  await expect(composer).toHaveCount(0);

  await page.getByRole('button', { name: 'Continue editing', exact: true }).click();
  await expect(composer.locator('.ProseMirror').first()).toHaveText(response);
});

test('closing immediately after clearing a saved draft keeps it empty', async ({ page }) => {
  await page.goto('/');
  await page.getByRole('button', { name: 'New message', exact: true }).click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  const subject = composer.getByRole('textbox', { name: 'Subject', exact: true });
  const close = composer.getByRole('button', { name: 'Close composer' });
  const reopen = page.locator('.toast__action').filter({ hasText: 'Continue editing' }).last();
  const listDrafts = () => page.evaluate(async (mockModule) => {
    const backend = await import(mockModule) as { sendCommand: (command: string) => Promise<Array<{ id: string; subject: string }>> };
    return backend.sendCommand('list_drafts');
  }, '/src/services/backend/mock.ts');
  await subject.fill('Subject-only draft');
  await close.click();
  await reopen.click();
  await expect(subject).toHaveValue('Subject-only draft');
  const draft = (await listDrafts()).find(entry => entry.subject === 'Subject-only draft');
  expect(draft).toBeDefined();

  await subject.fill('');
  await close.click();
  await expect(composer).toHaveCount(0);
  await expect.poll(async () => (await listDrafts()).find(entry => entry.id === draft?.id)?.subject).toBe('');
});

test('phone ComposeFab opens a full-screen composer and returns to the mailbox', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto('/?mockSignatures=1');
  await page.locator('.fab').click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  await expect(composer).toBeVisible();
  const box = (await composer.boundingBox())!;
  expect(box).toMatchObject({ x: 0, width: 390 });
  expect(Math.round(box.y + box.height)).toBe(844);
  // Fresh failure receipts reserve a lane above the full-screen composer.
  for (const toast of await page.locator('.toast').all()) {
    const receipt = (await toast.boundingBox())!;
    expect(receipt.y + receipt.height).toBeLessThanOrEqual(box.y);
  }
  await expect(composer.getByRole('button', { name: 'Maximise composer' })).toHaveCount(0);
  await composer.getByRole('button', { name: 'Back', exact: true }).click();
  await expect(composer).toHaveCount(0);
  await expect(page.locator('.fab')).toBeVisible();
});

test('phone composer scrolls fields and body as one column and keeps the typed line above Send', async ({ page }) => {
  await page.setViewportSize({ width: 393, height: 852 });
  await page.goto('/?mockSignatures=1&mockOutbox=0');
  await page.locator('.fab').click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  await expect(composer).toBeVisible();
  // Cc and Bcc fold under To; From sits in the navigation bar beside Send.
  const summary = composer.getByRole('button', { name: 'Cc/Bcc', exact: true });
  const bar = composer.locator('.composer-chrome');
  await expect(bar.getByRole('combobox', { name: 'Sender' })).toHaveValue(/tom@satchel\.dev$/);
  await expect(bar.getByRole('button', { name: 'Send', exact: true })).toBeVisible();
  await expect(composer.locator('.footer').getByRole('button', { name: 'Send', exact: true })).toHaveCount(0);
  await expect(summary).toBeVisible();
  const fold = composer.getByTestId('compose-fold');
  expect((await fold.boundingBox())?.height).toBe(0);
  // What keyboardInset does when iOS raises the keyboard.
  await page.evaluate(() => {
    document.documentElement.style.setProperty('--satchel-safe-area-bottom', '336px');
    document.documentElement.style.setProperty('--satchel-keyboard-inset', '336px');
  });
  const editor = composer.locator('.ProseMirror').first();
  await editor.click();
  for (let line = 1; line <= 14; line += 1) {
    await page.keyboard.type(`Line ${line}: what changed in this release and why it matters.`);
    await page.keyboard.press('Enter');
  }
  await page.keyboard.type('The line being typed');
  const column = composer.getByTestId('compose-scroll');
  const footer = (await composer.locator('.footer').boundingBox())!;
  await expect.poll(async () => {
    const line = (await editor.locator('p').last().boundingBox())!;
    return line.y + line.height <= footer.y;
  }).toBe(true);
  // The fields went up with the text instead of staying pinned over it.
  const toRow = (await composer.locator('.recipient-row').boundingBox())!;
  const columnBox = (await column.boundingBox())!;
  expect(toRow.y + toRow.height).toBeLessThanOrEqual(columnBox.y);
  // ...and come back on scrolling up.
  await column.evaluate((element) => element.scrollTo(0, 0));
  await expect(composer.locator('.recipient-row')).toBeInViewport();
  await summary.click();
  await expect(composer.getByRole('combobox', { name: 'Cc', exact: true })).toBeFocused();
  await expect.poll(async () => (await fold.boundingBox())?.height ?? 0).toBeGreaterThan(50);
  await expect(composer.getByRole('combobox', { name: 'Bcc', exact: true })).toBeInViewport();
});

test.describe('touch format bar', () => {
  test.use({ isMobile: true, hasTouch: true, viewport: { width: 393, height: 852 } });

  test('rides on the keyboard only while it is up and moves the send row aside', async ({ page }, testInfo) => {
    await page.goto('/?mockSignatures=1&mockOutbox=0');
    await page.locator('.fab').tap();
    const composer = page.getByRole('dialog', { name: 'Compose email' });
    const editor = composer.locator('.ProseMirror').first();
    const footer = composer.locator('.footer');
    const bar = page.getByRole('toolbar', { name: 'Writing tools' });
    // Focus alone, without a keyboard (a hardware one, or not up yet): no bar
    // stuck under Send.
    await editor.tap();
    await expect(editor).toBeFocused();
    await expect(bar).toHaveCount(0);
    await expect(footer).toBeVisible();

    // Android shrinks the page for the keyboard (interactive-widget=resizes-content).
    await page.setViewportSize({ width: 393, height: 516 });
    await expect(bar).toBeVisible();
    await expect(footer).toBeHidden();
    // Send stays in reach: it lives in the navigation bar, not the footer.
    await expect(composer.locator('.composer-chrome').getByRole('button', { name: 'Send', exact: true })).toBeInViewport();
    const barBox = (await bar.boundingBox())!;
    // On the keyboard's top edge. Headless WebKit lays a fixed bottom: 0 out
    // a few pixels short of a viewport it was just resized to.
    expect(516 - (barBox.y + barBox.height)).toBeGreaterThanOrEqual(0);
    expect(516 - (barBox.y + barBox.height)).toBeLessThanOrEqual(8);
    for (const button of await bar.getByRole('button').all()) {
      const box = (await button.boundingBox())!;
      expect(Math.min(box.width, box.height)).toBeGreaterThanOrEqual(44);
    }
    await page.screenshot({ path: testInfo.outputPath('keyboard-up.png') });

    // The footer's tools come along; the formats wait behind "Aa".
    await expect(bar.getByRole('button', { name: 'Attach file' })).toBeVisible();
    await expect(bar.getByRole('button', { name: 'More options' })).toBeVisible();
    await expect(bar.getByRole('button', { name: 'Bold' })).toHaveCount(0);
    const formats = bar.getByRole('button', { name: 'Format text' });
    await formats.tap();
    await expect(formats).toHaveAttribute('aria-pressed', 'true');
    await expect(bar.getByRole('button', { name: 'Attach file' })).toHaveCount(0);
    await expect(editor).toBeFocused();

    // A tap formats without taking the focus, so the keyboard stays.
    await bar.getByRole('button', { name: 'Bold' }).tap();
    await expect(editor).toBeFocused();
    await page.keyboard.type('Ship it');
    await expect(editor.locator('strong')).toHaveText('Ship it');
    await expect(bar.getByRole('button', { name: 'Bold' })).toHaveAttribute('aria-pressed', 'true');
    // The line being typed stays clear of the bar.
    await expect.poll(async () => {
      const line = (await editor.locator('p').first().boundingBox())!;
      return line.y + line.height <= barBox.y;
    }).toBe(true);

    // Back gesture: the keyboard goes, the focus stays.
    await page.setViewportSize({ width: 393, height: 852 });
    await expect(bar).toHaveCount(0);
    await expect(footer).toBeVisible();
    await expect(editor).toBeFocused();
    await page.screenshot({ path: testInfo.outputPath('keyboard-down.png') });

    // Tapping into the text brings the keyboard and the bar back.
    await page.setViewportSize({ width: 393, height: 516 });
    await expect(bar).toBeVisible();
    await expect(footer).toBeHidden();

    // More leaves the text: the keyboard goes and the options open over the
    // footer that comes back.
    await bar.getByRole('button', { name: 'More options' }).tap();
    await page.setViewportSize({ width: 393, height: 852 });
    await expect(bar).toHaveCount(0);
    await expect(footer).toBeVisible();
    await expect(footer.locator('.advanced-panel')).toBeVisible();
  });

  test('stays down for fields that are not the editor', async ({ page }) => {
    await page.goto('/?mockSignatures=1&mockOutbox=0');
    await page.locator('.fab').tap();
    const composer = page.getByRole('dialog', { name: 'Compose email' });
    await composer.getByRole('textbox', { name: 'Subject', exact: true }).tap();
    await page.setViewportSize({ width: 393, height: 516 });
    // The keyboard is up, so the tab bar would step aside; the send row stays.
    await expect(page.locator('html')).not.toHaveClass(/is-writing/);
    await expect(page.getByRole('toolbar', { name: 'Writing tools' })).toHaveCount(0);
    await expect(composer.locator('.footer')).toBeVisible();
  });
});

test('a mouse formats from the bubble over a selection, never from a bar', async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto('/?mockSignatures=1');
  await page.getByRole('button', { name: 'New message', exact: true }).click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  const editor = composer.locator('.ProseMirror').first();
  await editor.click();
  await page.keyboard.type('Select me');
  await page.setViewportSize({ width: 1440, height: 500 });
  await page.keyboard.press('ControlOrMeta+A');
  await expect(composer.locator('.selection-toolbar')).toBeVisible();
  await expect(page.getByRole('toolbar', { name: 'Writing tools' })).toHaveCount(0);
});

test('phone composer options stay reachable above the keyboard on a short screen', async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 568 });
  await page.goto('/?mockSignatures=1&mockOutbox=0');
  await page.locator('.fab').click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  await expect(composer.locator('.compose--phone')).toBeVisible();

  await page.evaluate(() => {
    document.documentElement.style.setProperty('--satchel-safe-area-bottom', '270px');
    document.documentElement.style.setProperty('--satchel-keyboard-inset', '270px');
  });
  const footer = composer.locator('.footer');
  await footer.locator('summary.more-summary').click();
  const panel = footer.locator('.advanced-panel');
  const date = panel.locator('.follow-input');
  await expect.poll(async () => {
    const bounds = (await panel.boundingBox())!;
    const content = (await composer.locator('.compose--phone').boundingBox())!;
    const dock = (await footer.boundingBox())!;
    const dateBounds = (await date.boundingBox())!;
    return bounds.y >= content.y && bounds.y + bounds.height <= dock.y
      && dateBounds.x + dateBounds.width < bounds.x + bounds.width;
  }).toBe(true);
  await expect(panel).toHaveCSS('overflow-y', 'auto');
  await expect(panel.locator('.panel-row').first()).toBeInViewport();
  await panel.evaluate((element) => { element.scrollTop = element.scrollHeight; });
  await expect(panel.locator('.panel-row').last()).toBeInViewport();
});

test('drag, resize, maximize and reopen keep the composer inside the window', async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto('/?mockSignatures=1');
  await expect(page.getByText('Staging login 500 after deployment', { exact: true }).first()).toBeVisible();
  await page.getByRole('button', { name: 'New message', exact: true }).click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  await expect(composer).toBeVisible();
  // Docking runs after the first layout; measure once the window has settled
  // against the bottom-right corner, not while it is still at its first frame.
  await expect.poll(async () => {
    const box = (await composer.boundingBox())!;
    return Math.round(1440 - box.x - box.width);
  }).toBeLessThan(40);
  await composer.locator('.ProseMirror').first().fill('Hi Ada,\n\nThe release is ready for review.');
  const initial = (await composer.boundingBox())!;
  const chrome = (await composer.locator('.composer-chrome').boundingBox())!;
  await page.mouse.move(chrome.x + 80, chrome.y + chrome.height / 2);
  await page.mouse.down();
  await page.mouse.move(chrome.x - 100, chrome.y - 60, { steps: 4 });
  await page.mouse.up();
  const moved = (await composer.boundingBox())!;
  expect(moved.x).toBeLessThan(initial.x);
  expect(moved.y).toBeLessThan(initial.y);
  const resize = (await composer.locator('.composer-resize-zone--nw').boundingBox())!;
  // Grab the zone at its centre: its outer pixels lie outside the window's
  // rounded corner, and Chromium 156 clips hit-testing to that corner.
  const grabX = resize.x + resize.width / 2;
  const grabY = resize.y + resize.height / 2;
  await page.mouse.move(grabX, grabY);
  await page.mouse.down();
  await page.mouse.move(grabX + 100, grabY + 90, { steps: 4 });
  await page.mouse.up();
  const resized = (await composer.boundingBox())!;
  expect(Math.round(resized.width)).toBe(520);
  expect(Math.round(resized.height)).toBe(500);
  const signature = (await composer.locator('[data-composer-signature]').boundingBox())!;
  const footer = (await composer.locator('.footer').boundingBox())!;
  expect(signature.y + signature.height).toBeLessThanOrEqual(footer.y);
  await composer.getByRole('button', { name: 'Cc/Bcc', exact: true }).click();
  await composer.locator('input[type="file"]').setInputFiles({
    name: 'release.txt', mimeType: 'text/plain', buffer: Buffer.from('Release notes'),
  });
  await expect(composer.locator('.compose-attachments')).toContainText('release.txt');
  const expandedFooter = (await composer.locator('.footer').boundingBox())!;
  expect(expandedFooter.y + expandedFooter.height).toBeLessThanOrEqual(resized.y + resized.height);
  await composer.getByRole('button', { name: 'Maximise composer' }).click();
  await expect.poll(async () => Math.round((await composer.boundingBox())!.width)).toBe(1404);
  await composer.getByRole('button', { name: 'Restore window' }).click();
  await expect.poll(async () => Math.round((await composer.boundingBox())!.width)).toBe(520);
  await page.setViewportSize({ width: 800, height: 500 });
  await expect.poll(async () => {
    const box = (await composer.boundingBox())!;
    return Math.round(box.y + box.height);
  }).toBeLessThanOrEqual(500);
  const fit = (await composer.boundingBox())!;
  expect(fit.x).toBeGreaterThanOrEqual(0);
  expect(fit.y).toBeGreaterThanOrEqual(0);
  expect(fit.x + fit.width).toBeLessThanOrEqual(800.5);
  expect(fit.y + fit.height).toBeLessThanOrEqual(500.5);
  await composer.getByRole('button', { name: 'Close composer' }).click();
  await expect(composer).toHaveCount(0);
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.keyboard.press('n');
  await expect(composer).toBeVisible();
  await expect.poll(async () => Math.round((await composer.boundingBox())!.x)).toBe(802);
});

/*
 * The window docks in the reading pane, not across its edge: at 1280x800 a
 * fixed 620 px reached 6 px past the divider and looked misplaced.
 */
for (const { route, viewport, listWidth } of [
  { route: '/', viewport: { width: 1280, height: 800 } },
  { route: '/', viewport: { width: 1280, height: 800 }, listWidth: 320 },
  { route: '/', viewport: { width: 1440, height: 900 } },
  { route: '/', viewport: { width: 1920, height: 1080 } },
  { route: '/search?q=Staging&global=1', viewport: { width: 1280, height: 800 } },
]) {
  test(`a new message docks inside the reading pane on ${route}, ${viewport.width}x${viewport.height}${listWidth ? `, list ${listWidth}` : ''}`, async ({ page }) => {
    await page.setViewportSize(viewport);
    if (listWidth) await page.addInitScript((value) => localStorage.setItem('satchel.ui.threadListWidth', value), String(listWidth));
    await page.goto(route);
    const pane = page.locator('[data-composer-dock]');
    await expect(pane).toBeVisible();
    await page.locator('aside').first().getByRole('button', { name: 'New message', exact: true }).click();
    const composer = page.getByRole('dialog', { name: 'Compose email' });
    await expect(composer).toBeVisible({ timeout: 30_000 });
    await expectInside(composer, pane);
  });
}

test('the docked composer follows the reading pane when the list is resized', async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto('/');
  const pane = page.locator('[data-composer-dock]');
  await page.locator('aside').first().getByRole('button', { name: 'New message', exact: true }).click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  await expect(composer).toBeVisible({ timeout: 30_000 });
  await page.evaluate(async () => {
    const path = '/src/stores/ui.ts';
    const { useUiStore } = await import(path);
    useUiStore().setThreadListWidth(560);
  });
  await expectInside(composer, pane);
});

async function expectInside(composer: Locator, pane: Locator) {
  // The window slides into place; poll until it has settled.
  await expect.poll(async () => {
    const box = (await composer.boundingBox())!;
    const column = (await pane.boundingBox())!;
    return {
      left: box.x >= column.x - 0.5,
      right: box.x + box.width <= column.x + column.width + 0.5,
      gap: Math.round(column.x + column.width - box.x - box.width),
    };
  }).toEqual({ left: true, right: true, gap: 18 });
}

test('desktop composer options scroll within a short tiled window', async ({ page }) => {
  await page.setViewportSize({ width: 1100, height: 420 });
  await page.goto('/');
  await page.getByRole('button', { name: 'New message', exact: true }).click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  await expect(composer).toBeVisible();
  await composer.locator('.more-summary').click();
  const panel = composer.locator('.advanced-panel');
  await expect(panel).toBeVisible();
  const header = (await composer.locator('.composer-chrome').boundingBox())!;
  const bounds = (await panel.boundingBox())!;
  expect(bounds.y).toBeGreaterThanOrEqual(header.y + header.height);
  const windowBounds = (await composer.boundingBox())!;
  expect(bounds.x + bounds.width).toBeLessThanOrEqual(windowBounds.x + windowBounds.width);
  await panel.evaluate((element) => { element.scrollTop = element.scrollHeight; });
  await expect(panel.locator('.panel-row').last()).toBeInViewport();
});

test('desktop popout opens one standalone editor without claiming the browser blocked it', async ({ page }) => {
  await page.goto('/');
  await page.getByRole('button', { name: 'New message', exact: true }).click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  await expect(composer).toBeVisible();
  const opened = page.waitForEvent('popup');
  await composer.getByRole('button', { name: 'Open in its own window', exact: true }).click();
  const popup = await opened;
  await expect(popup).toHaveURL(/[?&]standalone=1/);
  await expect(popup.locator('.compose')).toBeVisible();
  expect(await popup.evaluate(() => window.opener)).toBeNull();
  await expect(composer).toHaveCount(0, { timeout: 3_000 });
  await popup.close();
});

test('a canceled desktop window interaction stops dragging or resizing', async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto('/');
  await page.getByRole('button', { name: 'New message', exact: true }).click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  await expect(composer).toBeVisible();
  await expect.poll(async () => Math.round((await composer.boundingBox())!.x)).toBe(802);
  for (const selector of ['.composer-chrome', '.composer-resize-zone--nw']) {
    await composer.locator(selector).dispatchEvent('pointerdown', {
      pointerId: 1, button: 0, clientX: 810, clientY: 350,
    });
    await expect(composer).toHaveClass(/composer-window--moving/);
    await page.evaluate(() => window.dispatchEvent(new PointerEvent('pointercancel', { pointerId: 1 })));
    await expect(composer).not.toHaveClass(/composer-window--moving/, { timeout: 1_000 });
    const still = await composer.boundingBox();
    await page.evaluate(() => window.dispatchEvent(new PointerEvent('pointermove', {
      pointerId: 1, clientX: 400, clientY: 200,
    })));
    expect(await composer.boundingBox()).toEqual(still);
  }
});

test('a thread dragged from the list onto the composer arrives as an .eml attachment', async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto('/?mockSignatures=1');
  const row = page.getByRole('option').filter({ hasText: 'Staging login 500 after deployment' }).first();
  await expect(row).toBeVisible();
  await page.getByRole('button', { name: 'New message', exact: true }).click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  const writer = composer.locator('.ProseMirror').first();
  await expect(writer).toBeVisible({ timeout: 30_000 });
  // Dropped on the editor on purpose: the composer must take it before the
  // editor pastes the drag as text.
  await row.dragTo(writer);
  await expect(composer.locator('.compose-attachments')).toContainText('Staging login 500 after deployment.eml');
  await expect(writer).toHaveText('');
  await expect(composer.locator('.compose-eml-drop')).toHaveCount(0);
});


test.describe('recipient field accessibility', () => {
  test.use({ hasTouch: true });

  for (const activation of ['semantic click', 'mouse', 'keyboard', 'touch'] as const) {
    test(`names populated recipient inputs and selects suggestions by ${activation}`, async ({ page }) => {
      await page.goto('/');
      await page.getByRole('button', { name: 'New message', exact: true }).click();
      const composer = page.getByRole('dialog', { name: 'Compose email' });
      await composer.getByRole('button', { name: 'Cc/Bcc', exact: true }).click();
      for (const name of ['To', 'Cc', 'Bcc']) {
        const input = composer.getByRole('combobox', { name, exact: true });
        await input.fill(`${name.toLowerCase()}@example.com`);
        await input.press('Enter');
        await expect(input).toHaveAccessibleName(name);
        await expect(input).toHaveAttribute('placeholder', '');
        const label = composer.locator('label').filter({ hasText: new RegExp(`^${name}$`) });
        expect(await label.getAttribute('for')).toBe(await input.getAttribute('id'));
        await label.click();
        await expect(input).toBeFocused();
      }
      const input = composer.getByRole('combobox', { name: 'To', exact: true });
      await input.fill('example');
      const option = composer.getByRole('listbox').getByRole('option').first();
      await expect(option).toBeVisible();
      const email = await option.locator('small').innerText();
      if (activation === 'semantic click') await option.dispatchEvent('click');
      else if (activation === 'mouse') await option.click();
      else if (activation === 'touch') await option.tap();
      else await input.press('Enter');
      const chips = composer.locator('.recipient-row .chip');
      await expect(chips).toHaveCount(2);
      expect(await chips.last().getAttribute('title')).toContain(email);
      await expect(input).toHaveValue('');
      await expect(composer.getByRole('listbox').getByRole('option')).toHaveCount(0);
    });
  }
});

test('requires a future send time even when it expires with the composer open', async ({ page }) => {
  await page.clock.setFixedTime(new Date('2030-10-29T12:00:00'));
  await page.goto('/');
  await page.getByRole('button', { name: 'New message', exact: true }).click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  const to = composer.getByRole('combobox', { name: 'To', exact: true });
  await to.fill('recipient@example.com');
  await to.press('Enter');
  await composer.locator('.ProseMirror').first().fill('Send only at the selected time.');
  await composer.getByRole('button', { name: 'Send later…', exact: true }).click();
  await page.getByRole('menuitem', { name: 'Pick date & time…', exact: true }).click();
  const picker = page.getByRole('dialog', { name: 'Send later…', exact: true });
  await picker.locator('input').fill('2030-10-29T11:59');
  await picker.getByRole('button', { name: 'Set', exact: true }).click();
  await expect(picker.getByRole('alert')).toContainText('future');
  await expect(picker.locator('input')).toHaveAttribute('aria-invalid', 'true');
  await picker.locator('input').fill('2030-10-29T12:01');
  await picker.getByRole('button', { name: 'Set', exact: true }).click();
  await expect(picker).toHaveCount(0);
  const schedule = composer.getByRole('button', { name: 'Schedule', exact: true });
  await expect(schedule).toBeEnabled();
  await page.clock.setFixedTime(new Date('2030-10-29T12:01:00'));
  await expect(schedule).toBeDisabled();
  await expect(composer.locator('[data-testid="compose-send-wrap"]')).toHaveAttribute('title', /future/);
  const later = composer.getByRole('button', { name: 'Send later…', exact: true });
  await expect(later).toBeEnabled();
  await later.click();
  await page.getByRole('menu', { name: 'Send later…', exact: true }).getByRole('menuitem').first().click();
  await expect(schedule).toBeEnabled();
  await composer.locator('.schedule-info').getByRole('button').click();
  await expect(composer.getByRole('button', { name: 'Send', exact: true })).toBeEnabled();
});

/** ⌘⌥ on macOS; Alt+Shift elsewhere, where Ctrl+Alt+T and Ctrl+Alt+arrows belong to the desktop. */
async function tableChord(page: Page): Promise<string> {
  const apple = await page.evaluate(() => /mac|iphone|ipad|ipod/i.test(navigator.platform));
  return apple ? 'Meta+Alt' : 'Alt+Shift';
}

/**
 * Keydowns dispatched in one task, as fast as no keyboard could: the second
 * arrives before the editor has rendered anything for the first.
 */
/** What a dispatched keydown needs; plain data, so it crosses into the page. */
interface KeyDown {
  key: string;
  code: string;
  keyCode: number;
  altKey?: boolean;
  shiftKey?: boolean;
  metaKey?: boolean;
}

async function pressAtOnce(editor: Locator, keys: KeyDown[]) {
  await editor.evaluate((element, events) => {
    for (const init of events) {
      element.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init }));
    }
  }, keys);
}

const ALT_F10: KeyDown = { key: 'F10', code: 'F10', keyCode: 121, altKey: true };

function insertKeys(chord: string): KeyDown {
  return chord === 'Meta+Alt'
    ? { key: 't', code: 'KeyT', keyCode: 84, metaKey: true, altKey: true }
    : { key: 'T', code: 'KeyT', keyCode: 84, altKey: true, shiftKey: true };
}

test('a table is inserted, filled and reshaped from the keyboard alone', async ({ page }) => {
  await page.goto('/');
  const chord = await tableChord(page);
  await page.getByRole('button', { name: 'New message', exact: true }).click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  const editor = composer.locator('.ProseMirror').first();
  const toolbar = composer.getByRole('toolbar', { name: 'Table' });
  const firstTool = toolbar.getByRole('button', { name: 'Insert row above' });
  await editor.click();
  await page.keyboard.type('Figures:');

  // Alt+F10 straight after the insert, before the menu has shown, still lands.
  await pressAtOnce(editor, [insertKeys(chord), ALT_F10]);
  await expect(firstTool).toBeFocused();
  const table = editor.locator('table');
  await expect(table.locator('tr')).toHaveCount(3);
  await expect(table.locator('tr').first().locator('th')).toHaveCount(3);

  // Escape leaves the toolbar for the cell, not the composer.
  await page.keyboard.press('Escape');
  await expect(editor).toBeFocused();
  await expect(composer).toBeVisible();
  await page.keyboard.type('Quarter');
  // …and so does the insert chord right after Tab, inside a table.
  await pressAtOnce(editor, [{ key: 'Tab', code: 'Tab', keyCode: 9 }, insertKeys(chord)]);
  await expect(firstTool).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(editor).toBeFocused();
  await page.keyboard.type('Revenue');
  await expect(table.locator('th').nth(1)).toHaveText('Revenue');
  await expect(editor.locator('p').first()).toHaveText('Figures:');

  // Back from another field with a cell's text selected, the menu shows only
  // once the editor has looked at the selection again; Alt+F10 at once lands.
  await page.keyboard.press('Shift+Tab');
  // A bare focus() on macOS puts the caret at the document start instead of back in the cell;
  // restore the DOM selection by hand, as the browser's own focus return does elsewhere.
  const cellSelection = await editor.evaluateHandle(() => window.getSelection()!.getRangeAt(0).cloneRange());
  await composer.getByRole('textbox', { name: 'Subject' }).focus();
  await expect(toolbar).toBeHidden();
  await editor.evaluate((element, { init, range }) => {
    (element as HTMLElement).focus();
    const selection = window.getSelection()!;
    selection.removeAllRanges();
    selection.addRange(range);
    element.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init }));
  }, { init: ALT_F10, range: cellSelection });
  await expect(firstTool).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(editor).toBeFocused();

  await page.keyboard.press(`${chord}+ArrowDown`);
  await expect(table.locator('tr')).toHaveCount(4);

  // Arrows walk the toolbar; Enter runs a tool and hands the keys back.
  await page.keyboard.press('Alt+F10');
  await expect(firstTool).toBeFocused();
  await page.keyboard.press('ArrowRight');
  await page.keyboard.press('ArrowRight');
  await page.keyboard.press('ArrowRight');
  await expect(toolbar.getByRole('button', { name: 'Insert column right' })).toBeFocused();
  await page.keyboard.press('Enter');
  await expect(table.locator('tr').first().locator('th')).toHaveCount(4);
  await expect(editor).toBeFocused();

  await page.keyboard.press('Alt+F10');
  await expect(firstTool).toBeFocused();
  await page.keyboard.press('End');
  await expect(toolbar.getByRole('button', { name: 'Delete table' })).toBeFocused();
  await page.keyboard.press('Enter');
  await expect(editor.locator('table')).toHaveCount(0);
  await expect(toolbar).toBeHidden();
});

test('a wide table scrolls inside itself on a phone instead of widening the composer', async ({ page }) => {
  await page.setViewportSize({ width: 393, height: 852 });
  await page.goto('/?mockOutbox=0');
  const chord = await tableChord(page);
  await page.locator('.fab').click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  const editor = composer.locator('.ProseMirror').first();
  await editor.click();
  await page.keyboard.press(`${chord}+T`);
  for (let column = 0; column < 5; column += 1) await page.keyboard.press(`${chord}+ArrowRight`);
  await expect(editor.locator('tr').first().locator('th')).toHaveCount(8);
  await page.keyboard.type('A heading long enough to need the room');

  const wrapper = editor.locator('.tableWrapper');
  const overflow = await wrapper.evaluate((element) => element.scrollWidth - element.clientWidth);
  expect(overflow).toBeGreaterThan(0);
  const column = composer.getByTestId('compose-scroll');
  expect(await column.evaluate((element) => element.scrollWidth - element.clientWidth)).toBeLessThanOrEqual(0);
  expect(await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth)).toBeLessThanOrEqual(0);
});

/** Drops a 2:1 PNG of the given width into the editor, as Finder would. */
async function dropImage(editor: Locator, width: number) {
  await editor.evaluate(async (target, imageWidth) => {
    const canvas = document.createElement('canvas');
    canvas.width = imageWidth;
    canvas.height = imageWidth / 2;
    canvas.getContext('2d')!.fillRect(0, 0, canvas.width, canvas.height);
    const blob = await new Promise<Blob>((resolve) => canvas.toBlob((b) => resolve(b!), 'image/png'));
    const transfer = new DataTransfer();
    transfer.items.add(new File([blob], 'chart.png', { type: 'image/png' }));
    const box = target.getBoundingClientRect();
    target.dispatchEvent(new DragEvent('drop', {
      bubbles: true, cancelable: true, dataTransfer: transfer, clientX: box.left + 8, clientY: box.top + 8,
    }));
  }, width);
}

test('an inline image resizes and aligns without distorting', async ({ page }) => {
  await page.goto('/');
  await page.getByRole('button', { name: 'New message', exact: true }).click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  const editor = composer.locator('.ProseMirror').first();
  await expect(editor).toBeVisible({ timeout: 30_000 });
  await dropImage(editor, 1600);

  const image = editor.locator('.composer-image img');
  await expect(image).toBeVisible();
  const box = async () => (await image.boundingBox())!;
  const ratio = async () => { const b = await box(); return b.width / b.height; };
  await expect.poll(async () => (await box()).width).toBe(480);

  await image.click();
  const toolbar = composer.locator('.image-toolbar');
  const readout = toolbar.getByTestId('editor-image-width');
  await expect(readout).toHaveText('480 px');

  await toolbar.getByRole('button', { name: 'Small (240 px)' }).click();
  await expect.poll(async () => (await box()).width).toBe(240);
  await expect(readout).toHaveText('240 px');
  expect(await ratio()).toBeCloseTo(2, 1);
  await expect(toolbar.getByRole('button', { name: 'Small (240 px)' })).toHaveAttribute('aria-pressed', 'true');

  await toolbar.getByRole('button', { name: 'Align right' }).click();
  await expect.poll(async () => (await box()).width).toBe(240);
  expect(await ratio()).toBeCloseTo(2, 1);
  const lane = (await editor.boundingBox())!;
  const right = await box();
  expect(lane.x + lane.width - (right.x + right.width)).toBeLessThan(20);

  await toolbar.getByRole('button', { name: 'Centre' }).click();
  const before = await box();
  const handle = editor.locator('[data-image-handle="right"]');
  const grip = (await handle.boundingBox())!;
  const startX = grip.x + grip.width / 2;
  const y = grip.y + grip.height / 2;
  await page.mouse.move(startX, y);
  await page.mouse.down();
  await page.mouse.move(startX + 40, y, { steps: 4 });
  // A centred image grows on both sides: the handle follows the pointer, the width doubles the move.
  const moved = (await handle.boundingBox())!;
  expect(Math.abs(moved.x + moved.width / 2 - (startX + 40))).toBeLessThan(4);
  await expect(editor.locator('.composer-image-readout')).toHaveText(`${Math.round(before.width) + 80} px`);
  await page.mouse.up();
  await expect.poll(async () => (await box()).width).toBe(Math.round(before.width) + 80);
  expect(await ratio()).toBeCloseTo(2, 1);
  await expect(readout).toHaveText(`${Math.round(before.width) + 80} px`);
});

/** Pastes a clipboard payload into the editor the way the system would. */
async function paste(editor: Locator, data: Record<string, string>) {
  await editor.evaluate((target, payload) => {
    const clipboardData = new DataTransfer();
    for (const [type, value] of Object.entries(payload)) clipboardData.setData(type, value);
    target.dispatchEvent(new ClipboardEvent('paste', { clipboardData, bubbles: true, cancelable: true }));
  }, data);
}

test('pasted blank lines stay blank lines', async ({ page }) => {
  await page.goto('/');
  await page.getByRole('button', { name: 'New message', exact: true }).click();
  const composer = page.getByRole('dialog', { name: 'Compose email' });
  const editor = composer.locator('.ProseMirror').first();
  await expect(editor).toBeVisible({ timeout: 30_000 });
  const lines = () => editor.locator(':scope > p').evaluateAll((paragraphs) => paragraphs.map((p) => p.textContent));

  // Apple Mail, Notes and Gmail mark a blank line as `<div><br></div>`.
  await editor.click();
  await paste(editor, { 'text/html': '<div>Hi,</div><div><br></div><div>Text</div>', 'text/plain': 'Hi,\n\nText' });
  await expect.poll(lines).toEqual(['Hi,', '', 'Text']);
  const blank = editor.locator(':scope > p').nth(1);
  expect((await blank.boundingBox())!.height).toBeGreaterThan(10);

  await page.keyboard.press('ControlOrMeta+A');
  await page.keyboard.press('Backspace');
  await paste(editor, { 'text/plain': 'Hi,\n\nText\n\n\nEnd' });
  await expect.poll(lines).toEqual(['Hi,', '', 'Text', '', '', 'End']);
});
