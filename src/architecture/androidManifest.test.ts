// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';

const manifest = new DOMParser().parseFromString(
  readFileSync('src-tauri/gen/android/app/src/main/AndroidManifest.xml', 'utf8'),
  'application/xml',
);

describe('Android manifest receivers', () => {
  // The system and the app itself reach them anyway; exporting one lets any app trigger it.
  it('exports none', () => {
    const receivers = Array.from(manifest.getElementsByTagName('receiver'));
    expect(receivers.map((node) => node.getAttribute('android:name')))
      .toContain('.background.BootRescheduleReceiver');
    expect(receivers.filter((node) => node.getAttribute('android:exported') !== 'false')).toEqual([]);
  });
});
