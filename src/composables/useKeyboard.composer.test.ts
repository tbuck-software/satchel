// @vitest-environment jsdom
import { defineComponent } from 'vue';
import { mount } from '@vue/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const harness = vi.hoisted(() => ({
  settings: { singleKeyShortcuts: true, keybindings: {} as Record<string, string> },
  ui: {
    omniOpen: false,
    inputMode: 'normal',
    openOmni: vi.fn(),
    toggleShortcuts: vi.fn(),
    dismissTopmostOverlay: vi.fn(() => true),
    showKeySequenceHint: vi.fn(),
    clearKeySequenceHint: vi.fn(),
    openReminder: vi.fn(),
  },
  threads: {
    selectedThreadIds: [] as string[],
    activeThreadId: 'thread-1',
    threads: [{ id: 'thread-1', unreadCount: 1 }],
    nextThread: vi.fn(),
    prevThread: vi.fn(),
    toggleSelectionForThread: vi.fn(),
    selectAllVisibleThreads: vi.fn(),
    clearSelection: vi.fn(),
  },
  actions: {
    archive: vi.fn(),
    toggleDone: vi.fn(),
    trash: vi.fn(),
    setRead: vi.fn(),
    setAside: vi.fn(),
    waitForReply: vi.fn(),
    moveToInbox: vi.fn(),
    togglePinned: vi.fn(),
  },
  composer: { isOpen: false, openNew: vi.fn(), openReply: vi.fn(), openForward: vi.fn() },
  reply: vi.fn(),
}));

vi.mock('vue-router', () => ({
  useRouter: () => ({
    push: vi.fn(),
    replace: vi.fn(),
    back: vi.fn(),
    currentRoute: { value: { name: 'inbox' } },
  }),
}));
vi.mock('@/stores/ui', () => ({ useUiStore: () => harness.ui }));
vi.mock('@/stores/settings', () => ({ useSettingsStore: () => harness.settings }));
vi.mock('@/stores/threads', () => ({ useThreadsStore: () => harness.threads }));
vi.mock('@/stores/topics', () => ({ useTopicsStore: () => ({ openPicker: vi.fn() }) }));
vi.mock('@/stores/composer', () => ({ useComposerStore: () => harness.composer }));
vi.mock('@/stores/shellSignals', () => ({
  useShellSignalsStore: () => ({ get composerOpen() { return harness.composer.isOpen; } }),
}));
vi.mock('./useThreadActions', () => ({ useThreadActions: () => harness.actions }));
vi.mock('./useThreadReply', () => ({ useThreadReply: () => ({ reply: harness.reply }) }));
vi.mock('./useListKeyboardNavigation', () => ({
  moveListKeyboardFocus: () => false,
  openListKeyboardFocus: () => false,
  leaveListKeyboardLevel: () => false,
  listKeyboardTargets: () => null,
  listKeyboardSharesSelection: () => false,
}));
vi.mock('./useThreadMessageKeyboardNavigation', () => ({
  moveThreadMessageFocus: () => false,
  openThreadMessageFocus: () => false,
  toggleAllThreadMessages: () => false,
  toggleFocusedThreadMessage: () => false,
}));

import { useKeyboard } from './useKeyboard';
import { registerComposerChords } from './composerChords';
import { registerThreadReaderCommands } from './useThreadReaderCommands';

let mounted: ReturnType<typeof mount> | null = null;

function mountKeyboard() {
  mounted = mount(defineComponent({
    setup: () => {
      useKeyboard();
      return () => null;
    },
  }));
  return mounted;
}

function press(key: string, init: KeyboardEventInit = {}) {
  document.body.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, ...init }));
}

describe('shortcuts while the composer is open', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    harness.settings.singleKeyShortcuts = true;
    harness.ui.omniOpen = false;
    harness.composer.isOpen = false;
    document.body.innerHTML = '';
  });

  afterEach(() => {
    mounted?.unmount();
    mounted = null;
  });

  it('touches no thread while the composer has the keyboard', () => {
    harness.composer.isOpen = true;
    mountKeyboard();

    press('e');
    press('#');
    press('u');
    press('Backspace');
    press('Delete');

    expect(harness.actions.toggleDone).not.toHaveBeenCalled();
    expect(harness.actions.trash).not.toHaveBeenCalled();
    expect(harness.actions.setRead).not.toHaveBeenCalled();
  });

  it('lets Escape and the palette combo through', () => {
    harness.composer.isOpen = true;
    mountKeyboard();

    press('Escape');
    press('k', { metaKey: true });

    expect(harness.ui.dismissTopmostOverlay).toHaveBeenCalledTimes(1);
    expect(harness.ui.openOmni).toHaveBeenCalledTimes(1);
  });

  it('keeps Cmd+K inside the composer for its link dialog and still opens the palette on Cmd+F', () => {
    harness.composer.isOpen = true;
    mountKeyboard();
    document.body.innerHTML = '<div data-composer-surface><input id="subject" /></div>';
    const subject = document.getElementById('subject')!;
    const key = (name: string) => {
      const event = new KeyboardEvent('keydown', { key: name, metaKey: true, bubbles: true, cancelable: true });
      subject.dispatchEvent(event);
      return event;
    };

    expect(key('k').defaultPrevented).toBe(true);
    expect(harness.ui.openOmni).not.toHaveBeenCalled();

    key('f');
    expect(harness.ui.openOmni).toHaveBeenCalledTimes(1);
  });

  describe('composer chords', () => {
    const chords = () => ({ root: () => null, insertLink: vi.fn(), insertTemplate: vi.fn() });
    const fire = (target: Element, init: KeyboardEventInit) => {
      const event = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, metaKey: true, ...init });
      target.dispatchEvent(event);
      return event;
    };

    it('sends Cmd+K from the window buttons to the composer, not the palette', () => {
      const handlers = chords();
      const unregister = registerComposerChords(handlers);
      harness.composer.isOpen = true;
      mountKeyboard();
      document.body.innerHTML = '<div data-composer-surface><button id="maximize" type="button">Max</button></div>';
      const event = fire(document.getElementById('maximize')!, { key: 'k' });
      expect(event.defaultPrevented).toBe(true);
      expect(handlers.insertLink).toHaveBeenCalledTimes(1);
      expect(harness.ui.openOmni).not.toHaveBeenCalled();
      unregister();
    });

    it('sends Cmd+Shift+T from the window buttons to the template picker', () => {
      const handlers = chords();
      const unregister = registerComposerChords(handlers);
      harness.composer.isOpen = true;
      mountKeyboard();
      document.body.innerHTML = '<div data-composer-surface><button id="maximize" type="button">Max</button></div>';
      fire(document.getElementById('maximize')!, { key: 'T', shiftKey: true });
      expect(handlers.insertTemplate).toHaveBeenCalledTimes(1);
      unregister();
    });

    it('lets a dialog opened from the composer keep its keys', () => {
      const handlers = chords();
      const unregister = registerComposerChords({ ...handlers, root: () => document.getElementById('composer') });
      harness.composer.isOpen = true;
      mountKeyboard();
      document.body.innerHTML = `
        <div data-composer-surface><div role="dialog" id="composer"><button id="x" type="button">x</button></div></div>
        <div role="dialog" id="link"><input id="url" /></div>`;
      const url = document.getElementById('url')!;
      expect(fire(url, { key: 'k' }).defaultPrevented).toBe(true);
      fire(document.getElementById('x')!, { key: 'T', shiftKey: true });
      fire(document.getElementById('x')!, { key: 'k' });
      expect(handlers.insertLink).not.toHaveBeenCalled();
      expect(handlers.insertTemplate).not.toHaveBeenCalled();
      expect(harness.ui.openOmni).not.toHaveBeenCalled();
      unregister();
    });
  });

  describe('find in the open conversation', () => {
    it('sends Cmd+F to the reader and leaves Cmd+K to the palette', () => {
      const openFind = vi.fn(() => true);
      const unregister = registerThreadReaderCommands({ threadId: 'thread-1', openFind } as never);
      mountKeyboard();

      press('f', { metaKey: true });
      expect(openFind).toHaveBeenCalledTimes(1);
      expect(harness.ui.openOmni).not.toHaveBeenCalled();

      press('k', { metaKey: true });
      expect(harness.ui.openOmni).toHaveBeenCalledTimes(1);
      unregister();
    });

    it('keeps Cmd+F on the palette when the reader is hidden behind a multi-selection', () => {
      const openFind = vi.fn(() => false);
      const unregister = registerThreadReaderCommands({ threadId: 'thread-1', openFind } as never);
      mountKeyboard();
      press('f', { metaKey: true });
      expect(harness.ui.openOmni).toHaveBeenCalledTimes(1);
      unregister();
    });

    it('lets Escape close an open find bar before it leaves the thread', () => {
      const closeFind = vi.fn(() => true);
      const unregister = registerThreadReaderCommands({ threadId: 'thread-1', closeFind } as never);
      harness.ui.dismissTopmostOverlay.mockReturnValueOnce(false);
      mountKeyboard();
      press('Escape');
      expect(closeFind).toHaveBeenCalledTimes(1);
      unregister();
    });

    it('keeps Cmd+F on the palette when no conversation is open', () => {
      mountKeyboard();
      press('f', { metaKey: true });
      expect(harness.ui.openOmni).toHaveBeenCalledTimes(1);
    });

    it('keeps Cmd+F on the palette from the composer, even with a reader behind it', () => {
      const openFind = vi.fn(() => true);
      const unregister = registerThreadReaderCommands({ threadId: 'thread-1', openFind } as never);
      harness.composer.isOpen = true;
      mountKeyboard();
      press('f', { metaKey: true });
      expect(openFind).not.toHaveBeenCalled();
      expect(harness.ui.openOmni).toHaveBeenCalledTimes(1);
      unregister();
    });
  });

  it('still trashes with Delete once the composer is closed', () => {
    mountKeyboard();

    press('Backspace');

    expect(harness.actions.trash).toHaveBeenCalledWith(['thread-1']);
  });

  it('blocks destructive keys immediately after pressing compose before the composer chunk resolves', () => {
    mountKeyboard();

    press('n');
    press('Backspace');

    expect(harness.actions.trash).not.toHaveBeenCalled();
  });

  it('keeps blocking destructive keys while reply() awaits a deferred draft lookup', async () => {
    let finishReply!: () => void;
    harness.reply.mockImplementationOnce(() => new Promise<void>((resolve) => {
      finishReply = resolve;
    }));
    mountKeyboard();

    press('r');
    // Wait until the dynamic import resolves and reply() is actively awaiting.
    await vi.waitFor(() => expect(harness.reply).toHaveBeenCalledWith('thread-1'));
    press('Backspace');

    expect(harness.actions.trash).not.toHaveBeenCalled();

    finishReply();
    await vi.waitFor(() => {
      press('Backspace');
      expect(harness.actions.trash).toHaveBeenCalledWith(['thread-1']);
    });
  });

  it('leaves focus inside the composer after a toolbar click', () => {
    mountKeyboard();
    document.body.innerHTML = `
      <div data-composer-surface><button id="bold" type="button">B</button></div>
      <button id="outside" type="button">O</button>
    `;

    const bold = document.getElementById('bold') as HTMLButtonElement;
    bold.focus();
    bold.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));

    expect(document.activeElement).toBe(bold);
  });

  it('still parks focus off a button everywhere else', () => {
    mountKeyboard();
    document.body.innerHTML = '<button id="outside" type="button">O</button>';

    const outside = document.getElementById('outside') as HTMLButtonElement;
    outside.focus();
    // A pointer click; keyboard activation (detail 0) keeps the focus.
    outside.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));

    expect(document.activeElement).toBe(document.body);
  });
});
