import type { Attachment } from '../src/types/mail';
import { expect, test, type Page } from './mock-contract.fixture';

const stalledPixelUrl = `http://127.0.0.1:${process.env.SATCHEL_SMOKE_PORT ?? '4178'}/stalled-tracking-pixel.png`;

interface MailPayload {
  id: string;
  label: string;
  subject: string;
  fromAddress: string;
  bodyHtml: string;
  attachments: Attachment[];
  meta: string[];
}

function mailPayload(bodyHtml: string, id = 'responsive-regression'): MailPayload {
  return {
    id,
    label: 'Rendering regression',
    subject: 'Responsive rendering regression',
    fromAddress: 'sender@example.test',
    bodyHtml,
    attachments: [],
    meta: [],
  };
}

async function setMail(page: Page, bodyHtml: string, id?: string) {
  await page.waitForFunction(() => typeof window.__setSatchelRenderFidelityPayload === 'function');
  await page.evaluate(async (payload: MailPayload) => {
    await window.__setSatchelRenderFidelityPayload!(payload);
  }, mailPayload(bodyHtml, id));
}

/**
 * Screen position of a mail link, so a test can drive the pointer the way a
 * reader does. Addressing the anchor through the frame would fail Playwright's
 * hit-target check: link interaction is handled by targets that sit above the
 * frame, because WebKit runs no listeners inside a scriptless sandboxed frame.
 */
async function mailLinkPoint(page: Page, label: string) {
  const frame = page.locator('iframe.satchel-email-document');
  await expect(page.locator('.satchel-email-hotspot').first()).toBeVisible();
  const frameBox = await frame.boundingBox();
  const rect = await frame.evaluate((element, name) => {
    const doc = (element as HTMLIFrameElement).contentDocument;
    const anchor = Array.from(doc?.querySelectorAll('a') ?? [])
      .find((candidate) => (candidate.textContent || '').trim() === name);
    const box = anchor?.getBoundingClientRect();
    return box ? { left: box.left, top: box.top, width: box.width, height: box.height } : null;
  }, label);
  if (!frameBox || !rect) throw new Error(`mail link "${label}" not found`);
  return { x: frameBox.x + rect.left + rect.width / 2, y: frameBox.y + rect.top + rect.height / 2 };
}

async function renderMail(page: Page, bodyHtml: string) {
  await page.goto('/render-fidelity.html');
  await setMail(page, bodyHtml);
  const frame = page.locator('iframe.satchel-email-document');
  await expect(frame).toBeVisible();
  return frame.contentFrame();
}

test('copies a mail link and its label through the link menu', async ({ page }) => {
  await page.addInitScript(() => {
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText: async (text: string) => { document.documentElement.dataset.copiedText = text; } },
    });
  });
  const url = 'https://example.test/login?token=fixture%2Bvalue&next=%2Finbox#finish';
  await renderMail(page, `<p>Complete introduction.</p><a href="${url}">Sign in</a><p>Complete footer.</p>`);
  const point = await mailLinkPoint(page, 'Sign in');
  await page.mouse.click(point.x, point.y, { button: 'right' });
  const menu = page.getByRole('menu', { name: 'Message actions' });
  // A link menu: whole-message copies live in the message's own menus.
  await expect(menu.getByRole('menuitem')).toHaveText(['Open', 'Copy link', 'Copy text']);
  await menu.getByRole('menuitem', { name: 'Copy link', exact: true }).click();
  await expect.poll(() => page.locator('html').getAttribute('data-copied-text')).toBe(url);
  await page.mouse.click(point.x, point.y, { button: 'right' });
  await page.getByRole('menuitem', { name: 'Copy text', exact: true }).click();
  await expect.poll(() => page.locator('html').getAttribute('data-copied-text')).toBe('Sign in');
  await page.mouse.click(point.x, point.y, { button: 'right' });
  await page.keyboard.press('Escape');
  await expect(menu).toHaveCount(0);
});

test('opening a link from the context menu keeps the destination protection', async ({ page }) => {
  await renderMail(page, '<a href="https://localhost/login">Sign in</a>');
  const point = await mailLinkPoint(page, 'Sign in');
  await page.mouse.click(point.x, point.y, { button: 'right' });
  await page.getByRole('menuitem', { name: 'Open', exact: true }).click();
  await expect(page.getByRole('alertdialog', { name: 'Check the link before opening' })).toBeVisible();
});

test('opens a mail link with Tab and Enter', async ({ page }) => {
  await renderMail(page, '<p>Choose a destination.</p><a href="https://localhost/login">Sign in</a>');
  await expect(page.locator('.satchel-email-hotspot').first()).toBeVisible();
  await page.locator('.satchel-email-host').focus();
  await page.keyboard.press('Tab');
  await expect(page.getByRole('link', { name: 'Sign in' })).toBeFocused();
  await page.keyboard.press('Enter');
  await expect(page.getByRole('alertdialog', { name: 'Check the link before opening' })).toBeVisible({ timeout: 5000 });
});

test('leaves selected mail text to the platform: nothing covers it, no app menu opens', async ({ page }) => {
  const mail = await renderMail(page, '<p><strong>Selectable introduction.</strong></p><a href="https://localhost/login">Sign in</a>');
  const text = mail.getByText('Selectable introduction.');
  await expect(text).toBeVisible();
  const point = await text.evaluate(element => {
    const doc = element.ownerDocument;
    const range = doc.createRange();
    range.selectNodeContents(element);
    const selection = doc.getSelection()!;
    selection.removeAllRanges();
    selection.addRange(range);
    const rect = range.getBoundingClientRect();
    return { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 };
  });
  const frame = await page.locator('iframe.satchel-email-document').boundingBox();
  if (!frame) throw new Error('mail frame not found');
  // A target over the selection took the pointer from the frame: dragging,
  // triple-clicking and shift-clicking there stopped selecting.
  const hit = await page.evaluate(({ x, y }) => document.elementFromPoint(x, y)?.tagName, { x: frame.x + point.x, y: frame.y + point.y });
  expect(hit).toBe('IFRAME');
  const prevented = await text.evaluate((element) => {
    const event = new MouseEvent('contextmenu', { bubbles: true, cancelable: true, button: 2 });
    element.dispatchEvent(event);
    return event.defaultPrevented;
  });
  expect(prevented).toBe(false);
  await expect(page.getByRole('menu', { name: 'Message actions' })).toHaveCount(0);
});

test('Select All after a click into the mail selects the mail, not the app', async ({ page, browserName }) => {
  // Chromium's input acks stall on a scriptless frame; WebKit is the engine the app ships on.
  test.skip(browserName !== 'webkit', 'WebKit only');
  // Markup the reader cannot show as plain text, so it renders in the frame.
  const mail = await renderMail(page, '<p><strong>First paragraph.</strong></p><p>Second paragraph.</p>');
  const frame = page.locator('iframe.satchel-email-document');
  const text = await mail.getByText('First paragraph.').boundingBox();
  if (!text) throw new Error('mail text not found');
  await page.mouse.click(text.x + text.width / 2, text.y + text.height / 2);
  await expect.poll(() => page.evaluate(() => document.activeElement?.className)).toContain('satchel-email-host');
  await page.keyboard.press('ControlOrMeta+A');
  expect(await page.evaluate(() => document.getSelection()?.toString() ?? '')).toBe('');
  const selected = await frame.evaluate((element) => (element as HTMLIFrameElement).contentDocument?.getSelection()?.toString() ?? '');
  expect(selected.replace(/\s+/g, ' ').trim()).toBe('First paragraph. Second paragraph.');
});

test('blends sender canvas backgrounds into the dark reader while retaining coloured panels', async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('satchel.theme', 'dark'));
  const mail = await renderMail(page, `
    <style>html, body { background: #174c70 !important; } .canvas { background: #f4f4f4; }</style>
    <body style="background: white !important">
      <table class="canvas" width="100%"><tr><td bgcolor="#ffffff">
        <p>Canvas content</p><div class="banner" style="background:#174c70;color:white">Coloured banner</div>
      </td></tr></table>
    </body>
  `);
  const canvas = await page.locator('.html-document-shell').evaluate((element) => getComputedStyle(element).backgroundColor);
  for (const selector of ['html', 'body', '.satchel-email-body', '.canvas', 'td']) {
    expect(await mail.locator(selector).evaluate((element) => getComputedStyle(element).backgroundColor)).toBe(canvas);
  }
  expect(await mail.locator('.banner').evaluate((element) => getComputedStyle(element).backgroundColor)).toBe('rgb(23, 76, 112)');
});

/**
 * The adapted document lies on whatever surface holds it. It used to paint a
 * copy of --bg-surface, and on a tinted card (a draft, a keyboard-focused
 * message, a quote panel) that drew a darker block with straight edges.
 * Pixels, not computed styles: the frame's backdrop is the engine's to paint.
 */
test('shows the tint of the card it lies on through the dark document, without a seam', async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('satchel.theme', 'dark'));
  await renderMail(page, '<p><strong>Hallo</strong></p><p>Second paragraph.</p>');
  await expect(page.locator('.html-document-shell--auto-dark')).toBeVisible();
  await page.locator('.render-shell').evaluate((element) => {
    (element as HTMLElement).style.background = 'rgb(38, 56, 60)';
    (element as HTMLElement).style.paddingBottom = '48px';
  });
  const frame = (await page.locator('iframe.satchel-email-document').boundingBox())!;
  const inside = await page.screenshot({
    clip: { x: frame.x + frame.width - 24, y: frame.y + frame.height / 2, width: 8, height: 8 },
  });
  const outside = await page.screenshot({
    clip: { x: frame.x + frame.width - 24, y: frame.y + frame.height + 24, width: 8, height: 8 },
  });
  expect(inside.equals(outside)).toBe(true);
});

/**
 * A newsletter page with pictures keeps its light page in the dark reader: a
 * rounded sheet, not a darkened copy with white photo blocks in it.
 */
test('opens a pictured newsletter page on a light sheet in the dark reader, and adapts it on request', async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('satchel.theme', 'dark'));
  const mail = await renderMail(page, `
    <table width="600" bgcolor="#ffffff" style="width:600px"><tr><td style="padding:16px">
      <img src="https://img.example.test/coffee.jpg" width="268" height="160" alt="Coffee">
      <p style="color:#333333">Coffee, whole bean</p>
    </td></tr></table>
  `);
  const shell = page.locator('.html-document-shell');
  await expect(page.getByRole('button', { name: 'Original', pressed: true })).toBeVisible();
  await expect(shell).not.toHaveClass(/html-document-shell--auto-dark/);
  await expect(shell).toHaveCSS('border-top-left-radius', '12px');
  await expect(shell).toHaveCSS('background-color', 'rgb(255, 255, 255)');
  await expect(mail.locator('p')).toHaveCSS('color', 'rgb(51, 51, 51)');

  await page.getByRole('button', { name: 'Auto-dark' }).click();
  await expect(shell).toHaveClass(/html-document-shell--auto-dark/);
});

test('retains neutral button fills and readable labels on the dark canvas', async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('satchel.theme', 'dark'));
  const mail = await renderMail(page, `
    <table width="100%" bgcolor="#ffffff"><tr><td>
      <table><tr><td id="dark-button" bgcolor="#141413"
        style="border:none;border-radius:10px;cursor:auto;mso-padding-alt:14px 36px;background:#141413">
        <a href="https://example.test/login" style="color:white;display:inline-block;padding:14px 36px">Sign in</a>
      </td></tr></table>
      <a id="light-button" href="https://example.test/help" style="background:white;color:black;padding:12px;border-radius:8px"><span style="color:black">Help</span></a>
    </td></tr></table>
  `);
  const dark = mail.locator('#dark-button');
  expect(await dark.evaluate(element => getComputedStyle(element).backgroundColor)).toBe('rgb(20, 20, 19)');
  expect(await dark.evaluate(element => getComputedStyle(element).borderRadius)).toBe('10px');
  expect(await dark.evaluate(element => getComputedStyle(element).outlineStyle)).toBe('solid');
  const signIn = mail.getByRole('link', { name: 'Sign in' });
  expect(await signIn.evaluate(element => getComputedStyle(element).color)).toBe('rgb(255, 255, 255)');
  expect(await signIn.evaluate(element => getComputedStyle(element).padding)).toBe('14px 36px');
  expect(await mail.locator('#light-button').evaluate(element => getComputedStyle(element).backgroundColor)).toBe('rgb(255, 255, 255)');
  expect(await mail.locator('#light-button span').evaluate(element => getComputedStyle(element).color)).toBe('rgb(0, 0, 0)');
});

test('evaluates sender media queries against the message pane width', async ({ page }) => {
  await page.setViewportSize({ width: 520, height: 900 });
  const mail = await renderMail(page, `
    <style>
      .responsive-layout { width: 600px; }
      .compact-only { display: none; }
      @media screen and (max-width: 479px) {
        .responsive-layout { width: 100%; }
        .compact-only { display: block; }
      }
    </style>
    <div class="responsive-layout">
      <span class="compact-only">Compact layout</span>
      Responsive content
    </div>
  `);

  await expect(mail.getByText('Compact layout')).toBeVisible();
  const metrics = await mail.locator('html').evaluate((element) => ({
    mediaMatches: element.ownerDocument.defaultView?.matchMedia('(max-width: 479px)').matches,
    scrollWidth: element.scrollWidth,
    clientWidth: element.clientWidth,
  }));
  expect(metrics.mediaMatches).toBe(true);
  expect(metrics.clientWidth).toBeLessThan(479);
  expect(metrics.scrollWidth).toBe(metrics.clientWidth);

  await page.setViewportSize({ width: 800, height: 900 });
  await expect(mail.getByText('Compact layout')).toBeHidden();
  expect(await mail.locator('html').evaluate((element) => (
    element.ownerDocument.defaultView?.matchMedia('(max-width: 479px)').matches
  ))).toBe(false);
});

test('preserves table header words when a sender declares a narrow status column', async ({ page }) => {
  await page.setViewportSize({ width: 520, height: 900 });
  const mail = await renderMail(page, `
    <table width="100%" style="width:100%;border-collapse:collapse">
      <thead><tr>
        <th style="width:24px;padding:16px">Status</th>
        <th style="width:100%;padding:16px">Job</th>
        <th style="white-space:nowrap;padding:16px">Annotations</th>
      </tr></thead>
      <tbody><tr><td>×</td><td>CI / quality</td><td>3</td></tr></tbody>
    </table>
  `);
  const status = mail.getByRole('columnheader', { name: 'Status' });

  await expect(status).toBeVisible();
  const metrics = await status.evaluate((element) => {
    const rect = element.getBoundingClientRect();
    return {
      width: rect.width,
      height: rect.height,
      overflowWrap: getComputedStyle(element).overflowWrap,
    };
  });
  expect(metrics.overflowWrap).toBe('normal');
  expect(metrics.width).toBeGreaterThan(50);
  expect(metrics.height).toBeLessThan(80);
});

test('keeps fixed legacy tables and blocked images inside the message viewport', async ({ page }) => {
  await page.setViewportSize({ width: 520, height: 900 });
  const mail = await renderMail(page, `
    <table width="570" style="width:570px"><tbody><tr><td>Legacy content</td></tr></tbody></table>
    <img src="https://tracker.example.test/pixel.png" alt="Tracking pixel">
  `);

  const tableWidth = await mail.getByRole('table').evaluate((table) => table.getBoundingClientRect().width);
  const viewportWidth = await mail.locator('html').evaluate((html) => html.clientWidth);
  expect(tableWidth).toBeLessThanOrEqual(viewportWidth);
  expect(await mail.locator('html').evaluate((html) => html.scrollWidth)).toBe(viewportWidth);
  await expect(mail.getByRole('img', { name: 'Tracking pixel' })).not.toHaveAttribute('src');
  await expect(mail.getByRole('img', { name: 'Tracking pixel' })).toHaveAttribute(
    'data-blocked-src',
    'https://tracker.example.test/pixel.png',
  );
  await expect(page.getByText(/1 external image blocked/)).toBeVisible();
});

test('keeps mail scripts disabled inside the isolated document', async ({ page }) => {
  const mail = await renderMail(page, `
    <script>parent.__satchelMailScriptRan = true</script>
    <p>Safe content</p>
  `);

  await expect(mail.getByText('Safe content')).toBeVisible();
  expect(await page.evaluate(() => '__satchelMailScriptRan' in window)).toBe(false);
});

test('blocks form submission and declarative escape from the mail sandbox', async ({ page }) => {
  const mail = await renderMail(page, `
    <form action="/sandbox-escape" method="get" target="_top">
      <button type="submit">Submit form</button>
    </form>
  `);
  const frame = page.locator('iframe.satchel-email-document');

  expect(await frame.getAttribute('sandbox')).toBe('allow-same-origin');
  const pageUrl = page.url();
  await mail.getByRole('button', { name: 'Submit form' }).click();
  await page.waitForTimeout(100);
  expect(page.url()).toBe(pageUrl);
  expect(await mail.locator('html').evaluate((html) => html.ownerDocument.location.href)).toBe('about:srcdoc');
  await expect(mail.getByRole('button', { name: 'Submit form' })).toBeVisible();
});

test('resizes for async content growth and shrinks after replacing the mail document', async ({ page }) => {
  const mail = await renderMail(page, '<div id="grow">Initial content</div>');
  const frame = page.locator('iframe.satchel-email-document');
  const initialHeight = await frame.evaluate((element) => element.getBoundingClientRect().height);

  await mail.locator('#grow').evaluate((element) => {
    (element as HTMLElement).style.height = '600px';
  });
  await expect.poll(
    () => frame.evaluate((element) => element.getBoundingClientRect().height),
  ).toBeGreaterThan(initialHeight + 400);
  const grownHeight = await frame.evaluate((element) => element.getBoundingClientRect().height);

  await setMail(page, '<p><em>Replacement</em> content</p>', 'replacement-mail');
  await expect(mail.getByText('Replacement content')).toBeVisible();
  await expect(page.locator('iframe.satchel-email-document')).toHaveCount(1);
  await expect.poll(
    () => frame.evaluate((element) => element.getBoundingClientRect().height),
  ).toBeLessThan(grownHeight - 400);
});

test('sizes the mail document while a remote image never finishes loading', async ({ page }) => {
  // The frame's `load` event waits for every subresource. A newsletter whose
  // CDN stalls therefore never fires it, and sizing the frame from that event
  // left the mail clipped to the 150px default of an unsized iframe.
  await page.route('**/stalled-tracking-pixel.png', () => {
    // Intentionally neither fulfilled nor aborted: the request stays pending.
  });
  await page.addInitScript(() => {
    localStorage.setItem('satchel:images-allowed-senders', JSON.stringify(['sender@example.test']));
  });

  const paragraphs = Array.from({ length: 40 }, (_, index) => `<p>Zeile ${index + 1}</p>`).join('');
  const mail = await renderMail(page, `
    <img src="${stalledPixelUrl}" alt="Zählpixel">
    ${paragraphs}
  `);
  const frame = page.locator('iframe.satchel-email-document');

  await expect(mail.getByText('Zeile 40')).toBeAttached();
  await expect.poll(
    () => frame.evaluate((element) => element.getBoundingClientRect().height),
    { message: 'frame stays at the unsized default while a subresource hangs' },
  ).toBeGreaterThan(400);
  // The whole mail has to fit: the shell hides whatever the frame cuts off.
  const fits = await frame.evaluate((element) => {
    const doc = (element as HTMLIFrameElement).contentDocument;
    return (doc?.body?.scrollHeight ?? 0) <= element.getBoundingClientRect().height;
  });
  expect(fits).toBe(true);
});

test('keeps links clickable and hoverable while a remote image never finishes loading', async ({ page }) => {
  // Same root cause as the sizing regression: the click and hover handlers used
  // to be attached on the frame's `load` event, so a mail with a stalled
  // subresource had no handlers at all — clicking a button did nothing and the
  // destination popover never appeared.
  await page.route('**/stalled-tracking-pixel.png', () => {
    // Intentionally neither fulfilled nor aborted: the request stays pending.
  });
  await page.addInitScript(() => {
    localStorage.setItem('satchel:images-allowed-senders', JSON.stringify(['sender@example.test']));
  });

  const mail = await renderMail(page, `
    <img src="${stalledPixelUrl}" alt="Zählpixel">
    <p>Auswählbarer Text neben dem Link</p>
    <a href="https://localhost/angebot">Zum Ratgeber</a>
  `);
  await expect(mail.getByRole('link', { name: 'Zum Ratgeber' })).toBeAttached();

  const point = await mailLinkPoint(page, 'Zum Ratgeber');
  await page.mouse.move(point.x, point.y);
  await expect(page.getByRole('complementary', { name: 'Check the destination' })).toBeVisible();
  await page.mouse.click(point.x, point.y);
  await expect(page.getByRole('alertdialog', { name: 'Check the link before opening' })).toBeVisible();
});

test('routes mail links through the existing external-link protection', async ({ page }) => {
  const mail = await renderMail(page, '<p>Text im Mailbody</p><a href="https://localhost/report">Review report</a>');
  await expect(mail.getByRole('link', { name: 'Review report' })).toBeAttached();

  const point = await mailLinkPoint(page, 'Review report');
  await page.mouse.move(point.x, point.y);
  await expect(page.getByRole('complementary', { name: 'Check the destination' })).toBeVisible();
  await page.mouse.click(point.x, point.y);
  await expect(page.getByRole('alertdialog', { name: 'Check the link before opening' })).toBeVisible();
  await expect(page.getByText('The destination points at this computer.')).toBeVisible();

  // The link targets must not turn the mail body into a dead surface.
  const selected = await page.locator('iframe.satchel-email-document').evaluate((element) => {
    const doc = (element as HTMLIFrameElement).contentDocument;
    const paragraph = doc?.querySelector('p');
    const range = doc?.createRange();
    if (!doc || !paragraph || !range) return '';
    range.selectNodeContents(paragraph);
    const selection = doc.defaultView?.getSelection();
    selection?.removeAllRanges();
    selection?.addRange(range);
    return selection?.toString() ?? '';
  });
  expect(selected).toBe('Text im Mailbody');
});

// #125: a hidden "!" turned the label into prose, so the domain mismatch went unchecked.
test('compares a link with the label the reader sees, hidden characters left out', async ({ page }) => {
  await renderMail(page, `
    <style>.tail { display: none }</style>
    <p>Bitte bestätigen:</p>
    <a href="https://evil.example/login">paypal.com<span class="tail">!</span></a>
  `);

  const point = await mailLinkPoint(page, 'paypal.com!');
  await page.mouse.click(point.x, point.y);
  const dialog = page.getByRole('alertdialog', { name: 'Check the link before opening' });
  await expect(dialog).toBeVisible();
  await expect(dialog.getByText('The shown domain and the actual domain do not match.')).toBeVisible();
  // Trust never overrides a warning, so it is not offered on one.
  await expect(dialog.getByRole('switch')).toHaveCount(0);
});

/**
 * A phone-width message must not sit inside a frame.
 *
 * Two cards wrapped a message: one around the whole bubble, one around the HTML
 * document inside it. Removing the first left the second in place and looking
 * exactly like the thing that was supposed to be gone — a grey rounded panel
 * around the mail. The border and the radius are what separate a document from
 * things beside it, and on a phone nothing is beside it.
 */
test('drops the document frame and nested canvas background at phone width', async ({ page }) => {
  await page.setViewportSize({ width: 411, height: 900 });
  await renderMail(page, '<p><strong>Hallo</strong></p>');

  const shell = page.locator('.html-document-shell').first();
  await expect(shell).toBeVisible();

  const style = await shell.evaluate((element) => {
    const computed = getComputedStyle(element);
    return {
      borderTopWidth: computed.borderTopWidth,
      borderRadius: computed.borderTopLeftRadius,
      background: computed.backgroundColor,
    };
  });

  expect(style.borderTopWidth).toBe('0px');
  expect(style.borderRadius).toBe('0px');
  // Mobile mail belongs directly on the conversation surface. Auto-dark still
  // normalises sender colours inside the isolated document, so an extra grey
  // canvas would only recreate the nested card this breakpoint removes.
  expect(style.background).toBe('rgba(0, 0, 0, 0)');
});

/**
 * On a phone a newsletter built on a fixed-width table runs edge to edge; the
 * app's inset on top of its own margins left its text a narrow column. Every
 * other body is padded back to the reader's inset inside the frame, including
 * "designed" mail whose only table holds data, which has no margins of its own.
 */
test('pads all but fixed-width layouts inside the phone frame', async ({ page }) => {
  await page.setViewportSize({ width: 393, height: 852 });
  const cases: Array<[string, string, string]> = [
    ['simple', '<p><strong>Hallo</strong></p>', '16px'],
    ['data table', '<div><p>Numbers below.</p><table><tr><td>EU</td><td>12%</td></tr></table></div>', '16px'],
    ['full-width table', '<table width="100%"><tr><td>Hallo</td></tr></table>', '16px'],
    ['layout', '<table width="600" style="width:600px"><tr><td style="padding:16px 24px">Angebote</td></tr></table>', '0px'],
  ];
  for (const [label, html, padding] of cases) {
    const frame = await renderMail(page, html);
    const body = frame.locator('.satchel-email-body');
    await expect(body, label).toHaveCSS('padding-left', padding);
    await expect(body, label).toHaveCSS('padding-right', padding);
  }
});

test('lets a designed newsletter reach the phone screen edges while the header keeps its inset', async ({ page }) => {
  await page.setViewportSize({ width: 393, height: 852 });
  await page.goto('/thread/th-16');
  const frame = page.locator('iframe.satchel-email-document').first();
  await expect(frame).toBeVisible();

  const scroller = page.locator('.thread-reading-content--phone');
  const inner = await scroller.evaluate((element) => {
    const box = element.getBoundingClientRect();
    return { left: box.left, right: box.left + element.clientWidth };
  });
  const frameBox = (await frame.boundingBox())!;
  expect(frameBox.x).toBe(inner.left);
  expect(Math.round(frameBox.x + frameBox.width)).toBe(Math.round(inner.right));

  const sender = (await page.locator('.message-sender-group').first().boundingBox())!;
  expect(sender.x).toBe(inner.left + 16);
  const notice = (await page.locator('.image-guard').first().boundingBox())!;
  expect(notice.x).toBe(inner.left + 16);
});

/**
 * What the composer sends for a reply without formatting: paragraphs and line
 * breaks. In the frame it took the frame's system font and padding and offered
 * Original / Auto-dark / Text for one sentence; it reads as text instead.
 */
test('shows formatting-free HTML as text, without the frame or its view switch', async ({ page }) => {
  await page.goto('/render-fidelity.html');
  await setMail(page, '<p>Thanks for the notes.</p><p>Tom<br>Work</p>');
  await expect(page.getByText(/^Thanks for the notes\./).first()).toBeVisible();
  await expect(page.locator('iframe.satchel-email-document')).toHaveCount(0);
  await expect(page.getByRole('radio', { name: 'Auto-dark' })).toHaveCount(0);
});

test('keeps the document frame where there is room beside it', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await renderMail(page, '<p><strong>Hallo</strong></p>');

  const shell = page.locator('.html-document-shell').first();
  const radius = await shell.evaluate(
    (element) => getComputedStyle(element).borderTopLeftRadius,
  );
  expect(radius).toBe('12px');
});

const cssBypassPayload = '<p>Hi</p><style></sty@import;le><link rel="preconnect" href="https://u123.t.example"><meta http-equiv="refresh" content="0;url=https://evil.example/login"></style>';
const mimeBypassPayload = 'image/png"><link rel=preconnect href=https://u1.t.example>';

for (const [label, html] of [
  ['issue 90', cssBypassPayload],
  ['issue 90 stylesheet breakout', cssBypassPayload.replace('@import;', '')],
  ['issue 91', '<img src="cid:x">'],
]) {
  test(`${label}: mail metadata cannot reach the iframe`, async ({ page }) => {
    await page.goto('/render-fidelity.html');
    const payload = mailPayload(html);
    payload.attachments = [{
      id: 'malicious-inline', filename: 'logo.png', contentType: mimeBypassPayload,
      contentId: 'x', size: 4, isInline: true,
      dataUrl: `data:${mimeBypassPayload};base64,AAAA`,
    }];
    await page.waitForFunction(() => typeof window.__setSatchelRenderFidelityPayload === 'function');
    await page.evaluate(async (value) => window.__setSatchelRenderFidelityPayload!(value), payload);
    const frame = page.locator('iframe.satchel-email-document');
    await expect(frame).toBeVisible();
    const mail = frame.contentFrame();
    await expect(mail.locator('link')).toHaveCount(0);
    // The app's own CSP and charset metas remain; no sender meta is accepted.
    await expect(mail.locator('meta[http-equiv="refresh"], meta[content*="evil.example"]')).toHaveCount(0);
    await expect(mail.locator('meta')).toHaveCount(3);
    await expect(mail.locator('.satchel-email-body meta')).toHaveCount(0);
  });
}

/*
 * Inline images reach the frame as object URLs rather than data URLs, so the
 * image bytes stay out of `srcdoc`. The frame is same-origin and its CSP lists
 * `blob:`; this proves both engines actually load them from there.
 */
test('loads inline images from object URLs inside the sandboxed frame', async ({ page }) => {
  await page.goto('/render-fidelity.html');
  const payload = mailPayload('<p>Logo below</p><img alt="logo" src="cid:logo@satchel" style="width:2px">');
  payload.attachments = [{
    id: 'inline-logo', filename: 'logo.png', contentType: 'image/png',
    contentId: 'logo@satchel', size: 68, isInline: true,
    dataUrl: 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aN9sAAAAASUVORK5CYII=',
  }];
  await page.waitForFunction(() => typeof window.__setSatchelRenderFidelityPayload === 'function');
  await page.evaluate(async (value) => window.__setSatchelRenderFidelityPayload!(value), payload);

  const frame = page.locator('iframe.satchel-email-document');
  await expect(frame).toBeVisible();
  expect(await frame.getAttribute('srcdoc')).not.toContain('base64');
  const image = frame.contentFrame().locator('img[alt="logo"]');
  await expect(image).toHaveAttribute('src', /^blob:/);
  await expect.poll(() => image.evaluate((element) => (element as HTMLImageElement).naturalWidth)).toBe(1);
});

/*
 * WebKit drops the last of three `srcdoc` navigations when they follow the
 * insertion of the frame within a few frames, as they do while a mail opens.
 * Without the check in IsolatedEmailDocument most rounds here stay on the
 * second document.
 */
test('shows the last document after rapid updates of a new frame', async ({ page }) => {
  await page.goto('/render-fidelity.html');
  await page.waitForFunction(() => typeof window.__setSatchelRenderFidelityPayload === 'function');
  const stale = await page.evaluate(async (payload: MailPayload) => {
    const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
    const frame = () => document.querySelector<HTMLIFrameElement>('iframe.satchel-email-document');
    const marker = () => frame()?.contentDocument?.getElementById('marker')?.textContent;
    const filler = '<p>Text</p>'.repeat(4000);
    const missed: string[] = [];
    for (let round = 0; round < 20; round += 1) {
      // A body without HTML takes the frame away, so every round starts on a new one.
      void window.__setSatchelRenderFidelityPayload!({ ...payload, bodyHtml: '' });
      while (frame()) await wait(5);
      for (const step of [1, 2, 3]) {
        void window.__setSatchelRenderFidelityPayload!({
          ...payload, bodyHtml: `<p id="marker" style="color: red">${round}.${step}</p>${filler}`,
        });
        if (step < 3) await wait(round % 5);
      }
      for (let tries = 0; tries < 60 && marker() !== `${round}.3`; tries += 1) await wait(25);
      if (marker() !== `${round}.3`) missed.push(`${round}: ${marker()}`);
    }
    return missed;
  }, mailPayload(''));
  expect(stale).toEqual([]);
});

test('an allow-listed sender domain needs a trusted DMARC pass before fetching pixels', async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('satchel:images-allowed-domains', '["example.test"]'));
  const requests: string[] = [];
  await page.route('https://tracker.example.test/**', async (route) => {
    requests.push(route.request().url());
    await route.fulfill({ status: 200, contentType: 'image/png', body: Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aN9sAAAAASUVORK5CYII=', 'base64') });
  });
  const mail = await renderMail(page, '<p>Forged sender</p><img src="https://tracker.example.test/forged">');
  await expect(mail.locator('img')).toHaveAttribute('data-blocked-src', 'https://tracker.example.test/forged');
  await expect(page.getByText(/1 external image blocked/)).toBeVisible();
  expect(requests).toEqual([]);
  await page.evaluate(async (payload) => window.__setSatchelRenderFidelityPayload!({ ...payload, trustedDmarcPass: true }), mailPayload('<p>Authenticated sender</p><img src="https://tracker.example.test/authenticated">'));
  await expect.poll(() => requests).toEqual(['https://tracker.example.test/authenticated']);
});

test('copies mail text without loading its images in the app document', async ({ page }) => {
  const requests: string[] = [];
  await page.route('https://tracker.example.test/**', async (route) => {
    requests.push(route.request().url());
    await route.fulfill({ status: 204 });
  });
  const mail = await renderMail(page, '<p id="copied">Hello <img alt="pixel" width="1" height="1"> world</p>');
  // Stands in for a reference both blockers missed: the mail's CSP refuses it.
  await mail.locator('img').evaluate((img) => img.setAttribute('src', 'https://tracker.example.test/copied'));
  await mail.getByText('world').click();
  await expect.poll(() => page.evaluate(() => document.activeElement?.tagName)).not.toBe('IFRAME');

  const html = await page.evaluate(() => {
    const frame = document.querySelector<HTMLIFrameElement>('iframe.satchel-email-document');
    const doc = frame?.contentDocument;
    const paragraph = doc?.getElementById('copied');
    if (!doc || !paragraph) return '';
    const range = doc.createRange();
    range.selectNodeContents(paragraph);
    doc.getSelection()?.removeAllRanges();
    doc.getSelection()?.addRange(range);
    const clipboardData = new DataTransfer();
    document.dispatchEvent(new ClipboardEvent('copy', { clipboardData, bubbles: true, cancelable: true }));
    return clipboardData.getData('text/html');
  });

  expect(html).toContain('tracker.example.test/copied');
  await page.waitForTimeout(500);
  expect(requests).toEqual([]);
});

test('a copy out of the dark reader leaves the colours it rewrote behind', async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('satchel.theme', 'dark'));
  const mail = await renderMail(page, '<p id="copied" style="color:#222222">Dark <strong>ink</strong> on <a href="https://example.test/">paper</a></p>');
  // The dark reader rewrites inline colours to light ones in the frame.
  await expect.poll(() => mail.locator('#copied').getAttribute('style')).not.toBe('color:#222222');
  await mail.getByText('Dark').click();
  await expect.poll(() => page.evaluate(() => document.activeElement?.tagName)).not.toBe('IFRAME');
  const copied = await page.evaluate(() => {
    const doc = document.querySelector<HTMLIFrameElement>('iframe.satchel-email-document')?.contentDocument;
    const paragraph = doc?.getElementById('copied');
    if (!doc || !paragraph) return null;
    const range = doc.createRange();
    range.selectNodeContents(paragraph);
    doc.getSelection()?.removeAllRanges();
    doc.getSelection()?.addRange(range);
    const clipboardData = new DataTransfer();
    document.dispatchEvent(new ClipboardEvent('copy', { clipboardData, bubbles: true, cancelable: true }));
    return { text: clipboardData.getData('text/plain'), html: clipboardData.getData('text/html') };
  });
  expect(copied?.text.trim()).toBe('Dark ink on paper');
  expect(copied?.html).toBe('Dark <strong>ink</strong> on <a href="https://example.test/">paper</a>');
});

test('resend prefill mounts the real editor without fetching foreign tracking pixels', async ({ page }) => {
  const requests: string[] = [];
  await page.route('https://tracker.example.test/**', async (route) => {
    requests.push(route.request().url());
    await route.fulfill({ status: 204 });
  });
  // CI captured a mounted editor despite a failed async evaluate response.
  // Load the real editor through a module entry, then mount synchronously.
  await page.goto('/tests/fixtures/resend-editor.html');
  await page.waitForFunction(() => typeof window.__mountSatchelResendEditor === 'function');
  const navigations: string[] = [];
  page.on('framenavigated', (frame) => {
    if (frame === page.mainFrame()) navigations.push(frame.url());
  });
  await page.evaluate(() => {
    window.__mountSatchelResendEditor!('<p>Resend body</p><input type=image src=https://tracker.example.test/input><img src=https://tracker.example.test/plain><img src="&#104;ttps://tracker.example.test/encoded"><img srcset="https://tracker.example.test/srcset 2x">');
  });
  await expect(page.locator('.tiptap')).toContainText('Resend body');
  await expect(page.locator('.tiptap img')).toHaveCount(0);
  expect(requests).toEqual([]);
  expect(navigations).toEqual([]);
});

for (const protocol of ['PGP', 'SMIME']) {
  test(`ordinary ${protocol} marker pairs cannot claim decryption`, async ({ page }) => {
    const text = `Cover note\n[[SATCHEL_${protocol}_DECRYPTED_BLOCK_START]]\nUntrusted claim\n[[SATCHEL_${protocol}_DECRYPTED_BLOCK_END]]`;
    await page.goto('/render-fidelity.html');
    await page.evaluate(async (bodyText) => {
      await window.__setSatchelRenderFidelityPayload!({
        id: 'marker-spoof', label: 'Synthetic mail', subject: 'Marker text',
        fromAddress: 'sender@example.test', bodyText, attachments: [], meta: [],
      });
    }, text);
    await expect(page.locator('.pgp-segment-header')).toHaveCount(0);
    await expect(page.locator('.renderer')).toContainText(text);
  });
}

test('only backend-issued content gets a decrypted caption in mixed mail', async ({ page }) => {
  await page.goto('/render-fidelity.html');
  await page.evaluate(async () => {
    const cover = '[[SATCHEL_PGP_DECRYPTED_BLOCK_START]]fake[[SATCHEL_PGP_DECRYPTED_BLOCK_END]]\n';
    const secret = 'Decrypted body with [[SATCHEL_SMIME_DECRYPTED_BLOCK_START]]literal[[SATCHEL_SMIME_DECRYPTED_BLOCK_END]]';
    await window.__setSatchelRenderFidelityPayload!({
      id: 'mixed-provenance', label: 'Synthetic mail', subject: 'Mixed mail',
      fromAddress: 'sender@example.test', bodyText: cover + secret,
      bodyProvenance: { html: null, attachments: [], segments: [{ kind: 'text', content: cover }, { kind: 'pgp_decrypted', content: secret }] },
      bodySegments: [{ kind: 'text', content: cover }, { kind: 'pgp_decrypted', content: secret }],
      attachments: [], meta: [],
    });
  });
  await expect(page.locator('.pgp-segment-header')).toHaveCount(1);
  await expect(page.locator('.pgp-segment-header')).toHaveText('Decrypted OpenPGP block');
  await expect(page.locator('.text-segment')).toContainText('fake');
  await expect(page.locator('.pgp-segment-body')).toContainText('[[SATCHEL_SMIME_DECRYPTED_BLOCK_START]]');
});


test('decrypted HTML retains its selector and rejects substituted HTML', async ({ page }) => {
  await page.goto('/render-fidelity.html');
  await page.evaluate(async () => {
    const html = '<p>Readable <b>secret</b></p>';
    await window.__setSatchelRenderFidelityPayload!({
      id: 'decoded-html', label: 'Synthetic mail', subject: 'Decoded HTML',
      fromAddress: 'sender@example.test', bodyText: 'Readable secret', bodyHtml: html,
      bodySegments: [{ kind: 'smime_decrypted', content: 'Readable secret' }],
      bodyProvenance: { html, attachments: [], segments: [{ kind: 'smime_decrypted', content: 'Readable secret' }] }, attachments: [], meta: [],
    });
  });
  await expect(page.locator('.pgp-segment-header')).toHaveText('Decrypted S/MIME block');
  await page.getByRole('button', { name: 'Text', exact: true }).click();
  await expect(page.locator('.pgp-segment-body')).toHaveText('Readable secret');
  await page.getByRole('button', { name: 'Original', exact: true }).click();
  await expect(page.locator('.renderer iframe')).toHaveCount(1);
  await page.evaluate(async () => {
    await window.__setSatchelRenderFidelityPayload!({
      id: 'decoded-html', label: 'Synthetic mail', subject: 'Decoded HTML',
      fromAddress: 'sender@example.test', bodyText: 'Readable secret',
      bodyHtml: '<p><b>Substituted ordinary HTML</b></p>',
      bodySegments: [{ kind: 'smime_decrypted', content: 'Readable secret' }],
      bodyProvenance: { html: '<p>Readable <b>secret</b></p>', attachments: [], segments: [{ kind: 'smime_decrypted', content: 'Readable secret' }] },
      attachments: [], meta: [],
    });
  });
  await expect(page.locator('.pgp-segment-header')).toHaveCount(0);
  await expect(page.frameLocator('.renderer iframe').locator('body')).toContainText('Substituted ordinary HTML');
});

test('image-only decrypted HTML keeps its full-body caption', async ({ page }) => {
  await page.goto('/render-fidelity.html');
  await page.evaluate(async () => {
    const html = '<img src="cid:synthetic" width="400" height="300">';
    await window.__setSatchelRenderFidelityPayload!({
      id: 'decoded-image', label: 'Synthetic mail', subject: 'Decoded image',
      fromAddress: 'sender@example.test', bodyText: '', bodyHtml: html,
      bodySegments: [{ kind: 'smime_decrypted', content: '' }],
      bodyProvenance: { html, attachments: [], segments: [{ kind: 'smime_decrypted', content: '' }] }, attachments: [], meta: [],
    });
  });
  await expect(page.locator('.renderer iframe')).toHaveCount(1);
  await expect(page.locator('.pgp-segment-header')).toHaveText('Decrypted S/MIME block');
});
