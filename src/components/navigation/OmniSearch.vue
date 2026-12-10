<script setup lang="ts">
import AppIcon from '@/components/ui/AppIcon.vue';
import CardButton from '@/components/ui/CardButton.vue';
import KeyCap from '@/components/ui/KeyCap.vue';
import { computed, nextTick, onBeforeUnmount, ref, watch } from 'vue';
import { Clock, RotateCcwClock, Search, X } from 'lucide';
import { useRouter } from 'vue-router';
import { useI18n } from 'vue-i18n';
import { useUiStore } from '@/stores/ui';
import { useThreadsStore } from '@/stores/threads';
import { useAccountsStore } from '@/stores/accounts';
import { useContactsStore } from '@/stores/contacts';
import { useListSearchStore } from '@/stores/listSearch';
import { useSearch, type SearchResult } from '@/composables/useSearch';
import { useCommands, type OmniCommand } from '@/composables/useCommands';
import { useRecentSearches } from '@/composables/useRecentSearches';
import { useRecentCommands } from '@/composables/useRecentCommands';
import { useThreadActions } from '@/composables/useThreadActions';
import { useToast } from '@/composables/useToast';
import { useFollowUpsStore } from '@/stores/followUps';
import { localeFormatter } from '@/utils/listTime';
import { transportErrorLabel } from '@/utils/transportLabels';
import { useFocusTrap } from '@/composables/useFocusTrap';
import { reminderSuggestions, type ReminderSuggestion } from '@/utils/reminderDate';
import { formatBinding } from '@/config/keybindings';
import { COMMAND_ICONS } from './commandIcons';
import { rankByQuery, searchQuery } from '@/utils/searchScore';
import type { BackendContact } from '@/services/backend';
import type { Account } from '@/types/mail';
import Avatar from '@/components/common/Avatar.vue';
import TimeAgo from '@/components/common/TimeAgo.vue';
import SectionHeading from '@/components/ui/SectionHeading.vue';
import { startMessageDrag, watchDragEnd } from '@/utils/appDragTarget';
import { startContactDrag } from '@/utils/contactDrag';
import { goToDestination } from '@/utils/focusReturn';

const COMMAND_LIMIT_WHILE_TYPING = 5;
const RECENT_COMMAND_LIMIT = 3;
const MAIL_LIMIT = 8;
const CONTACT_LIMIT = 4;
const ACCOUNT_LIMIT = 3;
const escapeKeyLabel = formatBinding('escape');
const enterKeyLabel = formatBinding('enter');
const showAllKeyLabel = formatBinding('mod+enter');
/** Query syntax, not prose: shown as typed, in every language. */
const SEARCH_OPERATORS = ['from:', 'subject:', 'has:attachment', 'filename:', 'larger:', 'OR'];

type OmniItem =
  | { kind: 'command'; id: string; command: OmniCommand }
  | { kind: 'recent'; id: string; recentQuery: string }
  | { kind: 'mail'; id: string; result: SearchResult }
  | { kind: 'contact'; id: string; contact: BackendContact }
  | { kind: 'account'; id: string; account: Account }
  | { kind: 'reminder'; id: string; reminder: ReminderSuggestion }
  | { kind: 'footer'; id: string };

interface OmniGroup {
  label: string;
  /** What the group acts on, set quieter after the label. */
  detail?: string;
  items: OmniItem[];
  /** Index of the first item within the flattened list. */
  start: number;
}

const { t } = useI18n();
const ui = useUiStore();
const router = useRouter();
const listSearch = useListSearchStore();
const threads = useThreadsStore();
const accounts = useAccountsStore();
const contactsStore = useContactsStore();
const threadActions = useThreadActions();
const toast = useToast();
const followUps = useFollowUpsStore();
const { query, results, loading, showLoading, errorText, warnings, hasQuery } = useSearch({ limit: 8 });
const { commands } = useCommands();
const { recent, push: pushRecent, remove: removeRecent } = useRecentSearches();
const { recentIds: recentCommandIds, record: recordCommand } = useRecentCommands();

const inputRef = ref<HTMLInputElement | null>(null);
const panelRef = ref<HTMLElement | null>(null);
const resultsRef = ref<HTMLElement | null>(null);
const activeIndex = ref(0);
const reminderQuery = ref('');
/** Bumped to rebuild the presets, which are computed against the clock at that moment. */
const reminderClock = ref(0);
/** Snooze and follow-up share one date step. */
const inDateStep = computed(() => ui.omniMode !== 'default');

// Tab jumps between result groups here and never leaves the search field, so
// the panel needs only the third part of the trap: the focus goes back to
// whatever the palette was opened from, not to `<body>`.
useFocusTrap(panelRef, { isOpen: () => ui.omniOpen, moveFocusIn: () => false });

const term = computed(() => query.value.trim().toLowerCase());
/*
 * Lowercased once per contact list and already in frequency order, so a
 * keystroke only filters. Building, lowercasing and sorting per keystroke
 * scaled with the whole address book.
 */
const contactSearchIndex = computed(() =>
  contactsStore.contacts
    .map((contact) => ({
      contact,
      text: `${contact.display_name ?? ''} ${contact.email}`.toLowerCase(),
    }))
    .sort((a, b) => (b.contact.frequency ?? 0) - (a.contact.frequency ?? 0)),
);

function matchingContacts(needle: string) {
  const matches: BackendContact[] = [];
  for (const entry of contactSearchIndex.value) {
    if (!entry.text.includes(needle)) continue;
    matches.push(entry.contact);
    if (matches.length >= CONTACT_LIMIT) break;
  }
  return matches;
}
const inputValue = computed({
  get: () => inDateStep.value ? reminderQuery.value : query.value,
  set: (value: string) => {
    if (inDateStep.value) reminderQuery.value = value;
    else query.value = value;
  },
});
const activeThread = computed(() =>
  threads.find(threads.activeThreadId),
);

const commandQuery = computed(() => searchQuery(query.value));

/** Recently run commands that exist right now, for the empty palette. */
const recentCommands = computed(() =>
  recentCommandIds.value
    .map((id) => commands.value.find((command) => command.id === id))
    .filter((command): command is OmniCommand => command !== undefined)
    .slice(0, RECENT_COMMAND_LIMIT),
);

/**
 * Every typed word has to match the title or the keywords, in any order. A
 * title match ranks first; among equals the more recently used command wins.
 */
function matchingCommands(...contexts: OmniCommand['context'][]): OmniCommand[] {
  const commandSearch = commandQuery.value;
  const candidates = commands.value.filter((command) => contexts.includes(command.context));
  if (commandSearch.tokens.length === 0) {
    const shownAsRecent = new Set(recentCommands.value.map((command) => command.id));
    return candidates.filter((command) => !command.searchOnly && !shownAsRecent.has(command.id));
  }
  return rankByQuery(candidates, commandSearch, recentCommandIds.value);
}

function commandItems(list: OmniCommand[]): OmniItem[] {
  return list.map((command) => ({ kind: 'command', id: `command:${command.id}`, command }));
}

const groups = computed<OmniGroup[]>(() => {
  const list: OmniGroup[] = [];
  let start = 0;
  const add = (label: string, items: OmniItem[], detail?: string) => {
    if (items.length === 0) return;
    list.push({ label, items, start, detail });
    start += items.length;
  };

  if (inDateStep.value) {
    void reminderClock.value;
    const followUp = ui.omniMode === 'followUp';
    const many = ui.omniTargetThreadIds.length > 1;
    const count = ui.omniTargetThreadIds.length;
    add(
      ui.omniReminderChoice
        ? ui.omniReminderChoice.title
        : followUp
          ? (many ? t('nav.omni.groups.followUpForMany', { count }) : t('nav.omni.groups.followUp'))
          : (many ? t('nav.omni.groups.reminderForMany', { count }) : t('nav.omni.groups.reminder')),
      reminderSuggestions(reminderQuery.value).map((reminder) => ({
        kind: 'reminder',
        id: `reminder:${reminder.id}`,
        reminder,
      })),
    );
    return list;
  }

  if (!term.value) {
    // Recents first: reopening the panel to re-run a search is the common
    // case, and eleven commands would push them below the fold.
    add(
      t('nav.omni.groups.recent'),
      recent.value.map((entry) => ({ kind: 'recent', id: `recent:${entry}`, recentQuery: entry })),
    );
    add(t('nav.omni.groups.recentCommands'), commandItems(recentCommands.value));
    add(
      t('nav.omni.groups.mailActions'),
      commandItems(matchingCommands('mail')),
      activeThread.value?.subject,
    );
    add(t('nav.omni.groups.navigation'), commandItems(matchingCommands('navigation')));
    add(t('nav.omni.groups.app'), commandItems(matchingCommands('app')));
    return list;
  }

  // A command match wins the first Enter. Otherwise typing "remi" could open
  // an email containing "reminder" instead of entering the reminder flow the
  // user explicitly addressed by name.
  add(
    t('nav.omni.groups.mailActions'),
    commandItems(matchingCommands('mail').slice(0, COMMAND_LIMIT_WHILE_TYPING)),
  );
  add(
    t('nav.omni.groups.mails'),
    results.value
      .slice(0, MAIL_LIMIT)
      .map((result) => ({ kind: 'mail', id: `mail:${result.messageId}`, result })),
  );
  add(
    t('nav.omni.groups.contacts'),
    matchingContacts(term.value)
      .map((contact) => ({ kind: 'contact', id: `contact:${contact.email}`, contact })),
  );
  add(
    t('nav.omni.groups.commands'),
    commandItems(matchingCommands('navigation', 'app').slice(0, COMMAND_LIMIT_WHILE_TYPING)),
  );
  add(
    t('nav.omni.groups.accounts'),
    accounts.accounts
      .filter((account) =>
        `${account.displayName} ${account.email}`.toLowerCase().includes(term.value),
      )
      .slice(0, ACCOUNT_LIMIT)
      .map((account) => ({ kind: 'account', id: `account:${account.id}`, account })),
  );
  if (results.value.length > 0) {
    add('', [{ kind: 'footer', id: 'footer:show-all' }]);
  }
  return list;
});

const flatItems = computed(() => groups.value.flatMap((group) => group.items));

const activeId = computed(() =>
  flatItems.value.length > 0 ? `omni-item-${activeIndex.value}` : undefined,
);

watch(flatItems, (items) => {
  if (activeIndex.value >= items.length) {
    activeIndex.value = 0;
  }
});

watch(inputValue, () => {
  activeIndex.value = 0;
});

watch(
  () => ui.omniMode,
  async (mode) => {
    if (mode !== 'default') reminderQuery.value = '';
    activeIndex.value = 0;
    await nextTick();
    inputRef.value?.focus();
  },
);

watch(
  () => ui.omniOpen,
  async (open) => {
    if (!open) {
      // Recents cover re-running; a stale query reopening later is confusing.
      query.value = '';
      activeIndex.value = 0;
      return;
    }
    // If the user promotes this query to the full search page, navigation can
    // reuse the chunk instead of pausing after Enter.
    void import('@/views/SearchView.vue');
    await nextTick();
    inputRef.value?.focus();
    inputRef.value?.select();
  },
  { immediate: true },
);

watch(activeIndex, async (index) => {
  await nextTick();
  // Back at the first row, the syntax hint and its group heading come back
  // with it instead of staying scrolled away above it.
  if (index === 0) {
    resultsRef.value?.scrollTo({ top: 0 });
  } else if (activeId.value) {
    document.getElementById(activeId.value)?.scrollIntoView({ block: 'nearest' });
  }
});

function move(delta: number) {
  const count = flatItems.value.length;
  if (count === 0) return;
  activeIndex.value = (activeIndex.value + delta + count) % count;
}

function jumpGroup(direction: 1 | -1) {
  const starts = groups.value.map((group) => group.start);
  if (starts.length === 0) return;
  if (direction === 1) {
    activeIndex.value = starts.find((start) => start > activeIndex.value) ?? (starts[0] ?? activeIndex.value);
    return;
  }
  const currentStart =
    [...starts].reverse().find((start) => start <= activeIndex.value) ?? (starts[0] ?? activeIndex.value);
  activeIndex.value =
    [...starts].reverse().find((start) => start < currentStart) ?? (starts.at(-1) ?? activeIndex.value);
}

/*
 * A mail or a contact dragged out of the panel is on its way to the composer
 * or a folder underneath. The panel steps aside for the drag, after the
 * browser has taken its picture of the row, and closes once it ends. Should
 * the end never arrive, the panel comes back on the next pointer move or key.
 */
const dragging = ref(false);
let stopDragWatch: (() => void) | null = null;

function endDragging() {
  stopDragWatch?.();
  stopDragWatch = null;
  dragging.value = false;
}

function isDraggable(item: OmniItem): boolean {
  if (ui.isMobile) return false;
  // A draft opens in the composer; it has no original to attach.
  return (item.kind === 'mail' && !item.result.isDraft) || item.kind === 'contact';
}

function onItemDragStart(event: DragEvent, item: OmniItem) {
  if (item.kind === 'mail') startMessageDrag(event, [item.result.messageId]);
  else if (item.kind === 'contact') startContactDrag(event, [{ email: item.contact.email, name: item.contact.display_name }]);
  else return;
  setTimeout(() => {
    dragging.value = true;
    stopDragWatch = watchDragEnd(endDragging);
  }, 0);
}

function onItemDragEnd() {
  if (!dragging.value) return;
  endDragging();
  close();
}

watch(() => ui.omniOpen, (open) => { if (!open) endDragging(); });
onBeforeUnmount(endDragging);

function close() {
  ui.closeOmni();
}

function showAll() {
  const raw = query.value.trim();
  if (!raw) return;
  openSearchWith(raw);
}

/** Every result, as the list search over all mail — one search UI, not two. */
function openSearchWith(raw: string) {
  pushRecent(raw);
  goToDestination();
  close();
  listSearch.open(raw, 'all');
  void router.push({ name: 'inbox' });
}

function activate(item: OmniItem) {
  switch (item.kind) {
    case 'command':
      recordCommand(item.command.id);
      if (item.command.id.startsWith('view:')) goToDestination();
      void item.command.run();
      if (ui.omniMode === 'default') close();
      break;
    case 'recent':
      openSearchWith(item.recentQuery);
      break;
    case 'mail': {
      const raw = query.value.trim();
      if (raw) pushRecent(raw);
      threads.selectThread(item.result.threadId);
      goToDestination();
      close();
      void router.push({ name: 'thread', params: { id: item.result.threadId } });
      break;
    }
    case 'contact':
      openSearchWith(`from:${item.contact.email}`);
      break;
    case 'account':
      accounts.setActiveAccount(item.account.id);
      threads.workflowFilter = 'all';
      threads.setMailboxFilter({ kind: 'section', value: 'inbox' });
      goToDestination();
      close();
      void router.push({ name: 'inbox' });
      break;
    case 'reminder': {
      // A preset can lapse while the palette sits open ("This afternoon" at 14:00).
      if (item.reminder.date.getTime() <= Date.now()) {
        reminderClock.value += 1;
        activeIndex.value = 0;
        break;
      }
      const choice = ui.omniReminderChoice;
      const followUp = ui.omniMode === 'followUp';
      const targets = [...ui.omniTargetThreadIds];
      const isoDate = item.reminder.date.toISOString();
      close();
      if (choice) choice.onChoose(isoDate);
      else if (followUp) void scheduleFollowUps(targets, item.reminder.date);
      else void threadActions.snoozeAt(targets, isoDate);
      break;
    }
    case 'footer':
      showAll();
      break;
  }
}

async function scheduleFollowUps(threadIds: string[], date: Date) {
  try {
    for (const id of threadIds) await followUps.schedule(id, date.toISOString());
    toast.success(t('thread.followUp.scheduled', {
      date: localeFormatter('followUpScheduled', { day: '2-digit', month: 'short' }).format(date),
    }));
  } catch (error) {
    toast.error(t('thread.followUp.failed', { detail: transportErrorLabel(error) }));
  }
}

function onEnter(event: KeyboardEvent) {
  if (ui.omniMode === 'default' && (event.metaKey || event.ctrlKey)) {
    showAll();
    return;
  }
  const item = flatItems.value[activeIndex.value];
  if (item) {
    activate(item);
  } else if (hasQuery.value) {
    showAll();
  }
}
</script>

<template>
  <Teleport to="body">
    <Transition name="fade">
      <div v-if="ui.omniOpen" class="backdrop" :class="{ 'backdrop--dragging': dragging }" @click.self="close()">
        <section ref="panelRef" class="panel" role="dialog" aria-modal="true" :aria-label="$t('nav.omni.ariaLabel')">
          <div class="search-row">
            <AppIcon size="sm" :icon="Search" opacity="0.4" />
            <input
              ref="inputRef"
              v-model="inputValue"
              type="search" autocorrect="off"
              :placeholder="ui.omniMode === 'followUp'
                ? $t('nav.omni.followUpPlaceholder')
                : ui.omniMode === 'reminder'
                  ? $t('nav.omni.reminderPlaceholder')
                  : $t('nav.omni.placeholder')"
              :aria-label="$t('nav.omni.queryLabel')"
              role="combobox"
              aria-expanded="true"
              aria-controls="omni-list"
              :aria-activedescendant="activeId"
              @keydown.down.prevent="move(1)"
              @keydown.up.prevent="move(-1)"
              @keydown.tab.exact.prevent="jumpGroup(1)"
              @keydown.shift.tab.prevent="jumpGroup(-1)"
              @keydown.enter.prevent="onEnter"
            />
            <span
              class="spinner-slot"
              :class="{ 'spinner-slot--visible': ui.omniMode === 'default' && showLoading }"
              :aria-label="ui.omniMode === 'default' && showLoading ? $t('nav.omni.searching') : undefined"
              aria-live="polite"
            />
          </div>

          <div ref="resultsRef" class="results-region">
            <p v-for="warning in ui.omniMode === 'default' ? warnings : []" :key="warning" class="warning" role="status">
              {{ warning }}
            </p>

            <!-- The operators live here rather than in the placeholder: the
                 field asks one plain question, and this line goes away as soon
                 as there is a query to narrow. -->
            <p v-if="ui.omniMode === 'default' && !hasQuery" class="syntax-hint">
              {{ $t('nav.omni.syntaxHint') }}
              <code v-for="operator in SEARCH_OPERATORS" :key="operator">{{ operator }}</code>
            </p>

            <p v-if="ui.omniMode === 'default' && errorText" class="state state--error" role="alert">{{ errorText }}</p>

            <div v-else-if="flatItems.length > 0" id="omni-list" class="list" role="listbox" :aria-label="$t('nav.omni.results')">
            <template v-for="group in groups" :key="group.label || 'footer'">
              <SectionHeading v-if="group.label" :label="group.label" :detail="group.detail" role="presentation" class="group-heading" />
              <CardButton
                v-for="(item, offset) in group.items"
                :id="`omni-item-${group.start + offset}`"
                :key="item.id"
                role="option"
                :aria-selected="group.start + offset === activeIndex"
                :aria-keyshortcuts="item.kind === 'command' ? item.command.shortcut?.aria : undefined"
                class="row"
                :class="{ active: group.start + offset === activeIndex, 'row--command': item.kind === 'command', 'row--compact': item.kind === 'command' || item.kind === 'recent', 'row--reminder': item.kind === 'reminder', 'row--footer': item.kind === 'footer' }"
                :draggable="isDraggable(item)"
                @dragstart="onItemDragStart($event, item)"
                @dragend="onItemDragEnd"
                @click="activate(item)"
                @mouseenter="activeIndex = group.start + offset"
              >
                <template v-if="item.kind === 'command'">
                  <span class="row-icon" aria-hidden="true">
                    <AppIcon v-if="item.command.icon" :icon="COMMAND_ICONS[item.command.icon]" />
                  </span>
                  <span class="row-title">{{ item.command.title }}</span>
                  <span v-if="item.command.shortcut" class="command-shortcut">
                    <KeyCap v-for="(key, index) in item.command.shortcut.keys" :key="index">{{ key }}</KeyCap>
                  </span>
                </template>

                <template v-else-if="item.kind === 'recent'">
                  <span class="row-icon" aria-hidden="true">
                    <AppIcon :icon="RotateCcwClock" />
                  </span>
                  <span class="row-title">{{ item.recentQuery }}</span>
                  <!-- span, not button: options must not nest interactive elements -->
                  <span
                    class="recent-remove"
                    role="button"
                    tabindex="-1"
                    :aria-label="$t('nav.omni.removeRecentNamed', { query: item.recentQuery })"
                    :title="$t('nav.omni.removeRecent')"
                    @click.stop="removeRecent(item.recentQuery)"
                  >
                    <AppIcon size="sm" :icon="X" />
                  </span>
                </template>

                <template v-else-if="item.kind === 'mail'">
                  <Avatar :name="item.result.fromName" :email="item.result.fromAddress" :size="30" />
                  <span class="hit-body">
                    <span class="hit-top">
                      <strong :class="{ unread: !item.result.isRead }">{{ item.result.fromName }}</strong>
                      <TimeAgo :date="item.result.date" class="hit-time" />
                    </span>
                    <span class="hit-subject">{{ item.result.subject }}</span>
                    <span v-if="item.result.snippet !== item.result.subject" class="snippet">
                      <template v-for="(segment, index) in item.result.snippetSegments" :key="index">
                        <mark v-if="segment.marked">{{ segment.text }}</mark>
                        <template v-else>{{ segment.text }}</template>
                      </template>
                    </span>
                  </span>
                </template>

                <template v-else-if="item.kind === 'contact'">
                  <Avatar :name="item.contact.display_name ?? item.contact.email" :email="item.contact.email" :size="30" />
                  <span class="hit-body">
                    <span class="row-title">{{ item.contact.display_name || item.contact.email }}</span>
                    <span class="row-subtitle">{{ item.contact.email }}</span>
                  </span>
                </template>

                <template v-else-if="item.kind === 'account'">
                  <Avatar :name="item.account.displayName" :email="item.account.email" :size="30" />
                  <span class="hit-body">
                    <span class="row-title">{{ item.account.displayName }}</span>
                    <span class="row-subtitle">{{ $t('nav.omni.activateAccount') }} · {{ item.account.email }}</span>
                  </span>
                </template>

                <template v-else-if="item.kind === 'reminder'">
                  <span class="reminder-icon" aria-hidden="true">
                    <AppIcon size="lg" :icon="Clock" />
                  </span>
                  <span class="reminder-copy">
                    <strong>{{ item.reminder.label }}</strong>
                    <small>{{ item.reminder.detail }}</small>
                  </span>
                  <span class="command-shortcut"><KeyCap>{{ enterKeyLabel }}</KeyCap></span>
                </template>

                <template v-else>
                  <span class="footer-label">{{ $t('nav.omni.showAll') }}</span>
                  <KeyCap class="footer-kbd">{{ showAllKeyLabel }}</KeyCap>
                </template>
              </CardButton>
            </template>
            </div>

            <p v-else-if="inDateStep" class="state state--hint">
              {{ $t('nav.omni.noReminderDate') }}
            </p>
            <p v-else-if="showLoading" class="state">{{ $t('nav.omni.searchingState') }}</p>
            <p v-else-if="loading" class="state state--waiting" aria-hidden="true">&nbsp;</p>
            <p v-else-if="hasQuery" class="state">{{ $t('nav.omni.noResults') }}</p>
            <p v-else class="state state--hint">
              {{ $t('nav.omni.hint') }}
            </p>
          </div>

          <!-- The three keys every visit needs. Tab between groups and the
               full-search chord live in the shortcut help; the full-search
               row carries its own cap whenever there are results. -->
          <footer class="hints" aria-hidden="true">
            <span><KeyCap>↑</KeyCap><KeyCap>↓</KeyCap> {{ $t('nav.omni.hints.navigate') }}</span>
            <span><KeyCap>{{ enterKeyLabel }}</KeyCap> {{ $t('common.open') }}</span>
            <span><KeyCap>{{ escapeKeyLabel }}</KeyCap> {{ inDateStep ? $t('common.back') : $t('common.close') }}</span>
          </footer>
        </section>
      </div>
    </Transition>
  </Teleport>
</template>

<style scoped>
.backdrop {
  position: fixed;
  inset: 0;
  background: var(--bg-backdrop);
  backdrop-filter: blur(4px);
  display: grid;
  place-items: start center;
  /* Hangs from the pane header line rather than a share of the window: at
     10vh the panel's top edge cut through the reader's subject, which peeked
     out above it as half a line of text. */
  padding-top: 64px;
  z-index: 100;
}

/* Out of the way of a drag that started in it: drops land on what is below. */
.backdrop--dragging {
  opacity: 0;
  pointer-events: none;
}

.panel {
  width: min(680px, 92vw);
  height: min(640px, 80vh);
  background: var(--bg-overlay);
  border: 1px solid var(--border-color);
  border-radius: var(--radius-lg);
  box-shadow: var(--shadow-lg);
  overflow: hidden;
  display: grid;
  grid-template-rows: auto minmax(0, 1fr) auto;
}

.results-region {
  min-height: 0;
  overflow-y: auto;
  scrollbar-gutter: stable;
  /* A selected row scrolled into view stops clear of the footer's rule; on the
     last row that reveals the list's closing padding as well. */
  scroll-padding-bottom: var(--space-md);
}

.search-row {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 12px 16px;
  border-bottom: 1px solid var(--border-color-muted);
}

.search-row input {
  flex: 1;
  border: 0;
  background: transparent;
  padding: 0;
  font-size: var(--font-size-lg);
  outline: none;
  min-width: 0;
}

.search-row input::placeholder {
  color: var(--text-tertiary);
}

.spinner-slot {
  width: 13px;
  height: 13px;
  flex-shrink: 0;
  border: 2px solid var(--border-color);
  border-top-color: var(--accent-primary);
  border-radius: 50%;
  opacity: 0;
}

.spinner-slot--visible {
  opacity: 1;
  animation: spin 0.7s linear infinite;
}

@keyframes spin {
  to { transform: rotate(360deg); }
}

@media (prefers-reduced-motion: reduce) {
  .spinner-slot--visible { animation-duration: 2s; }
}

/* No fade above the footer: a gradient over the last visible row made an
   available command look disabled. The footer's rule is the scroll edge, and
   the list ends on clear padding. */
.list {
  padding: 6px 6px var(--space-md);
  display: grid;
  gap: 2px;
}

.syntax-hint {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-1-5);
  margin: 0;
  padding: var(--space-2-5) var(--space-lg) 0;
  color: var(--text-tertiary);
  font-size: var(--font-size-xs);
}

.syntax-hint code {
  padding: 0 var(--space-1-5);
  border-radius: var(--radius-xs);
  background: var(--bg-raised);
  color: var(--text-secondary);
  font-family: var(--font-mono);
  font-size: var(--font-size-2xs);
  line-height: 1.6;
}

/* Group names label the commands, they are not content: one step quieter
   than the rows, so the commands read first. */
.group-heading {
  padding: 8px 10px 2px;
}

.group-heading :deep(.section-heading__label) {
  font-size: var(--font-size-xs);
  font-weight: var(--weight-medium);
}

.row {
  width: 100%;
  text-align: left;
  border: 0;
  background: transparent;
  border-radius: var(--radius-sm);
  padding: 8px 10px;
  display: grid;
  grid-template-columns: auto minmax(0, 1fr);
  align-items: center;
  gap: 10px;
  font: inherit;
  /* Commands are the content here; in a quieter ink they read as disabled. */
  color: var(--text-primary);
  cursor: pointer;
  /* No fade: the selection follows the arrow keys, and a highlight still
     easing in behind a fast keypress points at the row before. */
}

.row:hover {
  background: var(--bg-hover);
}

/* The row Enter will run, marked the way the open thread is in the list: a
   tinted fill alone was a step neighbours could be mistaken for, the petrol
   ring is not. */
.row.active {
  background: var(--bg-active);
  box-shadow: var(--selection-edge);
}

.row--command {
  grid-template-columns: auto minmax(0, 1fr) auto;
}

.row--reminder {
  grid-template-columns: auto minmax(0, 1fr) auto;
  min-height: 58px;
}

.reminder-icon {
  display: grid;
  width: 34px;
  height: 34px;
  place-items: center;
  border: 1px solid color-mix(in srgb, var(--accent-purple) 35%, var(--border-color));
  border-radius: var(--radius-sm);
  background: color-mix(in srgb, var(--accent-purple) 12%, var(--bg-base));
  color: var(--accent-purple);
}

.reminder-copy {
  display: grid;
  gap: 2px;
  min-width: 0;
}

.reminder-copy strong {
  color: var(--text-primary);
  font-size: var(--font-size-sm);
  font-weight: var(--weight-strong);
}

.reminder-copy small {
  overflow: hidden;
  color: var(--text-tertiary);
  font-size: var(--font-size-xs);
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* One column for every cap: a fixed cell, caps flush right, so a chord and
   a single letter end on the same edge and start inside the same cell. */
.command-shortcut {
  display: inline-flex;
  justify-content: flex-end;
  gap: var(--space-xs);
  min-width: 4.5rem;
}

/* Recent rows carry a third column for the remove control. */
.row:has(.recent-remove) {
  grid-template-columns: auto minmax(0, 1fr) auto;
}

.recent-remove {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 22px;
  border-radius: var(--radius-xs);
  color: var(--text-tertiary);
  opacity: 0;
  transition:
    opacity var(--duration-fast) var(--ease-out),
    background var(--duration-fast) var(--ease-out),
    color var(--duration-fast) var(--ease-out);
}

.row.active .recent-remove,
.row:hover .recent-remove {
  opacity: 1;
}

.recent-remove:hover {
  background: var(--bg-active-hover);
  color: var(--text-primary);
}

.row-icon {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 20px;
  height: 20px;
  color: var(--text-secondary);
}

/*
 * Commands and recent searches are one line each, at a desktop list density
 * (36px): fourteen commands fit where eleven did. Mail and contact hits keep
 * their avatar rows.
 */
.row--compact {
  min-height: 36px;
  padding-block: var(--space-1-5);
}

.row.active .row-icon,
.row:hover .row-icon {
  color: var(--text-primary);
}

.row-title {
  font-size: var(--font-size-md);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.row-subtitle {
  font-size: var(--font-size-xs);
  color: var(--text-tertiary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.hit-body {
  display: grid;
  gap: 2px;
  min-width: 0;
}

.hit-top {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 8px;
  min-width: 0;
}

.hit-top strong {
  font-size: var(--font-size-md);
  font-weight: var(--weight-semibold);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.hit-top strong.unread {
  font-weight: var(--weight-bold);
  color: var(--text-primary);
}

.hit-time {
  flex-shrink: 0;
  color: var(--text-tertiary);
  font-size: var(--font-size-xs);
  font-variant-numeric: tabular-nums;
}

.hit-subject,
.snippet {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.hit-subject {
  font-size: var(--font-size-sm);
  color: var(--text-primary);
}

.snippet {
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
}

.snippet mark {
  background: transparent;
  color: var(--text-accent);
  font-weight: var(--weight-strong);
}

.row--footer {
  grid-template-columns: minmax(0, 1fr) auto;
  justify-items: start;
}

.footer-label {
  color: var(--text-accent);
  font-size: var(--font-size-sm);
  font-weight: var(--weight-semibold);
}

.footer-kbd {
  justify-self: end;
}

.warning {
  margin: 0;
  padding: 6px 16px;
  border-bottom: 1px solid var(--border-color-muted);
  color: var(--accent-amber);
  font-size: var(--font-size-xs);
}

.state {
  margin: 0;
  padding: 24px 16px;
  text-align: center;
  color: var(--text-tertiary);
  font-size: var(--font-size-sm);
}

.state--error {
  color: var(--accent-red);
}

.state--hint {
  color: var(--text-tertiary);
}

.state--waiting {
  min-height: 66px;
}

.hints {
  display: flex;
  align-items: center;
  gap: 14px;
  padding: 8px 16px;
  border-top: 1px solid var(--border-color-muted);
  color: var(--text-tertiary);
  font-size: var(--font-size-xs);
}

.hints span {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}

/* A phone has no room for a dialog floating a tenth of the way down with a
   hint row underneath: the results were cut off and the hints pushed off the
   edge. Full bleed instead, like every other modal — the search *is* the
   screen while it is open. */
@media (max-width: 1020px) {
  .backdrop {
    padding-top: 0;
    place-items: stretch;
    background: var(--bg-base);
    backdrop-filter: none;
  }

  .panel {
    width: 100%;
    height: 100%;
    padding:
      var(--satchel-safe-area-top)
      var(--satchel-safe-area-right)
      var(--satchel-safe-area-bottom)
      var(--satchel-safe-area-left);
    border: 0;
    border-radius: 0;
    box-shadow: none;
    grid-template-rows: auto minmax(0, 1fr) auto;
    /* Grid tracks size to their content by default, so the hint row — four
       items on one line — pushed the panel wider than the screen and both
       edges were clipped. minmax(0, 1fr) lets the column be narrower than
       what is in it. */
    grid-template-columns: minmax(0, 1fr);
  }

  /* Four keyboard hints do not fit a phone width, and none of them describe a
     gesture that exists there. */
  .hints {
    display: none;
  }
}
</style>
