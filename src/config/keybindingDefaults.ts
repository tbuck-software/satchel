import { DEFAULT_KEYBINDINGS } from '@/config/keybindingMap';

export { DEFAULT_KEYBINDINGS };

/**
 * Where a binding applies. This is the runtime rule, not a label: `global` and
 * `navigation` work on every page, `mailbox` and `mail` only where a mail list
 * or reader is on screen, and none of them while a dialog, menu or the palette
 * covers the page. `cleanup` is the cleanup assistant's own page, which
 * handles its keys itself.
 */
export type KeybindingContext = 'global' | 'navigation' | 'mailbox' | 'mail' | 'cleanup';

export interface KeybindingSpec {
  action: string;
  defaultBinding: string;
  context: KeybindingContext;
  /**
   * A second key for another action, not an action of its own. It keeps its
   * own id so it can be rebound separately and saved bindings stay valid; the
   * help lists it on the row of the action it triggers.
   */
  aliasOf?: string;
  /**
   * A `g` sequence: the route it opens. Its label is the sidebar's
   * (`viewLabelKey`), so the help, the hint and the palette name it the same way.
   */
  view?: string;
}

const VIEW_LABEL_KEYS: Readonly<Record<string, string>> = {
  'new-senders': 'newSenders.title',
  calendar: 'nav.calendar',
  contacts: 'nav.contacts',
  tasks: 'nav.tasks',
};

/** The name a view shares with the sidebar; the mail lists are `nav.folders.<route>`. */
export function viewLabelKey(route: string): string {
  return VIEW_LABEL_KEYS[route] ?? `nav.folders.${route}`;
}

/** Older names a view is still found by in the palette and the shortcut editor. */
export const VIEW_ALIAS_KEYS: Readonly<Record<string, readonly string[]>> = {
  later: ['folders.snoozed', 'folders.waitingForReply'],
  done: ['folders.archive'],
};

type KeybindingSpecBase = Omit<KeybindingSpec, 'defaultBinding'>;

const KEYBINDING_SPEC_BASES: readonly KeybindingSpecBase[] = [
  { action: 'openCommandPalette', context: 'global' },
  { action: 'help', context: 'global' },
  { action: 'compose', context: 'global' },
  { action: 'undo', context: 'global' },
  { action: 'toggleSidebar', context: 'global' },
  { action: 'nextThread', context: 'mailbox' },
  { action: 'prevThread', context: 'mailbox' },
  { action: 'openItem', context: 'mailbox' },
  { action: 'leaveItem', context: 'mailbox' },
  { action: 'toggleMessage', context: 'mail' },
  { action: 'toggleAllMessages', context: 'mail' },
  { action: 'previewAttachment', context: 'mail' },
  { action: 'toggleSelection', context: 'mailbox' },
  { action: 'selectAll', context: 'mailbox' },
  { action: 'clearSelection', context: 'mailbox' },
  { action: 'reply', context: 'mail' },
  { action: 'replyAll', context: 'mail' },
  { action: 'forward', context: 'mail' },
  { action: 'markDone', context: 'mail' },
  { action: 'archive', context: 'mail', aliasOf: 'markDone' },
  { action: 'moveWaiting', context: 'mail' },
  { action: 'moveSnoozed', context: 'mail' },
  { action: 'moveInbox', context: 'mail' },
  { action: 'setAside', context: 'mail' },
  { action: 'toggleRead', context: 'mail' },
  { action: 'trash', context: 'mail' },
  { action: 'pin', context: 'mail' },
  { action: 'priority', context: 'mail' },
  { action: 'followUp', context: 'mail' },
  { action: 'fileTo', context: 'mail' },
  { action: 'addToTopic', context: 'mail', aliasOf: 'fileTo' },
  { action: 'copyLink', context: 'mail' },
  { action: 'copyMessage', context: 'mail' },
  { action: 'toggleMute', context: 'mail' },
  { action: 'markSpam', context: 'mail' },
  { action: 'markNotSpam', context: 'mail' },
  { action: 'sweepSender', context: 'mail' },
  { action: 'createTask', context: 'mail' },
  { action: 'cleanupKeepLatest', context: 'cleanup' },
  { action: 'cleanupUnsubscribe', context: 'cleanup' },
  { action: 'cleanupRule', context: 'cleanup' },
  { action: 'print', context: 'mail' },
  { action: 'goInbox', context: 'navigation', view: 'inbox' },
  { action: 'goFeeds', context: 'navigation', view: 'feeds' },
  { action: 'goLater', context: 'navigation', view: 'later' },
  { action: 'goAside', context: 'navigation', view: 'aside' },
  { action: 'goDone', context: 'navigation', view: 'done' },
  { action: 'goSent', context: 'navigation', view: 'sent' },
  { action: 'goDrafts', context: 'navigation', view: 'drafts' },
  { action: 'goOutbox', context: 'navigation', view: 'outbox' },
  { action: 'goNewSenders', context: 'navigation', view: 'new-senders' },
  { action: 'goCalendar', context: 'navigation', view: 'calendar' },
  { action: 'goContacts', context: 'navigation', view: 'contacts' },
  { action: 'goTasks', context: 'navigation', view: 'tasks' },
] as const;

export const KEYBINDING_SPECS: readonly KeybindingSpec[] = KEYBINDING_SPEC_BASES.map((spec) => ({
  ...spec,
  defaultBinding: DEFAULT_KEYBINDINGS[spec.action]!,
}));
