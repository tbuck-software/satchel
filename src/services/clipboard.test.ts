// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { writeClipboardText } from './clipboard';

const clipboard = vi.hoisted(() => ({ native: false, writeText: vi.fn() }));
vi.mock('@/services/backend/native', () => ({ backendSupportsNativeCommands: () => clipboard.native }));
vi.mock('@tauri-apps/plugin-clipboard-manager', () => ({ writeText: clipboard.writeText }));

afterEach(() => {
  clipboard.native = false;
  clipboard.writeText.mockReset();
  vi.unstubAllGlobals();
});

describe('clipboard writes', () => {
  it('uses the native plugin in the desktop and mobile shell, after asynchronous body loading', async () => {
    clipboard.native = true;
    const browserWrite = vi.fn();
    vi.stubGlobal('navigator', { clipboard: { writeText: browserWrite } });
    await writeClipboardText('Complete message');
    expect(clipboard.writeText).toHaveBeenCalledWith('Complete message');
    expect(browserWrite).not.toHaveBeenCalled();
  });

  it('falls back to the browser clipboard when the plugin refuses', async () => {
    clipboard.native = true;
    clipboard.writeText.mockRejectedValue(new Error('not allowed'));
    const browserWrite = vi.fn();
    vi.stubGlobal('navigator', { clipboard: { writeText: browserWrite } });
    await writeClipboardText('Complete message');
    expect(browserWrite).toHaveBeenCalledWith('Complete message');
  });

  it('uses the browser clipboard on the web', async () => {
    const writeText = vi.fn();
    vi.stubGlobal('navigator', { clipboard: { writeText } });
    await writeClipboardText('Complete message');
    expect(writeText).toHaveBeenCalledWith('Complete message');
    expect(clipboard.writeText).not.toHaveBeenCalled();
  });
});
