// @vitest-environment jsdom
import { defineComponent, h, ref } from 'vue';
import { mount } from '@vue/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const harness = vi.hoisted(() => ({
  settings: { singleKeyShortcuts: true, keybindings: {} as Record<string, string> },
  ui: { modalOpen: false, keySequenceHint: '' },
  composer: { isOpen: false },
}));

vi.mock('@/stores/ui', () => ({ useUiStore: () => harness.ui }));
vi.mock('@/stores/composer', () => ({ useComposerStore: () => harness.composer }));
vi.mock('@/stores/settings', () => ({ useSettingsStore: () => harness.settings }));

import { usePageListKeys } from './usePageListKeys';

const calls = { move: vi.fn(), open: vi.fn(), remove: vi.fn() };
let wrapper: ReturnType<typeof mount> | null = null;

function mountList(current = '') {
  const Host = defineComponent({
    setup() {
      const el = ref<HTMLElement | null>(null);
      usePageListKeys({
        container: el,
        current: () => current,
        onMove: calls.move,
        open: calls.open,
        remove: calls.remove,
      });
      return () => h('div', { ref: el }, [
        h('button', { id: 'toolbar' }, 'Refresh'),
        ...['a', 'b', 'c'].map((id) => h('button', { id: `row-${id}`, 'data-page-row': id }, id)),
      ]);
    },
  });
  wrapper = mount(Host, { attachTo: document.body });
}

function press(key: string, target: Element | Window = document.body, init: KeyboardEventInit = {}) {
  const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init });
  target.dispatchEvent(event);
  return event;
}

beforeEach(() => {
  vi.clearAllMocks();
  harness.ui.modalOpen = false;
  harness.ui.keySequenceHint = '';
  harness.composer.isOpen = false;
  harness.settings.singleKeyShortcuts = true;
});
afterEach(() => {
  wrapper?.unmount();
  wrapper = null;
  document.body.innerHTML = '';
});

describe('usePageListKeys', () => {
  it('moves through the rows with j/k and the arrows, landing focus on each', () => {
    mountList();
    expect(press('j').defaultPrevented).toBe(true);
    expect(calls.move).toHaveBeenLastCalledWith('a');
    expect(document.activeElement?.id).toBe('row-a');

    press('j', document.activeElement!);
    press('ArrowDown', document.activeElement!);
    expect(calls.move).toHaveBeenLastCalledWith('c');
    press('j', document.activeElement!);
    expect(calls.move).toHaveBeenLastCalledWith('c');
    press('k', document.activeElement!);
    expect(calls.move).toHaveBeenLastCalledWith('b');
  });

  it('starts from the view\'s current row', () => {
    mountList('b');
    press('j');
    expect(calls.move).toHaveBeenLastCalledWith('c');
  });

  it('opens the focused row on Enter, but leaves Enter on a toolbar button alone', () => {
    mountList();
    const row = document.getElementById('row-b')!;
    row.focus();
    expect(press('Enter', row).defaultPrevented).toBe(true);
    expect(calls.open).toHaveBeenCalledWith('b');

    calls.open.mockClear();
    const toolbar = document.getElementById('toolbar')!;
    toolbar.focus();
    expect(press('Enter', toolbar).defaultPrevented).toBe(false);
    expect(calls.open).not.toHaveBeenCalled();
  });

  it('deletes only a row the keys or focus put there, with Delete, Backspace or #', () => {
    mountList('a');
    press('Delete');
    expect(calls.remove).not.toHaveBeenCalled();
    press('j');
    press('Delete');
    expect(calls.remove).not.toHaveBeenCalled();

    const row = document.getElementById('row-b')!;
    row.focus();
    press('Delete', row);
    press('Backspace', row);
    press('#', row, { shiftKey: true });
    expect(calls.remove.mock.calls).toEqual([['b'], ['b'], ['b']]);
  });

  it('never deletes a row after the first Delete took the focused one away', () => {
    mountList();
    const row = document.getElementById('row-b')!;
    row.focus();
    press('Delete', row);
    row.remove();
    // Focus fell to the body; a second Delete has no row of its own to act on.
    press('Delete');
    press('Delete', document.getElementById('row-a')!.parentElement!);
    expect(calls.remove.mock.calls).toEqual([['b']]);
  });

  it('ignores key repeat for Delete and Enter', () => {
    mountList();
    const row = document.getElementById('row-b')!;
    row.focus();
    press('Delete', row, { repeat: true });
    press('Enter', row, { repeat: true });
    expect(calls.remove).not.toHaveBeenCalled();
    expect(calls.open).not.toHaveBeenCalled();
  });

  it('leaves the keys of a button nested in a row to that button', () => {
    mountList();
    const row = document.getElementById('row-b')!;
    const inner = document.createElement('button');
    row.append(inner);
    inner.focus();
    expect(press('Delete', inner).defaultPrevented).toBe(false);
    expect(press('j', inner).defaultPrevented).toBe(false);
    expect(calls.remove).not.toHaveBeenCalled();
    expect(calls.move).not.toHaveBeenCalled();
  });

  it('is silent while its list is hidden', () => {
    mountList();
    const box = document.getElementById('row-a')!.parentElement as HTMLElement & { checkVisibility?: () => boolean };
    box.checkVisibility = () => false;
    press('j');
    expect(calls.move).not.toHaveBeenCalled();
  });

  it('lets the next row take the cursor after a delete', () => {
    mountList();
    const row = document.getElementById('row-b')!;
    row.focus();
    press('Delete', row);
    row.remove();
    press('j');
    expect(calls.move).toHaveBeenLastCalledWith('c');
  });

  it.each([
    ['a dialog', () => { harness.ui.modalOpen = true; }],
    ['the composer', () => { harness.composer.isOpen = true; }],
    ['an armed g sequence', () => { harness.ui.keySequenceHint = 'g'; }],
  ])('stays out of the way under %s', (_name, cover) => {
    mountList();
    cover();
    press('j');
    press('Enter');
    expect(calls.move).not.toHaveBeenCalled();
    expect(calls.open).not.toHaveBeenCalled();
  });

  it('drops the letter keys with the single-key switch off but keeps the arrows', () => {
    mountList();
    harness.settings.singleKeyShortcuts = false;
    press('j');
    expect(calls.move).not.toHaveBeenCalled();
    press('ArrowDown');
    expect(calls.move).toHaveBeenCalledWith('a');
  });

  it('ignores keys typed into a field', () => {
    mountList();
    const input = document.createElement('input');
    document.body.append(input);
    input.focus();
    press('j', input);
    expect(calls.move).not.toHaveBeenCalled();
  });
});
