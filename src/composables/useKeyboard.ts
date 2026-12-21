import { composerNestedDialogOpen, runComposerChord } from '@/composables/composerChords';
import { onMounted, onUnmounted } from 'vue';
import { getActivePinia, setActivePinia, type Pinia } from 'pinia';
import { useRouter, type Router } from 'vue-router';
import { useUiStore } from '@/stores/ui';
import { useSettingsStore } from '@/stores/settings';
import { useThreadsStore } from '@/stores/threads';
import { useShellSignalsStore } from '@/stores/shellSignals';
import { threadActionTargets } from './threadActionTargets';
import { useThreadActions } from './useThreadActions';
import { useUndo } from './useUndo';
import { activeThreadReaderCommands } from './useThreadReaderCommands';
import { useSenderSweep } from './useSenderSweep';
import { useTaskEditor } from './useTaskEditor';
import { focusSettingsFilter } from './settingsFilterFocus';
import { focusListSearch } from './listSearchFocus';
import { t } from '@/i18n/runtime';
import {
  bindingFor,
  bindingStrokes,
  keybindingContextActive,
  keybindingEnabled,
  keyboardEventStroke,
  matchesKeybinding,
  type ShortcutScope,
} from '@/config/keybindingRuntime';
import { KEYBINDING_SPECS, viewLabelKey, type KeybindingContext } from '@/config/keybindingDefaults';
import { openView } from '@/router/mailViews';
import { offersNotSpam } from '@/utils/threadList';
import {
  leaveListKeyboardLevel,
  listKeyboardSharesSelection,
  listKeyboardTargets,
  moveListKeyboardFocus,
  openListKeyboardFocus,
} from './useListKeyboardNavigation';
import {
  moveThreadMessageFocus,
  openThreadMessageFocus,
  toggleAllThreadMessages,
  toggleFocusedThreadMessage,
} from './useThreadMessageKeyboardNavigation';

/**
 * Targets that own their keystrokes. Note that `button` is deliberately NOT in
 * this list: a focused button used to silence every shortcut until the user
 * clicked elsewhere, which broke the mixed mouse/keyboard flow. Buttons are
 * instead blurred after activation (see `blurActivatedButton`), and Space/Enter
 * on a focused button is handled below so it still activates the button.
 */
function isEditableTarget(target: EventTarget | null): boolean {
  const el = target as HTMLElement | null;
  if (!el) return false;
  const tag = el.tagName.toLowerCase();
  return tag === 'input' || tag === 'textarea' || tag === 'select' || el.isContentEditable;
}

const VIEW_SPECS = KEYBINDING_SPECS.filter((spec) => spec.view);

const CONTEXT_BY_ACTION: ReadonlyMap<string, KeybindingContext> = new Map(
  KEYBINDING_SPECS.map((spec) => [spec.action, spec.context]),
);

/**
 * A `g` sequence that code loaded later brings along, such as a Labs view.
 * It is not rebindable and not listed in the shortcut editor; the sequence
 * hint names it. A built-in binding on the same keys wins.
 */
export interface ViewShortcut {
  action: string;
  binding: string;
  view: string;
  label: () => string;
}

const extraViewShortcuts = new Map<string, ViewShortcut>();

/** Adds a view shortcut while the returned function has not been called. */
export function registerViewShortcut(shortcut: ViewShortcut): () => void {
  extraViewShortcuts.set(shortcut.action, shortcut);
  return () => {
    if (extraViewShortcuts.get(shortcut.action) === shortcut) extraViewShortcuts.delete(shortcut.action);
  };
}

/** True while focus sits on a button/link that should keep Enter and Space. */
function isActivatableTarget(target: EventTarget | null): boolean {
  const el = target as HTMLElement | null;
  if (!el) return false;
  const tag = el.tagName.toLowerCase();
  return tag === 'button' || tag === 'a' || el.getAttribute('role') === 'button';
}

export function installKeyboard(options: { router: Router; pinia?: Pinia }) {
  const { router, pinia } = options;
  if (pinia && getActivePinia() !== pinia) setActivePinia(pinia);
  const ui = useUiStore(pinia);
  const settings = useSettingsStore(pinia);
  const threads = useThreadsStore(pinia);
  const signals = useShellSignalsStore(pinia);
  const actions = useThreadActions({ router, pinia });
  const undo = useUndo();
  const senderSweep = useSenderSweep();
  const taskEditor = useTaskEditor();
  let composerOpening = false;
  function launchComposer(
    action: (composer: ReturnType<typeof import('@/stores/composer')['useComposerStore']>) => unknown,
  ) {
    // Claim composer ownership synchronously so fast subsequent keys (e.g.
    // Backspace) cannot hit destructive mailbox shortcuts while the chunk loads.
    composerOpening = true;
    void import('@/stores/composer')
      .then(({ useComposerStore }) => action(useComposerStore(pinia)))
      .catch((error) => {
        console.warn('composer failed to load', error);
      })
      .finally(() => {
        composerOpening = false;
      });
  }
  let pendingSequence = '';
  let sequenceTimer: number | null = null;
  // Read once per keystroke; every binding below is judged against it.
  let scope: ShortcutScope = { route: null, covered: false };

  function targetIds(): string[] {
    const listTargets = listKeyboardTargets();
    if (listTargets && !listKeyboardSharesSelection()) return listTargets;
    return threadActionTargets(
      threads.selectedThreadIds,
      listTargets ? listTargets[0] ?? '' : threads.activeThreadId,
    );
  }

  /** The one mail single-mail keys (`r`, `*`, Enter) act on. */
  function currentThreadId(): string {
    const listTargets = listKeyboardTargets();
    return listTargets ? listTargets[0] ?? '' : threads.activeThreadId;
  }

  function keyFor(action: string): string {
    return bindingFor(action, settings.keybindings);
  }

  function contextActive(context: KeybindingContext): boolean {
    return keybindingContextActive(context, scope);
  }

  /** The `when` clause: the action's context holds and the single-key switch allows its key. */
  function available(action: string): boolean {
    const context = CONTEXT_BY_ACTION.get(action);
    return context !== undefined
      && contextActive(context)
      && keybindingEnabled(action, keyFor(action), settings.singleKeyShortcuts);
  }

  function matches(event: KeyboardEvent, action: string): boolean {
    return available(action) && matchesKeybinding(event, keyFor(action));
  }

  function matchesRangeNavigation(event: KeyboardEvent, action: string): boolean {
    if (!available(action)) return false;
    if (matches(event, action)) return true;
    const binding = keyFor(action);
    return event.shiftKey
      && !event.metaKey
      && !event.ctrlKey
      && !event.altKey
      && binding.length === 1
      && binding === binding.toLocaleLowerCase()
      && event.key.toLocaleLowerCase() === binding;
  }

  function clearSequence() {
    pendingSequence = '';
    ui.clearKeySequenceHint();
    if (sequenceTimer !== null) window.clearTimeout(sequenceTimer);
    sequenceTimer = null;
  }

  function goTo(route: string) {
    clearSequence();
    void openView(router, route);
  }

  function navigationDestinations(): Array<{ binding: string; view: string; label: () => string }> {
    const builtIn = VIEW_SPECS.filter((spec) => available(spec.action)).map((spec) => ({
      binding: keyFor(spec.action),
      view: spec.view!,
      label: () => t(viewLabelKey(spec.view!)),
    }));
    const taken = new Set(builtIn.map((destination) => destination.binding));
    const extra = contextActive('navigation')
      ? [...extraViewShortcuts.values()].filter((shortcut) => !taken.has(shortcut.binding)
        && keybindingEnabled(shortcut.action, shortcut.binding, settings.singleKeyShortcuts))
      : [];
    return [...builtIn, ...extra];
  }

  function handleNavigationSequence(event: KeyboardEvent): boolean {
    const destinations = navigationDestinations();
    const stroke = keyboardEventStroke(event);

    if (pendingSequence) {
      const candidate = `${pendingSequence} ${stroke}`;
      const match = destinations.find((destination) => destination.binding === candidate);
      if (match) {
        goTo(match.view);
        return true;
      }
      clearSequence();
    }

    const isPrefix = destinations.some((destination) =>
      bindingStrokes(destination.binding)[0] === stroke,
    );
    if (!isPrefix) return false;

    pendingSequence = stroke;
    // The hint names the second key as bound, so a rebinding shows up here too.
    ui.showKeySequenceHint(destinations
      .map((destination) => `${(bindingStrokes(destination.binding)[1] ?? '').toUpperCase()} ${destination.label()}`)
      .join(' · '));
    // A chord must not stay armed after the user has mentally moved on. This
    // window is deliberately longer than a double-click but shorter than the
    // transient hint, making both fast and deliberate two-key input reliable.
    sequenceTimer = window.setTimeout(clearSequence, 1_200);
    return true;
  }

  function moveThread(delta: 1 | -1, extendSelection = false) {
    if (moveListKeyboardFocus(delta, extendSelection)) return;

    if (delta > 0) threads.nextThread();
    else threads.prevThread();

    // A routed detail has no list controller mounted. Keep j/k useful there
    // by moving the route with the active thread instead of changing invisible
    // store state behind the reader.
    if (router.currentRoute.value.name === 'thread' && threads.activeThreadId) {
      void router.replace({ name: 'thread', params: { id: threads.activeThreadId } });
    }
  }

  function leaveCurrentLevel(): boolean {
    if (leaveListKeyboardLevel()) return true;
    // Settings is a page with no other way out on the desktop than the sidebar.
    const route = router.currentRoute.value.name;
    if (route !== 'thread' && route !== 'settings') return false;

    if (window.history.length > 1) router.back();
    else void router.push({ name: 'inbox' });
    return true;
  }

  function undoLatest(): boolean {
    const entry = undo.entries.value.at(-1);
    if (!entry) return false;
    void undo.run(entry);
    return true;
  }

  function handleEscape(target: EventTarget | null) {
    clearSequence();
    // A field in Settings may hold unsaved text: the first Escape only leaves
    // the field, on the page and in the dialog alike, when nothing covers it.
    if (
      isEditableTarget(target)
      && !(target as HTMLElement).hasAttribute('data-settings-filter')
      && ((router.currentRoute.value.name === 'settings' && !ui.modalOpen) || ui.settingsDialogOnTop)
    ) {
      (target as HTMLElement).blur();
    } else if (!ui.dismissTopmostOverlay() && !activeThreadReaderCommands()?.closeFind()) {
      leaveCurrentLevel();
    }
    ui.inputMode = ui.omniOpen ? 'insert' : 'normal';
  }

  /**
   * Fixed keys every mail client has. They ignore the single-key switch but
   * not the context: arrows and Delete belong to a mail list, not to Settings.
   * Returns true when the event was consumed.
   *
   * The command palette and the shortcut help live here: they are how someone
   * who switched the bare keys off finds every action again, and the help
   * itself lists them unconditionally.
   */
  function handleUniversalKeys(event: KeyboardEvent): boolean {
    const stroke = keyboardEventStroke(event);

    if (stroke === 'mod+n' && contextActive('global')) {
      launchComposer((composer) => composer.openNew());
      return true;
    }

    if (stroke === 'mod+z' && contextActive('global')) {
      return undoLatest();
    }

    // Everything below is a bare key: never steal system/browser combos.
    if (event.metaKey || event.ctrlKey || event.altKey) return false;

    // In Settings, `/` filters the sections instead.
    if (
      event.key === '/'
      && ((scope.route === 'settings' && !scope.covered) || ui.settingsDialogOnTop)
      && focusSettingsFilter()
    ) {
      return true;
    }

    // Above a mail list, `/` searches that list — the key every mail client
    // gives its search field. The palette keeps Cmd/Ctrl+K and `:`.
    if (event.key === '/' && !scope.covered && focusListSearch()) {
      return true;
    }

    if (matches(event, 'openCommandPalette') || (event.key === '/' && contextActive('global'))) {
      ui.openOmni();
      return true;
    }

    // The help covers the page itself; its own key has to close it again.
    if (matches(event, 'help') || (ui.shortcutsOpen && matchesKeybinding(event, keyFor('help')))) {
      ui.toggleShortcuts();
      return true;
    }

    if (contextActive('mailbox')) {
      if (event.key === 'ArrowDown') {
        moveThread(1, event.shiftKey);
        return true;
      }

      if (event.key === 'ArrowUp') {
        moveThread(-1, event.shiftKey);
        return true;
      }

      if (event.key === 'Enter') {
        if (router.currentRoute.value.name === 'thread' && openThreadMessageFocus()) return true;
        if (openListKeyboardFocus()) return true;
        const threadId = currentThreadId();
        if (!threadId) return false;
        void router.push({ name: 'thread', params: { id: threadId } });
        return true;
      }
    }

    if (contextActive('mail') && (event.key === 'Delete' || event.key === 'Backspace')) {
      const ids = targetIds();
      if (ids.length === 0) return false;
      void actions.trash(ids);
      return true;
    }

    return false;
  }

  /** Rebindable actions; each one passes its own context and switch check. */
  function handleBoundKeys(event: KeyboardEvent): boolean {
    if (handleNavigationSequence(event)) return true;

    // A phone has no sidebar to fold; its mailboxes live in a sheet.
    if (!ui.isMobile && matches(event, 'toggleSidebar')) {
      ui.toggleSidebar();
      return true;
    }

    if (matchesRangeNavigation(event, 'nextThread')) {
      if (router.currentRoute.value.name === 'thread') {
        if (event.shiftKey) moveThread(1);
        else moveThreadMessageFocus(1);
        return true;
      }
      moveThread(1, event.shiftKey);
      return true;
    }

    if (matchesRangeNavigation(event, 'prevThread')) {
      if (router.currentRoute.value.name === 'thread') {
        if (event.shiftKey) moveThread(-1);
        else moveThreadMessageFocus(-1);
        return true;
      }
      moveThread(-1, event.shiftKey);
      return true;
    }

    if (router.currentRoute.value.name === 'thread' && matches(event, 'toggleAllMessages')) {
      return toggleAllThreadMessages();
    }

    if (router.currentRoute.value.name === 'thread' && matches(event, 'toggleMessage')) {
      return toggleFocusedThreadMessage();
    }

    if (matches(event, 'openItem')) {
      if (openListKeyboardFocus()) return true;
      const threadId = currentThreadId();
      if (!threadId) return false;
      void router.push({ name: 'thread', params: { id: threadId } });
      return true;
    }

    if (matches(event, 'leaveItem')) {
      return leaveCurrentLevel();
    }

    const listTargets = listKeyboardTargets();
    const threadId = currentThreadId();

    // Lists with their own targets have no multi-select: the store's
    // selection would be mail the user cannot see. The list search checks
    // its hits in that selection, so it keeps them.
    if (listTargets && !listKeyboardSharesSelection() && (matches(event, 'toggleSelection') || matches(event, 'selectAll') || matches(event, 'clearSelection'))) {
      return false;
    }

    if (threadId && matches(event, 'toggleSelection')) {
      threads.toggleSelectionForThread(threadId);
      return true;
    }

    if (matches(event, 'selectAll')) {
      threads.selectAllVisibleThreads();
      return true;
    }

    if (matches(event, 'clearSelection')) {
      threads.clearSelection();
      return true;
    }

    if (matches(event, 'reply')) {
      if (!threadId) return false;
      // An unsent draft in the thread is the reply; `r` goes back into it.
      composerOpening = true;
      void import('./useThreadReply')
        .then(({ useThreadReply }) => {
          if (pinia && getActivePinia() !== pinia) setActivePinia(pinia);
          return useThreadReply().reply(threadId);
        })
        .catch((error) => {
          console.warn('thread reply helper failed to load', error);
        })
        .finally(() => {
          composerOpening = false;
        });
      return true;
    }

    if (matches(event, 'replyAll')) {
      if (!threadId) return false;
      launchComposer((composer) => composer.openReply(threadId, true));
      return true;
    }

    if (matches(event, 'forward')) {
      if (!threadId) return false;
      launchComposer((composer) => composer.openForward(threadId));
      return true;
    }

    if (matches(event, 'compose')) {
      launchComposer((composer) => composer.openNew());
      return true;
    }

    if (matches(event, 'toggleRead')) {
      const ids = targetIds();
      if (ids.length === 0) return false;
      const anyUnread = ids.some((id) => {
        const thread = threads.find(id);
        return (thread?.unreadCount ?? 0) > 0;
      });
      void actions.setRead(ids, anyUnread, { undo: true });
      return true;
    }

    if (matches(event, 'moveWaiting')) {
      void actions.waitForReply(targetIds());
      return true;
    }

    if (matches(event, 'moveSnoozed')) {
      ui.openReminderPicker(targetIds());
      return true;
    }

    if (matches(event, 'followUp')) {
      const ids = targetIds();
      if (ids.length === 0) return false;
      ui.openReminderPicker(ids, { mode: 'followUp' });
      return true;
    }

    // `e` is the second key for Done (`aliasOf` in the registry), not a
    // separate archive action. On mail that is done already it sends it back
    // to the Inbox, as the Done button there does.
    if (matches(event, 'markDone') || matches(event, 'archive')) {
      const ids = targetIds();
      if (ids.length === 0) return false;
      void actions.toggleDone(ids);
      return true;
    }

    if (matches(event, 'moveInbox')) {
      void actions.moveToInbox(targetIds());
      return true;
    }

    if (matches(event, 'setAside')) {
      const ids = targetIds();
      if (ids.length === 0) return false;
      void actions.setAside(ids);
      return true;
    }

    if (matches(event, 'trash')) {
      const ids = targetIds();
      if (ids.length === 0) return false;
      void actions.trash(ids);
      return true;
    }

    if (threadId && matches(event, 'pin')) {
      const ids = targetIds();
      if (threads.selectedThreadIds.length > 0) {
        void actions.setPinned(ids, !ids.every(id => threads.find(id)?.isStarred));
      } else void actions.togglePinned(threadId);
      return true;
    }

    if (threadId && matches(event, 'priority')) {
      void actions.togglePriority(threadId);
      return true;
    }

    // `t` is the second key for File… (`aliasOf` in the registry).
    if (matches(event, 'fileTo') || matches(event, 'addToTopic')) {
      const ids = targetIds();
      if (ids.length === 0) return false;
      void import('@/stores/topics').then(({ useTopicsStore }) =>
        useTopicsStore(pinia).openPicker({ itemType: 'thread', itemIds: ids }));
      return true;
    }

    if (threadId && matches(event, 'copyLink')) {
      void import('./useMessageLinks').then(({ useMessageLinks }) => {
        if (pinia && getActivePinia() !== pinia) setActivePinia(pinia);
        return useMessageLinks().copy(threadId);
      });
      return true;
    }

    if (matches(event, 'undo')) {
      return undoLatest();
    }

    if (threadId && matches(event, 'toggleMute')) {
      const ids = targetIds();
      void actions.setMuted(ids, !ids.every(id => threads.find(id)?.isMuted));
      return true;
    }

    if (matches(event, 'markSpam')) {
      const ids = targetIds();
      if (ids.length === 0) return false;
      void actions.markSpam(ids);
      return true;
    }

    if (matches(event, 'markNotSpam')) {
      // Like the menus: only where the filter marked the mail or it sits in Spam.
      const ids = targetIds().filter((id) => {
        const thread = threads.find(id);
        return thread ? offersNotSpam(thread, threads.mailboxFilter) : false;
      });
      if (ids.length === 0) return false;
      void actions.markNotSpam(ids);
      return true;
    }

    if (matches(event, 'sweepSender')) {
      const id = currentThreadId();
      if (!id) return false;
      void senderSweep.openForThread(id);
      return true;
    }

    if (matches(event, 'createTask')) {
      const id = currentThreadId();
      if (!id) return false;
      return taskEditor.openForThread(id, threads.find(id)?.subject);
    }

    // ⌘⇧C: the latest email, in the format the copy menu last used.
    if (matches(event, 'copyMessage')) {
      const reader = activeThreadReaderCommands();
      if (!reader?.threadId) return false;
      void reader.copy('latest');
      return true;
    }

    if (matches(event, 'print')) {
      const reader = activeThreadReaderCommands();
      if (!reader?.threadId) return false;
      void reader.print('conversation');
      return true;
    }

    return false;
  }

  function onKeyDown(event: KeyboardEvent) {
    if (event.defaultPrevented) return;

    // Let a focused button/link keep its own activation keys.
    if (isActivatableTarget(event.target) && (event.key === 'Enter' || event.key === ' ')) {
      return;
    }

    // Cmd+K / Cmd+F must reach the omni panel even while an input has focus —
    // a quick-access surface that dies the moment you focus a field is useless.
    const mod = event.metaKey || event.ctrlKey;
    const isOmniCombo =
      mod && !event.altKey && (event.key.toLowerCase() === 'k' || event.key.toLowerCase() === 'f');

    if (isEditableTarget(event.target) && event.key !== 'Escape' && !isOmniCombo) {
      return;
    }

    if (event.key === 'Escape') {
      handleEscape(event.target);
      event.preventDefault();
      return;
    }

    scope = {
      route: (router.currentRoute.value.name as string | undefined) ?? null,
      covered: ui.modalOpen,
    };

    // The composer covers the page but is a workspace: the palette stays
    // reachable from it (Cmd+F), as it does from the palette itself. Cmd+K is
    // the link dialog there, which the composer answers itself.
    if (isOmniCombo) {
      const key = event.key.toLowerCase();
      const inComposer = signals.composerOpen && Boolean((event.target as HTMLElement | null)?.closest?.('[data-composer-surface]'));
      // Cmd+K is the composer's link chord from anywhere in it, and nothing
      // for the palette while one of its dialogs is up.
      if (signals.composerOpen && key === 'k' && !event.shiftKey && (inComposer || composerNestedDialogOpen())) {
        runComposerChord(event);
        event.preventDefault();
        return;
      }
      if (scope.covered && !signals.composerOpen && !ui.omniOpen) return;
      // With a conversation open, Cmd+F finds in it; the palette keeps Cmd+K.
      if (key === 'f' && !scope.covered && !signals.composerOpen) {
        const reader = activeThreadReaderCommands();
        if (reader?.threadId && reader.openFind()) {
          event.preventDefault();
          return;
        }
      }
      ui.openOmni();
      event.preventDefault();
      return;
    }

    // The composer owns the keyboard while it is open. Its toolbar buttons hand
    // focus back to `<body>`, and without this the next keystroke archived or
    // trashed the thread behind the window.
    if (signals.composerOpen || composerOpening) {
      if (signals.composerOpen) {
        const inSurface = Boolean((event.target as HTMLElement | null)?.closest?.('[data-composer-surface]'));
        if (inSurface && runComposerChord(event)) event.preventDefault();
      }
      return;
    }

    if (handleUniversalKeys(event) || handleBoundKeys(event)) {
      event.preventDefault();
    }
  }

  /**
   * Keeps focus from parking on a button after a click. Without this, the next
   * bare-key shortcut would land on the button instead of the list.
   *
   * Inside the composer the opposite is true: there the keyboard belongs to the
   * editor, and dropping focus onto `<body>` is how typing after a click on
   * "Bold" ended up in the mailbox instead of the mail.
   */
  function blurActivatedButton(event: MouseEvent) {
    // Enter or Space: the user is on the keyboard and needs the focus to stay.
    if (event.detail === 0) return;
    const el = event.target as HTMLElement | null;
    if (el?.closest?.('[data-composer-surface]')) return;
    const button = el?.closest?.('button');
    if (button && document.activeElement === button) {
      button.blur();
    }
  }

  function mount() {
    window.addEventListener('keydown', onKeyDown);
    window.addEventListener('click', blurActivatedButton);
  }

  function dispose() {
    clearSequence();
    window.removeEventListener('keydown', onKeyDown);
    window.removeEventListener('click', blurActivatedButton);
  }

  return { mount, dispose, handleKeyDown: onKeyDown };
}

export function useKeyboard() {
  const controller = installKeyboard({ router: useRouter(), pinia: getActivePinia() });
  onMounted(() => controller.mount());
  onUnmounted(() => controller.dispose());
}
