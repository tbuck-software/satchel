import { fileURLToPath } from 'node:url';
import { defineConfig } from '@playwright/test';

const smokePort = process.env.SATCHEL_SMOKE_PORT ?? '4178';
const smokeBaseUrl = `http://127.0.0.1:${smokePort}`;

export default defineConfig({
  testDir: '.',
  testMatch: ['account-visibility.pw.ts', 'composer.pw.ts', 'compose-drag.pw.ts', 'core-flows.pw.ts', 'email-rendering.pw.ts', 'sync-progress.pw.ts', 'settings-layout.pw.ts', 'attachment-preview.pw.ts', 'mail-keyboard.pw.ts', 'thread-print.pw.ts', 'thread-menu.pw.ts', 'thread-row-layout.pw.ts', 'a11y.pw.ts', 'sheet-interactions.pw.ts', 'responsive-shell.pw.ts', 'responsive-search.pw.ts', 'failure-visibility.pw.ts', 'topic-memberships.pw.ts', 'i18n-chunks.pw.ts', 'translation.pw.ts', 'tasks.pw.ts', 'free-busy.pw.ts', 'mail-merge.pw.ts', 'labs-chats.pw.ts', 'reader-copy.pw.ts'],
  fullyParallel: false,
  // Tests are isolated (fresh context and in-page mock state). One worker stays the local default; CI shards and raises it.
  workers: Number(process.env.SATCHEL_SMOKE_WORKERS ?? 1),
  reporter: 'line',
  // Keep independent checkouts from deleting each other's traces and results.
  outputDir: process.env.SATCHEL_SMOKE_OUTPUT_DIR ?? fileURLToPath(new URL('../output/playwright/smoke', import.meta.url)),
  /*
   * Playwright considers Vite ready after the HTML endpoint responds. On a
   * cold cache Vite still has to transform the main client module graph, which
   * can take longer than Playwright's 30-second default on external volumes.
   */
  timeout: 120_000,
  /*
   * The mock dev server occasionally misses the first navigation after a cold
   * start, which shows up as a beforeEach timeout rather than an assertion
   * failure. One retry keeps that flake from blocking local installs.
   */
  retries: 1,
  use: {
    baseURL: smokeBaseUrl,
    browserName: 'chromium',
    /*
     * The suite asserts against English copy. `en` is the default locale, but
     * pinning the browser language keeps the run independent of whoever's
     * machine it starts on.
     */
    locale: 'en-US',
    viewport: { width: 1440, height: 900 },
    trace: 'retain-on-failure',
  },
  projects: [
    { name: 'chromium' },
    /*
     * The mail renderer additionally runs in WebKit, because that is the engine
     * the app ships on: Tauri uses WKWebView on macOS. The two disagree exactly
     * where this renderer lives — WebKit runs no event listener registered on
     * the document of a frame sandboxed without `allow-scripts`. Mail links were
     * dead in every build from 2026-07-17 on while this suite stayed green in
     * Chromium alone.
     */
    {
      name: 'webkit-mail',
      testMatch: ['account-visibility.pw.ts', 'composer.pw.ts', 'compose-drag.pw.ts', 'email-rendering.pw.ts', 'sync-progress.pw.ts', 'settings-layout.pw.ts', 'attachment-preview.pw.ts', 'mail-keyboard.pw.ts', 'sheet-interactions.pw.ts', 'failure-visibility.pw.ts', 'topic-memberships.pw.ts', 'i18n-chunks.pw.ts', 'translation.pw.ts', 'thread-menu.pw.ts', 'thread-row-layout.pw.ts', 'reader-copy.pw.ts'],
      use: { browserName: 'webkit' },
    },
  ],
  webServer: {
    command: `pnpm run dev:mock --host 127.0.0.1 --port ${smokePort}`,
    url: smokeBaseUrl,
    reuseExistingServer: !process.env.CI,
    timeout: 120_000,
  },
});
