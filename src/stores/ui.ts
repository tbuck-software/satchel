import { computed, onScopeDispose, ref, watch } from 'vue';
import { defineStore } from 'pinia';
import { uiPersistence } from '@/persistence/ui';
import type { AnchorBox } from '@/utils/popoverPlacement';

export type InputMode = 'normal' | 'command' | 'insert';

const MOBILE_BREAKPOINT = 768;
/**
 * The minimum viewport for a split. Wider saved panes can require more room.
 */
const SINGLE_PANE_BREAKPOINT = 1020;
const READER_MIN_WIDTH = 380;
const DIVIDER_WIDTH = 1;
/** Pane width limits in px. The resize handles read them for their ARIA range. */
export const SIDEBAR_WIDTH_LIMITS = { min: 220, max: 420 } as const;
export const THREAD_LIST_WIDTH_LIMITS = { min: 320, max: 760 } as const;
const clamp = (width: number, limits: { min: number; max: number }) =>
  Math.min(limits.max, Math.max(limits.min, Math.round(width)));
const clampSidebarWidth = (width: number) => clamp(width, SIDEBAR_WIDTH_LIMITS);
const clampThreadListWidth = (width: number) => clamp(width, THREAD_LIST_WIDTH_LIMITS);

export function layoutModeForWidth(width: number, sidebarWidth = 240, threadListWidth = 408) {
  const isMobile = width < MOBILE_BREAKPOINT;
  const availableWidth = width - (isMobile ? 0 : sidebarWidth + DIVIDER_WIDTH);
  const isSinglePane = width <= SINGLE_PANE_BREAKPOINT
    || availableWidth < threadListWidth + DIVIDER_WIDTH + READER_MIN_WIDTH;
  return {
    isMobile,
    isSinglePane,
    isTablet: !isMobile && isSinglePane,
  };
}

/** A date picked in the palette's reminder step, handed to `onChoose` as an ISO string. */
export interface OmniReminderChoice {
  title: string;
  onChoose: (isoDate: string) => void;
}

/** What the reminder popover sets a date for, and where it opens. */
export interface ReminderPickerRequest {
  mode: 'snooze' | 'followUp';
  threadIds: string[];
  /** Set when the date is for something other than the threads (a topic's due date). */
  choice: OmniReminderChoice | null;
  /** Click point or trigger box; null opens it at the selected row. */
  anchor: AnchorBox | null;
}

export const useUiStore = defineStore('ui', () => {
  const inputMode = ref<InputMode>('normal');
  const omniOpen = ref(false);
  const omniMode = ref<'default' | 'reminder' | 'followUp'>('default');
  const omniTargetThreadIds = ref<string[]>([]);
  /** Set when the reminder step picks a date for something other than a snooze. */
  const omniReminderChoice = ref<OmniReminderChoice | null>(null);
  /** The reminder step was entered from the open palette, so Escape goes back to its list. */
  const omniReminderFromPalette = ref(false);
  const reminderPicker = ref<ReminderPickerRequest | null>(null);
  const keySequenceHint = ref('');
  const shortcutsOpen = ref(false);
  const settingsOpen = ref(false);
  /** Section the settings modal should show when it opens; null = keep current. */
  const settingsSection = ref<string | null>(null);
  /** Account a section was opened for (the banner's "Update password"). */
  const settingsAccount = ref<string | null>(null);
  /**
   * Whether the settings detail is showing instead of the section list.
   *
   * Only meaningful while single-pane; with both panes on screen the detail is
   * always visible and there is nothing to go back from.
   */
  const settingsDetailOpen = ref(false);
  const accountSetupOpen = ref(false);
  const sidebarWidth = ref(clampSidebarWidth(uiPersistence.sidebarWidth.read()));
  /** The desktop sidebar is folded away; the main pane's top strip brings it back. */
  const sidebarCollapsed = ref(uiPersistence.sidebarCollapsed.read());
  /** What the sidebar takes from the window: nothing while it is collapsed. */
  const sidebarInset = computed(() => (sidebarCollapsed.value ? 0 : sidebarWidth.value));
  const threadListWidth = ref(clampThreadListWidth(uiPersistence.threadListWidth.read()));
  /** The new-sender review in the inbox: a one-line banner, or its sender rows. */
  const newSendersExpanded = ref(uiPersistence.newSendersExpanded.read());
  const initialLayout = layoutModeForWidth(
    typeof window !== 'undefined' ? window.innerWidth : SINGLE_PANE_BREAKPOINT + 1,
    sidebarInset.value,
    threadListWidth.value,
  );
  const isMobile = ref(initialLayout.isMobile);
  const isSinglePane = ref(initialLayout.isSinglePane);
  const isTablet = ref(initialLayout.isTablet);
  /**
   * The phone's mailbox switcher: the bottom sheet that took over what the
   * drawer offered for mail (lists, folders, accounts). The sheet registers
   * itself as an overlay, so Back and Escape close it like any other.
   */
  const mailboxSwitcherOpen = ref(false);
  /**
   * Something behind the phone's mailbox switcher wants a look (an account
   * whose server certificate is rejected). The switcher carries a dot; whoever
   * owns the condition sets it, so this store stays ignorant of what it is.
   */
  const drawerAttention = ref(false);

  function updateLayout() {
    if (typeof window !== 'undefined') {
      const layout = layoutModeForWidth(window.innerWidth, sidebarInset.value, threadListWidth.value);
      isMobile.value = layout.isMobile;
      isSinglePane.value = layout.isSinglePane;
      isTablet.value = layout.isTablet;
      if (!isMobile.value) {
        mailboxSwitcherOpen.value = false;
      }
    }
  }
  if (typeof window !== 'undefined') {
    window.addEventListener('resize', updateLayout);
    onScopeDispose(() => window.removeEventListener('resize', updateLayout));
  }
  watch([sidebarInset, threadListWidth], updateLayout, { flush: 'sync' });

  function openOmni() {
    omniMode.value = 'default';
    omniTargetThreadIds.value = [];
    omniReminderChoice.value = null;
    omniReminderFromPalette.value = false;
    omniOpen.value = true;
    inputMode.value = 'insert';
  }

  function openReminder(threadIds: string[], choice: OmniReminderChoice | null = null) {
    const ids = Array.from(new Set(threadIds)).filter(Boolean);
    if (ids.length === 0 && !choice) return;
    omniReminderFromPalette.value = omniOpen.value && omniMode.value === 'default';
    omniMode.value = 'reminder';
    omniTargetThreadIds.value = ids;
    omniReminderChoice.value = choice;
    omniOpen.value = true;
    inputMode.value = 'insert';
  }

  /** The palette's date step, for a follow-up instead of a snooze. */
  function openFollowUp(threadIds: string[]) {
    const ids = Array.from(new Set(threadIds)).filter(Boolean);
    if (ids.length === 0) return;
    omniReminderFromPalette.value = false;
    omniMode.value = 'followUp';
    omniTargetThreadIds.value = ids;
    omniReminderChoice.value = null;
    omniOpen.value = true;
    inputMode.value = 'insert';
  }

  /**
   * The date picker at the pointer. The palette keeps its own date step while
   * it is open, and a phone keeps the sheet: there is no pointer to open at.
   */
  function openReminderPicker(
    threadIds: string[],
    options: { mode?: ReminderPickerRequest['mode']; choice?: OmniReminderChoice | null; anchor?: AnchorBox | null } = {},
  ) {
    const ids = Array.from(new Set(threadIds)).filter(Boolean);
    const mode = options.mode ?? 'snooze';
    const choice = options.choice ?? null;
    if (ids.length === 0 && !choice) return;
    if (isMobile.value || (omniOpen.value && omniMode.value === 'default')) {
      if (mode === 'followUp' && !choice) openFollowUp(ids);
      else openReminder(ids, choice);
      return;
    }
    if (omniOpen.value) closeOmni();
    reminderPicker.value = { mode, threadIds: ids, choice, anchor: options.anchor ?? null };
  }

  function closeReminderPicker() {
    reminderPicker.value = null;
  }

  function leaveOmniStep(): boolean {
    if (!omniOpen.value || omniMode.value === 'default') return false;
    // Opened straight from a row, a topic or `s`: Escape closes, there is no list to return to.
    if (omniMode.value === 'reminder' && !omniReminderFromPalette.value) return false;
    omniMode.value = 'default';
    omniTargetThreadIds.value = [];
    omniReminderChoice.value = null;
    return true;
  }

  function showKeySequenceHint(hint: string) {
    keySequenceHint.value = hint;
  }

  function clearKeySequenceHint() {
    keySequenceHint.value = '';
  }

  function closeOmni() {
    omniOpen.value = false;
    omniMode.value = 'default';
    omniTargetThreadIds.value = [];
    omniReminderChoice.value = null;
    omniReminderFromPalette.value = false;
    inputMode.value = 'normal';
  }

  function toggleShortcuts() {
    shortcutsOpen.value = !shortcutsOpen.value;
  }

  function openSettings(section?: string, account?: string) {
    settingsSection.value = section ?? null;
    settingsAccount.value = account ?? null;
    // Jumping straight to a section — "Signatur bearbeiten" from a toast —
    // should land on that section, not on the list it lives in.
    settingsDetailOpen.value = section != null;
    settingsOpen.value = true;
  }

  function openSettingsDetail() {
    settingsDetailOpen.value = true;
  }

  function closeSettings() {
    settingsOpen.value = false;
    settingsDetailOpen.value = false;
  }

  function openAccountSetup() {
    settingsOpen.value = false;
    accountSetupOpen.value = true;
  }

  function closeAccountSetup() {
    accountSetupOpen.value = false;
  }

  function returnToAccountSettings() {
    accountSetupOpen.value = false;
    settingsOpen.value = true;
  }

  /**
   * Close whatever sits on top, and report whether anything was there.
   *
   * The system back gesture asks this first. Without it Tauri falls through to
   * `WebView.canGoBack()`, and since every one of these surfaces is state
   * rather than a route, there is no history entry to return to — back leaves
   * the app instead of leaving the dialog.
   *
   * Order is innermost first: account setup opens *from* settings, so backing
   * out of it must land on settings rather than skip past it.
   */
  /**
   * How many back steps the overlays currently owe.
   *
   * The back handler mirrors this into history entries, so nesting — settings,
   * then a section, then account setup — costs one press per level instead of
   * collapsing to a single one.
   */
  /**
   * Surfaces owned by other stores that the back gesture should also close.
   *
   * Registered rather than imported: the ui store must not depend on the
   * composer or topics stores just to know something is on screen, and a
   * surface that forgets to register simply keeps its old behaviour instead of
   * breaking.
   *
   * `isOpen` must read reactive state — the depth below is a computed, so a
   * plain captured boolean would be read once and never again.
   */
  const externalOverlays = ref<
    Array<{ id: number; isOpen: () => boolean; dismiss: () => void; counted?: boolean }>
  >([]);
  const backNavigations = ref<
    Array<{ id: number; isOpen: () => boolean; dismiss: () => void }>
  >([]);
  let nextOverlayId = 0;

  /** `counted: false` for a stand-in whose surface `overlayDepth` already counts. */
  function registerOverlay(entry: { isOpen: () => boolean; dismiss: () => void; counted?: boolean }) {
    // Identified by id rather than by reference: what goes into the ref comes
    // back out as a reactive proxy, so `item !== entry` never matches and the
    // entry would outlive the component that registered it.
    const id = (nextOverlayId += 1);
    externalOverlays.value.push({ id, ...entry });
    return () => {
      externalOverlays.value = externalOverlays.value.filter((item) => item.id !== id);
    };
  }

  /**
   * Register a state-backed screen below dialogs and sheets.
   *
   * Inbox folders and grouped lists are not routes, but on a phone they still
   * behave like navigation destinations. Keeping them separate from overlays
   * makes Back close a sheet or composer first, then leave the folder below.
   */
  function registerBackNavigation(entry: { isOpen: () => boolean; dismiss: () => void }) {
    const id = (nextOverlayId += 1);
    backNavigations.value.push({ id, ...entry });
    return () => {
      backNavigations.value = backNavigations.value.filter((item) => item.id !== id);
    };
  }

  const overlayDepth = computed(() => {
    let depth = externalOverlays.value.filter((entry) => entry.counted !== false && entry.isOpen()).length;
    depth += backNavigations.value.filter((entry) => entry.isOpen()).length;
    if (omniOpen.value) depth += 1;
    if (shortcutsOpen.value) depth += 1;
    if (settingsOpen.value) depth += 1;
    if (settingsOpen.value && isSinglePane.value && settingsDetailOpen.value) depth += 1;
    if (accountSetupOpen.value) depth += 1;
    return depth;
  });

  /**
   * Something covers the page: a dialog, menu, sheet, the palette or settings.
   * Unlike `overlayDepth` this leaves out back navigations, which are screens.
   */
  const modalOpen = computed(() =>
    overlayDepth.value > backNavigations.value.filter((entry) => entry.isOpen()).length,
  );

  /** The settings dialog is up and nothing (a confirm, a picker) sits on it. */
  const settingsDialogOnTop = computed(() =>
    settingsOpen.value
    && !isSinglePane.value
    && overlayDepth.value - backNavigations.value.filter((entry) => entry.isOpen()).length === 1,
  );

  function dismissTopmostOverlay(): boolean {
    // Registered surfaces sit above the built-in ones: a composer or a picker
    // is opened *from* whatever is underneath it.
    const external = externalOverlays.value.filter((entry) => entry.isOpen());
    const topExternal = external.at(-1);
    if (topExternal) {
      topExternal.dismiss();
      return true;
    }
    // Single pane: the settings detail *is* a screen of its own, so leaving it
    // returns to the section list rather than closing settings outright.
    if (settingsOpen.value && isSinglePane.value && settingsDetailOpen.value) {
      settingsDetailOpen.value = false;
      return true;
    }
    if (accountSetupOpen.value) {
      returnToAccountSettings();
      return true;
    }
    if (settingsOpen.value) {
      closeSettings();
      return true;
    }
    if (shortcutsOpen.value) {
      shortcutsOpen.value = false;
      return true;
    }
    if (omniOpen.value) {
      if (leaveOmniStep()) return true;
      closeOmni();
      return true;
    }
    const navigations = backNavigations.value.filter((entry) => entry.isOpen());
    const topNavigation = navigations.at(-1);
    if (topNavigation) {
      topNavigation.dismiss();
      return true;
    }
    return false;
  }

  function openMailboxSwitcher() {
    mailboxSwitcherOpen.value = true;
  }

  function closeMailboxSwitcher() {
    mailboxSwitcherOpen.value = false;
  }

  function setSidebarWidth(width: number) {
    sidebarWidth.value = clampSidebarWidth(width);
  }

  function setSidebarCollapsed(collapsed: boolean) {
    sidebarCollapsed.value = collapsed;
  }

  function toggleSidebar() {
    sidebarCollapsed.value = !sidebarCollapsed.value;
  }

  function setThreadListWidth(width: number) {
    threadListWidth.value = clampThreadListWidth(width);
  }

  function toggleNewSendersExpanded() {
    newSendersExpanded.value = !newSendersExpanded.value;
    uiPersistence.newSendersExpanded.write(newSendersExpanded.value);
  }

  watch(sidebarWidth, (value) => {
    uiPersistence.sidebarWidth.write(value);
  });

  watch(threadListWidth, (value) => {
    uiPersistence.threadListWidth.write(value);
  });

  watch(sidebarCollapsed, (value) => {
    uiPersistence.sidebarCollapsed.write(value);
  });

  return {
    inputMode,
    omniOpen,
    omniMode,
    omniTargetThreadIds,
    omniReminderChoice,
    keySequenceHint,
    shortcutsOpen,
    settingsOpen,
    settingsSection,
    settingsAccount,
    accountSetupOpen,
    sidebarWidth,
    sidebarCollapsed,
    sidebarInset,
    threadListWidth,
    newSendersExpanded,
    openOmni,
    openReminder,
    reminderPicker,
    openReminderPicker,
    closeReminderPicker,
    openFollowUp,
    leaveOmniStep,
    showKeySequenceHint,
    clearKeySequenceHint,
    closeOmni,
    toggleShortcuts,
    openSettings,
    closeSettings,
    openAccountSetup,
    closeAccountSetup,
    returnToAccountSettings,
    isMobile,
    isSinglePane,
    isTablet,
    dismissTopmostOverlay,
    overlayDepth,
    settingsDialogOnTop,
    modalOpen,
    registerOverlay,
    registerBackNavigation,
    settingsDetailOpen,
    openSettingsDetail,
    mailboxSwitcherOpen,
    drawerAttention,
    setSidebarWidth,
    setSidebarCollapsed,
    toggleSidebar,
    toggleNewSendersExpanded,
    setThreadListWidth,
    openMailboxSwitcher,
    closeMailboxSwitcher,
  };
});
