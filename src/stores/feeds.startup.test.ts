import { readFileSync, readdirSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';

/*
 * The feed store is in the startup graph (bootstrap and the thread store read
 * it). Everything that changes subscriptions lives in feedsManagement.ts, which
 * only the Feeds settings page may import, so it stays out of the main bundle.
 */
const root = join(process.cwd(), 'src');

function sources(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) return sources(path);
    return /\.(ts|vue)$/.test(name) && !name.includes('.test.') ? [path] : [];
  });
}

describe('feed store split', () => {
  it('keeps the management calls out of the startup store', () => {
    const store = readFileSync(join(root, 'stores/feeds.ts'), 'utf8');
    for (const call of [
      'backendCreateSource', 'backendUpdateSource', 'backendDeleteSource', 'backendPollSource',
      'backendImportOpml', 'backendExportOpml', 'backendPreviewFeed',
    ]) {
      expect(store, call).not.toContain(call);
    }
  });

  it('keeps the admin calls out of the backend barrel, which the startup graph reaches', () => {
    const barrel = readFileSync(join(root, 'services/backend/index.ts'), 'utf8');
    expect(barrel).not.toContain('sourcesAdmin');
    expect(barrel).not.toContain('webhooksAdmin');
  });

  it('lets only the Feeds settings page import the management module', () => {
    const importers = sources(root)
      .filter((file) => /stores\/feedsManagement['"]/.test(readFileSync(file, 'utf8')))
      .map((file) => file.slice(root.length + 1));
    expect(importers).toEqual(['components/settings/FeedsSettings.vue']);
  });
});
