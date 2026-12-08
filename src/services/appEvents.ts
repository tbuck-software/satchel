import { backendSupportsNativeCommands } from './backend/native';

/**
 * Subscribing to a Rust event, without a component importing `@tauri-apps`.
 *
 * The disposer is returned rather than the listener handle so a caller cannot
 * hold on to anything else — a listener that outlives its component is the
 * failure this indirection is meant to make hard.
 *
 * Outside a Tauri webview (the mock backend) the same names are served by
 * [`emitLocalBackendEvent`], so a screen listens the same way in both.
 */
const local = new EventTarget();

export function emitLocalBackendEvent<T>(event: string, payload?: T): void {
  local.dispatchEvent(new CustomEvent<T | undefined>(event, { detail: payload }));
}

export async function listenToBackend<T>(
  event: string,
  handler: (payload: T) => void,
): Promise<() => void> {
  if (!backendSupportsNativeCommands()) {
    const onLocal = (message: Event) => handler((message as CustomEvent<T>).detail);
    local.addEventListener(event, onLocal);
    return () => local.removeEventListener(event, onLocal);
  }
  const { listen } = await import('@tauri-apps/api/event');
  return listen<T>(event, (message) => handler(message.payload));
}
