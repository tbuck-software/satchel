import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it } from 'vitest';

const collect = fileURLToPath(new URL('./collect-release.mjs', import.meta.url));
/** @type {string[]} */
const roots = [];

/** @param {string} target @param {Record<string, string>} files paths relative to the bundle folder */
function collectFrom(target, files) {
  const root = mkdtempSync(join(tmpdir(), 'satchel-collect-release-'));
  roots.push(root);
  mkdirSync(join(root, 'output'));
  writeFileSync(join(root, 'output/release-plan.json'), JSON.stringify({ version: '0.1.2-nightly.42' }));
  for (const [path, content] of Object.entries(files)) {
    const file = join(root, 'target', target, 'release/bundle', path);
    mkdirSync(dirname(file), { recursive: true });
    writeFileSync(file, content);
  }
  execFileSync(process.execPath, [collect, target], { cwd: root, stdio: 'pipe' });
  return join(root, 'output/release-artifacts', target);
}

afterEach(() => {
  for (const root of roots.splice(0)) rmSync(root, { recursive: true, force: true });
});

describe('collecting release artifacts', () => {
  it('takes the signed AppImage and ignores the linuxdeploy tools beside it', () => {
    const out = collectFrom('x86_64-unknown-linux-gnu', {
      'appimage/Satchel_0.1.2_amd64.AppImage': 'app',
      'appimage/Satchel_0.1.2_amd64.AppImage.sig': 'sig',
      'appimage/tools/linuxdeploy-x86_64.AppImage': 'tool',
      'appimage/tools/linuxdeploy-plugin-appimage-x86_64.AppImage': 'tool',
      'appimage/Satchel.AppDir/usr/bin/other.AppImage': 'tool',
    });
    expect(readdirSync(out).sort()).toEqual([
      'Satchel-linux-x64-SHA256SUMS', 'Satchel-linux-x64.AppImage', 'Satchel-linux-x64.AppImage.sig', 'linux-x86_64.json',
    ]);
    expect(readFileSync(join(out, 'Satchel-linux-x64.AppImage'), 'utf8')).toBe('app');
  });

  it('takes the macOS updater from macos and the disk image from dmg', () => {
    const out = collectFrom('aarch64-apple-darwin', {
      'macos/Satchel.app/Contents/Info.plist': 'plist',
      'macos/Satchel.app.tar.gz': 'app',
      'macos/Satchel.app.tar.gz.sig': 'sig',
      'dmg/Satchel_0.1.2_aarch64.dmg': 'dmg',
    });
    expect(readFileSync(join(out, 'Satchel-mac-arm64.app.tar.gz'), 'utf8')).toBe('app');
    expect(readFileSync(join(out, 'Satchel-mac-arm64.dmg'), 'utf8')).toBe('dmg');
  });

  it('refuses an updater without a signature', () => {
    expect(() => collectFrom('x86_64-pc-windows-msvc', { 'nsis/Satchel_0.1.2_x64-setup.exe': 'app' }))
      .toThrow(/Expected one signed -setup.exe updater in nsis/);
  });

  it('refuses two signed updaters instead of picking one', () => {
    expect(() => collectFrom('x86_64-unknown-linux-gnu', {
      'appimage/Satchel_0.1.1_amd64.AppImage': 'old',
      'appimage/Satchel_0.1.1_amd64.AppImage.sig': 'sig',
      'appimage/Satchel_0.1.2_amd64.AppImage': 'new',
      'appimage/Satchel_0.1.2_amd64.AppImage.sig': 'sig',
    })).toThrow(/found 2/);
  });
});
