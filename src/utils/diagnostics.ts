import { backendRecordFrontendDiagnostic } from '@/services/backend/misc';

interface CacheStats {
  threadCount: number;
  messageCount: number;
  bodyChars: number;
}

interface MemoryPerformance extends Performance {
  memory?: {
    usedJSHeapSize?: number;
  };
}

export type DiagnosticLevel = 'info' | 'warn' | 'error';

export function recordFrontendDiagnostic(
  event: string,
  detail: string,
  cache?: CacheStats,
  level: DiagnosticLevel = 'info',
): void {
  const collectDom = event.startsWith('messages.') && typeof document !== 'undefined';
  const memory = (globalThis.performance as MemoryPerformance | undefined)?.memory;
  void backendRecordFrontendDiagnostic({
    event,
    detail,
    cacheThreads: cache?.threadCount ?? 0,
    cachedMessages: cache?.messageCount ?? 0,
    bodyChars: cache?.bodyChars ?? 0,
    domNodes: collectDom ? document.getElementsByTagName('*').length : 0,
    iframeCount: collectDom ? document.getElementsByTagName('iframe').length : 0,
    renderedMailCount: collectDom ? document.querySelectorAll('.satchel-email-document').length : 0,
    jsHeapBytes: memory?.usedJSHeapSize ?? 0,
    level,
  }).catch(() => {
    // Diagnostics must never interfere with mail navigation.
  });
}

const CLICK_TARGETS = [
  'button',
  'a',
  'summary',
  'input',
  'select',
  'textarea',
  '[role="button"]',
  '[role="link"]',
  '[role="menuitem"]',
  '[role="tab"]',
].join(', ');

// Mail content and the lists built from it: never named in the log.
const NEVER_LOGGED = '.satchel-email-hotspots, [role="option"], [role="listbox"], [data-thread-message-id]';

/** A stable id the component chose, else the element's kind. Never its text. */
export function describeClickTarget(target: Element): string | null {
  if (target.closest(NEVER_LOGGED)) return null;
  const id = target.closest('[data-diagnostic-id]')?.getAttribute('data-diagnostic-id')?.trim();
  if (id && /^[\w.:-]{1,80}$/.test(id)) return `id=${id}`;
  const role = target.getAttribute('role');
  return `kind=${role && /^[\w-]{1,20}$/.test(role) ? role : target.tagName.toLowerCase()}`;
}

export function installInteractionDiagnostics(): void {
  if (typeof document === 'undefined') {
    return;
  }

  document.addEventListener('click', (event) => {
    const target = event.target instanceof Element ? event.target.closest(CLICK_TARGETS) : null;
    if (!target) {
      return;
    }
    const description = describeClickTarget(target);
    if (description) recordFrontendDiagnostic('ui.click', description);
  }, { capture: true });
}
