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

  // The Kotlin test calls onReceive directly, so only this catches a dropped action.
  it('reschedules reminders on boot, update and the exact-alarm grant', () => {
    const receiver = Array.from(manifest.getElementsByTagName('receiver'))
      .find((node) => node.getAttribute('android:name') === '.background.BootRescheduleReceiver');
    const actions = Array.from(receiver?.getElementsByTagName('action') ?? [])
      .map((node) => node.getAttribute('android:name'));
    expect(actions).toEqual(expect.arrayContaining([
      'android.intent.action.BOOT_COMPLETED',
      'android.intent.action.MY_PACKAGE_REPLACED',
      'android.app.action.SCHEDULE_EXACT_ALARM_PERMISSION_STATE_CHANGED',
    ]));
  });
});
