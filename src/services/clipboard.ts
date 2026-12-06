import { backendSupportsNativeCommands } from '@/services/backend/native';

/**
 * Natively wherever the app runs in a shell: WebKit refuses
 * `navigator.clipboard.writeText` once fetching a body has used up the
 * click's user gesture, on the phone as on the desktop.
 */
export async function writeClipboardText(text: string): Promise<void> {
  if (backendSupportsNativeCommands()) {
    try {
      const { writeText } = await import('@tauri-apps/plugin-clipboard-manager');
      await writeText(text);
      return;
    } catch (error) {
      if (!navigator.clipboard) throw error;
    }
  }
  await navigator.clipboard.writeText(text);
}

/**
 * The clipboard as plain text, or null when it holds none or cannot be read.
 *
 * Natively through the clipboard plugin: WKWebView answers
 * `navigator.clipboard.readText()` with a "Paste" popup the user must click.
 */
export async function readClipboardText(): Promise<string | null> {
  try {
    if (backendSupportsNativeCommands()) {
      const { readText } = await import('@tauri-apps/plugin-clipboard-manager');
      return await readText();
    }
    return await navigator.clipboard.readText();
  } catch {
    return null;
  }
}
