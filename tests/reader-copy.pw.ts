import { expect, test, type Page } from './mock-contract.fixture';

const FIRST_BODY = 'Users cannot sign in on staging since this morning. Steps: open staging login, enter valid credentials, click sign in, receive HTTP 500.';
const SECOND_BODY = 'Looking into it. Seems related to an OAuth config change. Update in 30 min.';

async function copyPayload(page: Page) {
  return page.evaluate(() => {
    const clipboardData = new DataTransfer();
    const event = new ClipboardEvent('copy', { clipboardData, bubbles: true, cancelable: true });
    document.dispatchEvent(event);
    return {
      prevented: event.defaultPrevented,
      text: clipboardData.getData('text/plain'),
      html: clipboardData.getData('text/html'),
    };
  });
}

test('Cmd/Ctrl+A in the reader selects the message text, not the app around it', async ({ page }) => {
  await page.goto('/thread/th-1');
  const body = page.locator('[data-reader-body]').first();
  await expect(body).toContainText('Users cannot sign in');
  await body.click();
  await page.keyboard.press('ControlOrMeta+A');
  expect((await page.evaluate(() => document.getSelection()?.toString() ?? '')).trim()).toBe(FIRST_BODY);
});

test('a copy from the dark reader leaves the app\'s colours, fonts and markup behind', async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('satchel.theme', 'dark'));
  await page.goto('/thread/th-1');
  const body = page.locator('[data-reader-body]').first();
  await expect(body).toContainText('Users cannot sign in');
  await body.evaluate((element) => {
    const range = document.createRange();
    range.selectNodeContents(element);
    document.getSelection()?.removeAllRanges();
    document.getSelection()?.addRange(range);
  });
  const copied = await copyPayload(page);
  expect(copied.prevented).toBe(true);
  expect(copied.text.trim()).toBe(FIRST_BODY);
  // Pasted into a document or the composer, a light text colour turned invisible.
  expect(copied.html).toBe(`<p>${FIRST_BODY}</p>`);
});

test.describe('on a phone', () => {
  test.use({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true });

  test('Select All marks and copies the messages, not the screen around them', async ({ page, browserName }) => {
    test.skip(browserName !== 'chromium', 'mobile emulation is Chromium-only');
    await page.goto('/thread/th-1');
    await expect(page.locator('[data-reader-body]').nth(1)).toContainText('Looking into it');
    // What the selection bar's Select All runs.
    await page.evaluate(() => document.execCommand('selectAll'));
    const copied = await copyPayload(page);
    expect(copied.prevented).toBe(true);
    expect(copied.text).toBe(`${FIRST_BODY}\n\n${SECOND_BODY}`);
    for (const chrome of ['Sarah Kim', 'error-log.txt', 'Done', 'messages']) {
      expect(copied.text).not.toContain(chrome);
      expect(copied.html).not.toContain(chrome);
    }
  });

  test('a long press on mail text is left to the system selection', async ({ page, browserName }) => {
    test.skip(browserName !== 'chromium', 'mobile emulation is Chromium-only');
    await page.goto('/thread/th-1');
    const body = page.locator('[data-reader-body]').first();
    await expect(body).toContainText('Users cannot sign in');
    const prevented = await body.evaluate((element) => {
      const event = new PointerEvent('contextmenu', { bubbles: true, cancelable: true, pointerType: 'touch', button: -1 });
      element.querySelector('.text')?.dispatchEvent(event);
      return event.defaultPrevented;
    });
    expect(prevented).toBe(false);
    await expect(page.getByRole('menu', { name: 'Message actions' })).toHaveCount(0);
  });
});
