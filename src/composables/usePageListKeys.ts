import { onBeforeUnmount, onMounted, type Ref } from 'vue';
import { pageKeyBlocked } from '@/composables/pageKeys';
import { effectiveBindings, matchesKeybinding } from '@/config/keybindings';
import { useSettingsStore } from '@/stores/settings';

/** Marks a row; the value is the id handed to the callbacks. */
export const PAGE_ROW_ATTR = 'data-page-row';

export interface PageListKeysOptions {
  /** Holds every row, in reading order. */
  container: Ref<HTMLElement | null>;
  /** The row the view already treats as current (the previewed draft), if any. */
  current?: () => string;
  /** The cursor landed on this row. */
  onMove?: (id: string) => void;
  /** Enter or the open key. */
  open?: (id: string) => void;
  /** `#`, Delete or Backspace. */
  remove?: (id: string) => void;
}

/**
 * j/k, Enter and Delete for a page that lists things which are not mail
 * (Drafts, Outbox, Contacts) and so has no thread selection to drive.
 *
 * Listens in the capture phase, like Tasks: the global handler must not see a
 * key this page answered. Only keys aimed at a row, or at nothing, count — a
 * focused toolbar button keeps its own Enter.
 */
export function usePageListKeys(options: PageListKeysOptions) {
  const settings = useSettingsStore();
  let cursor = '';
  /** Where the cursor was when its row vanished, so the next row takes over. */
  let lastIndex = -1;

  const selector = `[${PAGE_ROW_ATTR}]`;
  const idOf = (el: HTMLElement) => el.getAttribute(PAGE_ROW_ATTR) ?? '';
  const rowOf = (target: EventTarget | null) =>
    (target as HTMLElement | null)?.closest?.<HTMLElement>(selector) ?? null;
  // Nothing interactive has focus: the body, or a plain container such as the main landmark.
  const isBody = (target: EventTarget | null) => {
    if (target === document.body || target === document.documentElement) return true;
    return !(target as HTMLElement | null)?.closest?.(
      'button, a, input, select, textarea, summary, [role], [tabindex], [contenteditable]'
    );
  };
  const bound = (event: KeyboardEvent, action: string) =>
    effectiveBindings(action, settings).some((binding) => matchesKeybinding(event, binding));

  function rows(): HTMLElement[] {
    return Array.from(options.container.value?.querySelectorAll<HTMLElement>(selector) ?? []);
  }

  function indexOfCurrent(list: HTMLElement[], row: HTMLElement | null): number {
    const id = row ? idOf(row) : options.current?.() || cursor;
    return id ? list.findIndex((el) => idOf(el) === id) : -1;
  }

  function land(list: HTMLElement[], index: number) {
    const el = list[index]!;
    cursor = idOf(el);
    lastIndex = index;
    options.onMove?.(cursor);
    if (el.matches('button, a, [tabindex]')) el.focus({ preventScroll: true });
    el.scrollIntoView?.({ block: 'nearest' });
  }

  function move(list: HTMLElement[], row: HTMLElement | null, delta: 1 | -1) {
    const index = indexOfCurrent(list, row);
    let next: number;
    if (index >= 0) next = index + delta;
    else if (lastIndex >= 0) next = delta > 0 ? lastIndex : lastIndex - 1;
    else next = 0;
    land(list, Math.min(Math.max(next, 0), list.length - 1));
  }

  function onKeydown(event: KeyboardEvent) {
    if (pageKeyBlocked(event)) return;
    const row = rowOf(event.target);
    const onBody = isBody(event.target);
    if (!row && !onBody) return;
    const list = rows();
    if (list.length === 0) return;

    let handled = true;
    if (event.key === 'ArrowDown' || bound(event, 'nextThread')) move(list, row, 1);
    else if (event.key === 'ArrowUp' || bound(event, 'prevThread')) move(list, row, -1);
    else {
      const index = indexOfCurrent(list, row);
      const id = index >= 0 ? idOf(list[index]!) : '';
      if (!id) return;
      if ((event.key === 'Enter' || bound(event, 'openItem')) && (event.target === row || onBody)) {
        options.open?.(id);
      } else if (bound(event, 'trash') || event.key === 'Delete' || event.key === 'Backspace') {
        // A preselected row is not a decision: deleting needs a row the keys put there.
        if (!options.remove || (!row && !cursor)) return;
        lastIndex = index;
        options.remove(id);
      } else handled = false;
    }
    if (handled) {
      event.preventDefault();
      event.stopPropagation();
    }
  }

  onMounted(() => window.addEventListener('keydown', onKeydown, true));
  onBeforeUnmount(() => window.removeEventListener('keydown', onKeydown, true));
}
