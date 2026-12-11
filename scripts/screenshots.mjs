#!/usr/bin/env node
// Product screenshots from the mock build: pnpm run screenshots -- --out <dir> [--locale de|en] [--only inbox,phone].
import { spawn } from 'node:child_process';
import { mkdir } from 'node:fs/promises';
import { createServer } from 'node:net';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from '@playwright/test';

const ROOT = fileURLToPath(new URL('..', import.meta.url));
const DESKTOP = { viewport: { width: 1280, height: 800 }, deviceScaleFactor: 2 };
const PHONE = { viewport: { width: 390, height: 844 }, deviceScaleFactor: 3, isMobile: true, hasTouch: true };
// Mock data the shots lean on (src/data/mock.ts).
const SEARCH_TERM = 'Staging';

/**
 * @typedef {{ out: string, locale: string, only: string[] }} Options
 * @typedef {{ device: import('@playwright/test').BrowserContextOptions, theme: 'light' | 'dark',
 *   act: (page: import('@playwright/test').Page) => Promise<void> }} Shot
 */

/** Each shot: device, theme, and what it does once the Inbox is up. @type {Record<string, Shot>} */
const SHOTS = {
  inbox: { device: DESKTOP, theme: 'light', async act() {} },
  search: { device: DESKTOP, theme: 'light', async act(page) {
    await page.keyboard.press('ControlOrMeta+k');
    const palette = page.getByRole('dialog').first();
    await palette.waitFor();
    await page.keyboard.type(SEARCH_TERM);
    await palette.getByRole('option').first().waitFor();
  } },
  composer: { device: DESKTOP, theme: 'light', async act(page) {
    // The open conversation keeps a reply draft; `r` resumes it with recipients and text.
    await page.keyboard.press('r');
    await page.locator('[data-composer-surface] .compose .ProseMirror').first().waitFor({ timeout: 60_000 });
  } },
  shortcuts: { device: DESKTOP, theme: 'light', async act(page) {
    await page.keyboard.press('Shift+?');
    await page.getByRole('dialog').first().waitFor();
  } },
  phone: { device: PHONE, theme: 'dark', async act() {} },
};

/** @param {string[]} argv @returns {Options} */
function parseArgs(argv) {
  /** @type {{ out: string | undefined, locale: string, only: string[] }} */
  const options = { out: undefined, locale: 'de', only: Object.keys(SHOTS) };
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    const value = () => {
      const next = argv[++index];
      if (next === undefined || next.startsWith('--')) throw new Error(`${arg} needs a value`);
      return next;
    };
    if (arg === '--') continue;
    if (arg === '--out') options.out = resolve(value());
    else if (arg === '--locale') options.locale = value();
    else if (arg === '--only') options.only = value().split(',').map((name) => name.trim()).filter(Boolean);
    else throw new Error(`unknown flag ${JSON.stringify(arg)} (known: --out <dir>, --locale de|en, --only ${Object.keys(SHOTS).join(',')})`);
  }
  if (!options.out) throw new Error('--out <dir> is required');
  if (!['de', 'en'].includes(options.locale)) throw new Error('--locale is de or en');
  const unknown = options.only.filter((name) => !Object.hasOwn(SHOTS, name));
  if (unknown.length) throw new Error(`unknown shot(s): ${unknown.join(', ')}`);
  return { ...options, out: options.out };
}

/** @returns {Promise<number>} */
function freePort() {
  return new Promise((resolvePort, reject) => {
    const server = createServer().listen(0, '127.0.0.1', () => {
      const { port } = /** @type {import('node:net').AddressInfo} */ (server.address());
      server.close(() => resolvePort(port));
    }).on('error', reject);
  });
}

// `--bypass-lock`: a dev:mock the user already runs must not stop the shots.
/** @param {number} port */
async function startServer(port) {
  const child = spawn('pnpm', ['run', 'dev:mock', '--host', '127.0.0.1', '--port', String(port), '--strictPort', '--bypass-lock'], {
    cwd: ROOT, stdio: ['ignore', 'ignore', 'inherit'], detached: true,
  });
  const url = `http://127.0.0.1:${port}`;
  for (const deadline = Date.now() + 120_000; Date.now() < deadline;) {
    if (child.exitCode !== null) throw new Error(`dev:mock exited with ${child.exitCode}`);
    if (await fetch(url).then((response) => response.ok, () => false)) return { url, stop: () => process.kill(-child.pid) };
    await new Promise((resolveWait) => setTimeout(resolveWait, 250));
  }
  process.kill(-child.pid);
  throw new Error('dev:mock did not answer within two minutes');
}

/**
 * @param {import('@playwright/test').Browser} browser
 * @param {string} url
 * @param {string} name
 * @param {Shot} shot
 * @param {Options} options
 */
async function capture(browser, url, name, shot, options) {
  const context = await browser.newContext({
    ...shot.device, locale: options.locale === 'de' ? 'de-DE' : 'en-US', colorScheme: shot.theme, reducedMotion: 'reduce',
  });
  await context.addInitScript(({ locale, theme }) => {
    localStorage.setItem('satchel.locale', locale);
    localStorage.setItem('satchel.theme', theme);
    localStorage.setItem('satchel.onboardingComplete', 'true');
  }, { locale: options.locale, theme: shot.theme });
  const page = await context.newPage();
  // A cold dev server transforms the whole module graph on the first visit.
  await page.goto(`${url}/inbox`, { timeout: 120_000 });
  await page.locator('[role="option"]').first().waitFor({ timeout: 120_000 });
  await page.waitForLoadState('networkidle');
  await shot.act(page);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForTimeout(400);
  const file = join(options.out, `${name}.png`);
  await page.screenshot({ path: file });
  await context.close();
  console.log(`[screenshots] ${file}`);
}

const options = parseArgs(process.argv.slice(2));
await mkdir(options.out, { recursive: true });
const server = await startServer(await freePort());
const browser = await chromium.launch();
try {
  for (const name of options.only) await capture(browser, server.url, name, SHOTS[name], options);
} finally {
  await browser.close();
  server.stop();
}
