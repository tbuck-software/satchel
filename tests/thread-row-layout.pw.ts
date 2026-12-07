import { expect, test, type Page } from './mock-contract.fixture';

// Mock thread ages are relative to now, so the rows in view (and whether one of
// them has a truncated subject) would shift with the time of day the suite runs.
test.beforeEach(async ({ page }) => {
  await page.clock.setFixedTime(new Date('2026-12-07T12:00:00'));
});

test('keeps inbox columns aligned after resizing and hovering a row', async ({ page }) => {
  await page.goto('/');
  const rows = page.locator('.thread-row');
  await expect(rows.nth(1)).toBeVisible();

  const divider = page.getByRole('separator', { name: 'Adjust the message list width' });
  await expect(divider).toBeVisible();
  const first = rows.first();
  const second = rows.nth(1);
  const alignment = () => rows.evaluateAll((elements) => elements.slice(0, 2).map((row) => {
    const start = row.getBoundingClientRect().left;
    return [
      row.querySelector('.thread-row__avatar')!.getBoundingClientRect().left - start,
      row.querySelector('.thread-row-header')!.getBoundingClientRect().left - start,
    ];
  }));
  const surface = second.locator('[data-swipe-surface]');
  const actions = second.locator('.list-row-meta__actions');

  // Cross the compact-row width in both directions. The desktop WebKit can
  // leave the old paint on an idle composited row until hover.
  await divider.press('Home');
  await expect(surface).toHaveCSS('padding-left', '9px');
  await expect.poll(alignment).toEqual([[9, 54], [9, 54]]);
  await divider.press('Shift+ArrowRight');
  await expect(surface).toHaveCSS('padding-left', '12px');
  await expect.poll(alignment).toEqual([[12, 60], [12, 60]]);

  await second.hover();
  await expect(actions).toHaveCSS('opacity', '1');
  expect(await alignment()).toEqual([[12, 60], [12, 60]]);
  await second.locator('.thread-row-header').click();
  await expect(second).toHaveAttribute('aria-selected', 'true');
  await divider.hover();
  await expect(actions).toHaveCSS('opacity', '0');
  expect(await alignment()).toEqual([[12, 60], [12, 60]]);

  // No layer is needed for either resting row, including the open one.
  for (const row of [first, second]) {
    const restingSurface = row.locator('[data-swipe-surface]');
    await expect(restingSurface).toHaveCSS('transform', 'none');
    await expect(restingSurface).toHaveCSS('will-change', 'auto');
  }

  await divider.press('Home');
  await expect.poll(alignment).toEqual([[9, 54], [9, 54]]);
});

/**
 * Starts recording, on every animation frame, where each listed row puts its
 * avatar, sender, subject and snippet, relative to the list's left edge.
 */
async function recordRowStarts(page: Page, keys: string[]) {
  await page.evaluate((rowKeys) => {
    const scroller = document.querySelector('.thread-list-scroller')!;
    const left = (row: Element, selector: string) =>
      Math.round((row.querySelector(selector)!.getBoundingClientRect().left
        - scroller.getBoundingClientRect().left) * 4) / 4;
    const frames: Record<string, string>[] = [];
    const state = { frames, running: true };
    (window as unknown as { rowStarts: typeof state }).rowStarts = state;
    const sample = () => {
      if (!state.running) return;
      const frame: Record<string, string> = {};
      for (const key of rowKeys) {
        const row = document.querySelector(`[data-list-target-key="${key}"]`);
        frame[key] = row
          ? [
            left(row, '.thread-row__avatar'),
            left(row, '.thread-row-header'),
            left(row, '.thread-row-header + div'),
            left(row, '.thread-row-header + div + div'),
          ].join(' ')
          : 'missing';
      }
      frames.push(frame);
      requestAnimationFrame(sample);
    };
    requestAnimationFrame(sample);
  }, keys);
  return async () => page.evaluate(() => {
    const state = (window as unknown as { rowStarts: { frames: Record<string, string>[]; running: boolean } }).rowStarts;
    state.running = false;
    return state.frames;
  });
}

/*
 * The macOS bug was visible as a jump during the change, not in a settled
 * state: idle rows kept a 12px inset while a hovered one took 9px. Measure
 * every frame through each change, at the real narrow column (364) too.
 */
for (const listWidth of [320, 364, 408]) {
  test(`keeps row starts still through hover and selection at a ${listWidth}px list`, async ({ page }) => {
    await page.addInitScript((width) => {
      localStorage.setItem('satchel.ui.threadListWidth', String(width));
    }, listWidth);
    await page.goto('/');
    const rows = page.locator('.thread-list-scroller [role="listbox"] .thread-row');
    await expect(rows.nth(3)).toBeVisible();
    const keys = await rows.evaluateAll((elements) => elements
      .filter((row) => row.getBoundingClientRect().bottom < window.innerHeight)
      .map((row) => row.getAttribute('data-list-target-key')!));
    expect(keys.length).toBeGreaterThanOrEqual(4);
    // A long subject is cut at rest and runs under the hover actions.
    expect(await rows.evaluateAll((elements) => elements.some((row) => {
      const subject = row.querySelector<HTMLElement>('.thread-row-header + div > span')!;
      return row.getBoundingClientRect().bottom < window.innerHeight
        && subject.scrollWidth > subject.clientWidth;
    }))).toBe(true);

    const row = (index: number) => page.locator(`[data-list-target-key="${keys[index]}"]`);
    const away = async () => {
      const reader = await page.locator('.detail-pane').boundingBox();
      await page.mouse.move(reader!.x + reader!.width / 2, reader!.y + 200, { steps: 4 });
    };
    const over = async (index: number) => {
      const box = await row(index).boundingBox();
      await page.mouse.move(box!.x + box!.width * 0.6, box!.y + box!.height / 2, { steps: 6 });
    };
    // Longer than every row transition (--duration-slow, 280ms).
    const settle = () => page.waitForTimeout(400);

    await away();
    const stop = await recordRowStarts(page, keys);
    // normal -> hover -> normal, across every row
    for (const index of keys.keys()) {
      await over(index); await settle();
    }
    await away(); await settle();
    // open -> hover -> open
    await row(1).locator('.thread-row-header').click();
    await expect(row(1)).toHaveAttribute('aria-selected', 'true');
    await away(); await settle();
    await over(1); await settle();
    await over(0); await settle();
    await over(1); await settle();
    await away(); await settle();
    // checked -> hover -> checked
    await row(2).locator('[data-test="thread-row-check"]').click();
    await expect(row(2).locator('.thread-row__checked')).toBeVisible();
    await away(); await settle();
    await over(2); await settle();
    await away(); await settle();
    const frames = await stop();

    expect(frames.length).toBeGreaterThan(60);
    for (const key of keys) {
      const starts = new Set(frames.map((frame) => frame[key]));
      expect([...starts], `row ${key} moved`).toHaveLength(1);
      expect([...starts][0]).not.toBe('missing');
    }
  });
}

/*
 * With "show scroll bars automatically", macOS swaps the classic 6px bar for
 * an overlay one when the input device changes. At a 364px list that moved the
 * content box across the old 360px row breakpoint, so every row jumped 6px
 * with an unchanged column.
 */
test('keeps row starts still when the scrollbar becomes an overlay', async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('satchel.ui.threadListWidth', '364'));
  await page.goto('/');
  const scroller = page.locator('.thread-list-scroller');
  const rows = scroller.locator('[role="listbox"] .thread-row');
  await expect(rows.nth(3)).toBeVisible();
  const keys = await rows.evaluateAll((elements) => elements
    .filter((row) => row.getBoundingClientRect().bottom < window.innerHeight)
    .map((row) => row.getAttribute('data-list-target-key')!));
  const widths = () => scroller.evaluate((element: HTMLElement) => [element.offsetWidth, element.clientWidth]);
  const [column, content] = await widths();
  expect(column - content).toBeGreaterThan(0);

  const stop = await recordRowStarts(page, keys);
  const overlay = await page.addStyleTag({
    content: '.thread-list-scroller::-webkit-scrollbar { width: 0; } .thread-list-scroller { scrollbar-width: none; }',
  });
  await expect.poll(widths).toEqual([column, column]);
  const box = await rows.nth(1).boundingBox();
  await page.mouse.move(box!.x + box!.width * 0.6, box!.y + box!.height / 2, { steps: 6 });
  await page.waitForTimeout(400);
  await page.mouse.move(box!.x + box!.width + 200, box!.y, { steps: 4 });
  await overlay.evaluate((style) => (style as HTMLStyleElement).remove());
  await expect.poll(widths).toEqual([column, content]);
  await page.waitForTimeout(400);
  const frames = await stop();

  for (const key of keys) {
    expect(new Set(frames.map((frame) => frame[key])).size, `row ${key} moved`).toBe(1);
  }
});
