<script setup lang="ts">
import AppIcon from '@/components/ui/AppIcon.vue';
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue';
import { ChevronLeft, ChevronRight, Plus, Upload } from 'lucide';
import { useInvitesStore } from '@/stores/invites';
import { useAccountsStore } from '@/stores/accounts';
import { useCalendarUiStore } from '@/stores/calendarUi';
import { useUiStore } from '@/stores/ui';
import { useSettingsStore } from '@/stores/settings';
import { useCalendarDefaultsStore } from '@/stores/calendarDefaults';
import { pageKeyBlocked } from '@/composables/pageKeys';
import { useToast } from '@/composables/useToast';
import { useConfirm } from '@/composables/useConfirm';
import { calendarWriteGranted } from '@/composables/calendarWriteGrant';
import { useReminderLimit } from '@/composables/useReminderLimit';
import { useRecurrenceScope, type RecurrenceScope } from '@/composables/useRecurrenceScope';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { backendErrorKey } from '@/utils/backendErrors';
import { useCalendarSplitNotices } from '@/composables/useCalendarSplitNotices';
import { useInviteSeriesConfirm } from '@/composables/useInviteSeriesConfirm';
import { inviteAcceptsResponse, isWholeInviteSeries } from '@/utils/inviteMethods';
import { focusedItem } from '@/utils/calendarFocus';
import {
  addDays,
  addMonths,
  calendarSourceKey,
  deleteConfirmKey,
  draftFromItem,
  emptyDraft,
  filterInvitesWithoutMirroredEvents,
  itemFromEvent,
  itemFromInvite,
  sourceColorMap,
  startOfDay,
  weekDays,
  type CalendarEventDraft,
  type CalendarItem,
} from '@/utils/calendarGrid';
import type { AnchorBox } from '@/utils/popoverPlacement';
import CalendarMonthGrid from '@/components/calendar/CalendarMonthGrid.vue';
import CalendarDayAgenda from '@/components/calendar/CalendarDayAgenda.vue';
import CalendarWeekGrid from '@/components/calendar/CalendarWeekGrid.vue';
import CalendarPopover from '@/components/calendar/CalendarPopover.vue';
import EventDetailsPopover from '@/components/calendar/EventDetailsPopover.vue';
import QuickCreatePopover from '@/components/calendar/QuickCreatePopover.vue';
import RecurrenceScopeDialog from '@/components/calendar/RecurrenceScopeDialog.vue';
import SeriesSplitNotices from '@/components/calendar/SeriesSplitNotices.vue';
import EventEditorDialog, {
  type EventEditorPayload,
} from '@/components/calendar/EventEditorDialog.vue';
import AppBanner from '@/components/ui/AppBanner.vue';
import AppButton from '@/components/ui/AppButton.vue';
import ErrorState from '@/components/ui/ErrorState.vue';
import IconButton from '@/components/ui/IconButton.vue';
import SegmentedControl from '@/components/ui/SegmentedControl.vue';
import { useI18n } from 'vue-i18n';
import { holdOpener } from '@/utils/focusReturn';

const { d, locale, t } = useI18n();

const viewOptions = computed(() => [
  { value: 'month', label: t('calendar.view.month'), title: t('calendar.view.monthTitle') },
  { value: 'week', label: t('calendar.view.week'), title: t('calendar.view.weekTitle') },
  { value: 'day', label: t('calendar.view.day'), title: t('calendar.view.dayTitle') },
]);

const invites = useInvitesStore();
const accounts = useAccountsStore();
const calendarUi = useCalendarUiStore();
const toast = useToast();
const { ask } = useConfirm();
const confirmSeries = useInviteSeriesConfirm();
const scopeQuestion = useRecurrenceScope();

const viewMode = computed(() => calendarUi.viewMode);
const ui = useUiStore();
const settings = useSettingsStore();
const calendarDefaults = useCalendarDefaultsStore();
/** The phone's month: a compact grid plus the picked day's agenda below it. */
const phoneMonth = computed(() => ui.isMobile && viewMode.value === 'month');
const agendaDays = computed(() => [anchor.value]);

function pickDay(day: Date) {
  calendarUi.setAnchor(day);
}
const anchor = computed(() => calendarUi.anchor);
const selected = ref<{ item: CalendarItem; anchor: AnchorBox } | null>(null);
const quick = ref<{ draft: CalendarEventDraft; anchor: AnchorBox } | null>(null);
const editorDraft = ref<CalendarEventDraft | null>(null);
const saving = ref(false);
const filePicker = ref<HTMLInputElement | null>(null);
const loadErrorText = computed(() => invites.loadError == null ? undefined : backendErrorLabel(invites.loadError.cause));

onMounted(() => {
  void invites.load();
  void accounts.load();
  window.addEventListener('keydown', onKeydown);
  // Refresh the remote mirrors in the background; surface only real errors.
  void invites
    .syncRemote()
    .then((errors) => {
      // Summary entries are message keys (with the failing account as a
      // parameter), never sentences — the toast showed the raw key.
      if (errors.length > 0) toast.error(backendErrorLabel(errors[0]));
    })
    .catch((error: unknown) => toast.error(backendErrorLabel(error)));
});

onUnmounted(() => {
  window.removeEventListener('keydown', onKeydown);
});

function setViewMode(value: string) {
  calendarUi.setViewMode(value as 'month' | 'week' | 'day');
}

// Responding to an invite can mirror it into the local events table under the
// same UID — the event wins, the invite chip disappears.
const allItems = computed<CalendarItem[]>(() => {
  const events = invites.events.map(itemFromEvent);
  const inviteItems = filterInvitesWithoutMirroredEvents(invites.events, invites.items)
    .map(itemFromInvite)
    .filter((item): item is CalendarItem => item !== null);
  const merged = [...events, ...inviteItems];
  const colors = sourceColorMap([
    ...merged.map((item) => item.sourceKey),
    ...invites.sources.map((source) => calendarSourceKey(source.source, source.remote_id)),
  ]);
  return merged.map((item) => ({ ...item, color: colors.get(item.sourceKey) ?? null }));
});

/** What the grids render: everything except sidebar-hidden sources. */
const items = computed(() =>
  allItems.value.filter((item) => !calendarUi.isSourceHidden(item.sourceKey)),
);

// Only what can be answered: an undated row has nothing else to offer than
// Accept/Maybe/Decline.
const undatedInvites = computed(() =>
  invites.items.filter((invite) => !invite.starts_at && inviteAcceptsResponse(invite)),
);

const gridDays = computed(() =>
  viewMode.value === 'day' ? [startOfDay(anchor.value)] : weekDays(anchor.value),
);

const rangeLabel = computed(() => {
  if (viewMode.value === 'month') {
    return new Intl.DateTimeFormat(locale.value, { month: 'long', year: 'numeric' }).format(anchor.value);
  }
  if (viewMode.value === 'day') return d(anchor.value, 'long');
  const [first, , , , , , last] = weekDays(anchor.value);
  if (!first || !last) return '';
  if (first.getMonth() === last.getMonth()) {
    const monthYear = new Intl.DateTimeFormat(locale.value, {
      month: 'long',
      year: 'numeric',
    }).format(first);
    return t('calendar.range.weekSameMonth', {
      first: first.getDate(),
      last: last.getDate(),
      monthYear,
    });
  }
  const firstLabel = first.toLocaleDateString(locale.value, {
    day: 'numeric',
    month: 'short',
    year: first.getFullYear() === last.getFullYear() ? undefined : 'numeric',
  });
  const lastLabel = last.toLocaleDateString(locale.value, {
    day: 'numeric',
    month: 'short',
    year: 'numeric',
  });
  return t('calendar.range.span', { start: firstLabel, end: lastLabel });
});

function navigate(direction: 1 | -1) {
  if (viewMode.value === 'month') calendarUi.setAnchor(addMonths(anchor.value, direction));
  else if (viewMode.value === 'week') calendarUi.setAnchor(addDays(anchor.value, direction * 7));
  else calendarUi.setAnchor(addDays(anchor.value, direction));
}

function goToday() {
  calendarUi.setAnchor(new Date());
}

function openDay(day: Date) {
  calendarUi.setAnchor(day);
  setViewMode('day');
}

function newEvent() {
  const at = new Date();
  at.setMinutes(0, 0, 0);
  at.setHours(at.getHours() + 1);
  editorDraft.value = emptyDraft(at);
  void refreshWriteGrant(editorAccountId.value);
  void refreshReminderLimit();
}

function selectItem(item: CalendarItem, anchorBox: AnchorBox) {
  quick.value = null;
  selected.value = { item, anchor: anchorBox };
}

function createAt(date: Date, anchorBox: AnchorBox) {
  selected.value = null;
  void refreshWriteGrant(newEventAccountId.value);
  void refreshReminderLimit();
  quick.value = { draft: emptyDraft(date), anchor: anchorBox };
}

function editItem(item: CalendarItem) {
  selected.value = null;
  editorDraft.value = draftFromItem(item);
  void refreshWriteGrant(editorAccountId.value);
}

async function quickSave(title: string) {
  if (!quick.value) return;
  const current = quick.value;
  const { draft } = current;
  const saved = await saveEvent({
    id: null,
    title,
    location: null,
    description: null,
    allDay: draft.allDay,
    startsAt: draft.start.toISOString(),
    endsAt: draft.end.toISOString(),
    attendees: [],
    sendInvites: false,
    reminders: calendarDefaults.defaultReminder === null ? [] : [calendarDefaults.defaultReminder],
    recurrence: null,
    timeZone: Intl.DateTimeFormat().resolvedOptions().timeZone,
  });
  if (saved && quick.value === current) quick.value = null;
}

function quickMore(title: string) {
  if (!quick.value) return;
  editorDraft.value = { ...quick.value.draft, title };
  quick.value = null;
}

async function confirmInviteResponse(inviteId: string) {
  const invite = invites.items.find((entry) => entry.id === inviteId);
  if (!invite || !isWholeInviteSeries(invite) || !invite.recurrence_unbounded) return true;
  const shown = selected.value;
  selected.value = null;
  if (await confirmSeries()) return true;
  selected.value = shown;
  return false;
}

async function respond(item: CalendarItem, response: 'accepted' | 'declined' | 'tentative') {
  if (!await confirmInviteResponse(item.id)) return;
  const labels = {
    accepted: t('calendar.toast.accepted'),
    declined: t('calendar.toast.declined'),
    tentative: t('calendar.toast.tentative'),
  } as const;
  try {
    if (item.kind === 'event') await respondToEventWithGrant(item.id, response);
    else await invites.respond(item.id, response);
    selected.value = null;
    toast.success(labels[response]);
  } catch (err) {
    await reloadAfterRemoteConflict(err);
    toast.error(t('calendar.toast.rsvpFailed', { error: backendErrorLabel(err) }));
  }
}

/** An answer that finds Google write access missing offers the consent, then retries once. */
async function respondToEventWithGrant(id: string, response: 'accepted' | 'declined' | 'tentative') {
  const resumeOpener = holdOpener();
  try {
    await invites.respondToEvent(id, response);
  } catch (err) {
    const accountId = invites.events.find((event) => event.id === id)?.account_id;
    if (backendErrorKey(err) !== WRITE_ACCESS_MISSING || !accountId) throw err;
    resumeOpener();
    const confirmed = await ask({
      title: t('calendar.writeAccess.confirmTitle'),
      body: t('calendar.writeAccess.confirmBody'),
      confirmLabel: t('calendar.writeAccess.grant'),
    });
    if (!confirmed || !await grantWriteAccess(accountId)) throw err;
    await invites.respondToEvent(id, response);
  }
}

async function respondUndated(inviteId: string, response: 'accepted' | 'declined' | 'tentative') {
  if (!await confirmInviteResponse(inviteId)) return;
  try {
    await invites.respond(inviteId, response);
    toast.success(t('calendar.toast.rsvpSent'));
  } catch (err) {
    toast.error(t('calendar.toast.rsvpFailed', { error: backendErrorLabel(err) }));
  }
}

async function removeItem(item: CalendarItem) {
  // The details card floats above every modal, so it steps aside for the
  // question and comes back if the answer is no.
  const shown = selected.value;
  selected.value = null;
  // One occurrence of a series asks which part to delete instead of yes/no.
  let scope: RecurrenceScope | undefined;
  if (item.occurrence) {
    const picked = await scopeQuestion.ask('delete', isSeriesMaster(item.id));
    if (!picked) {
      selected.value = shown;
      return;
    }
    scope = picked;
  } else {
    const confirmed = await ask({
      title: t('calendar.event.deleteConfirmTitle'),
      body: t(deleteConfirmKey(item)),
      detail: item.title,
      confirmLabel: t('calendar.event.delete'),
      tone: 'danger',
    });
    if (!confirmed) {
      selected.value = shown;
      return;
    }
  }
  try {
    await deleteWithGrant(item, scope);
    selected.value = null;
    toast.success(t('calendar.toast.eventDeleted'));
    void seriesSplits.refresh();
  } catch (err) {
    await reloadAfterRemoteConflict(err);
    // The write may have settled, or run into, an earlier series change.
    void seriesSplits.refresh();
    if (await splitStored(err)) return;
    toast.error(t('calendar.toast.deleteFailed', { error: backendErrorLabel(err) }));
  }
}

function isSeriesMaster(id: string): boolean {
  return invites.events.find((event) => event.id === id)?.recurrence_instance === 2;
}

/** The change is journalled, finishing or waiting for the user: not one to retry. */
async function splitStored(err: unknown): Promise<boolean> {
  const key = backendErrorKey(err);
  if (key !== 'backend.errors.calendarSplitPending' && key !== 'backend.errors.calendarSplitAttention') {
    return false;
  }
  toast.info(backendErrorLabel(err));
  await invites.load().catch(() => {});
  return true;
}

const seriesSplits = useCalendarSplitNotices(() => void invites.load());
const { splits, dismissedCount, showDismissed } = seriesSplits;

const WRITE_ACCESS_MISSING = 'backend.errors.googleCalendarWriteAccessMissing';

/** Google write access, per account: true once the grant is known to exist. */
const writeGranted = ref<Record<string, boolean>>({});

function isGoogleCalendarAccount(accountId: string | null | undefined): boolean {
  return Boolean(accountId) && invites.sources.some(
    (source) => source.source === 'google' && source.account_id === accountId);
}

async function refreshWriteGrant(accountId: string | null | undefined) {
  if (!accountId || !isGoogleCalendarAccount(accountId) || writeGranted.value[accountId] !== undefined) return;
  try {
    writeGranted.value = { ...writeGranted.value, [accountId]: await calendarWriteGranted(accountId) };
  } catch {
    // Unknown stays unknown; a refused write reports the missing grant itself.
  }
}

/** Run the Google consent for calendar write access; true once it is granted. */
async function grantWriteAccess(accountId: string): Promise<boolean> {
  try {
    await accounts.startReauth(accountId, 'calendar_write');
    writeGranted.value = { ...writeGranted.value, [accountId]: true };
    toast.success(t('calendar.writeAccess.granted'));
    return true;
  } catch (err) {
    toast.error(t('calendar.writeAccess.failed', { error: backendErrorLabel(err) }));
    return false;
  }
}

/** A delete that finds Google write access missing offers the consent, then retries once. */
async function deleteWithGrant(item: CalendarItem, scope: RecurrenceScope | undefined) {
  const resumeOpener = holdOpener();
  try {
    await invites.deleteEvent(item.id, scope);
  } catch (err) {
    const accountId = invites.events.find((event) => event.id === item.id)?.account_id;
    if (backendErrorKey(err) !== WRITE_ACCESS_MISSING || !accountId) throw err;
    resumeOpener();
    const confirmed = await ask({
      title: t('calendar.writeAccess.confirmTitle'),
      body: t('calendar.writeAccess.confirmBody'),
      confirmLabel: t('calendar.writeAccess.grant'),
    });
    if (!confirmed || !await grantWriteAccess(accountId)) throw err;
    await invites.deleteEvent(item.id, scope);
  }
  // A series delete removes more rows than the one asked for.
  if (scope && scope !== 'this') await invites.load();
}

const writeAccessMissing = computed(() => {
  const accountId = editorAccountId.value;
  return Boolean(editorDraft.value) && Boolean(accountId) && isGoogleCalendarAccount(accountId)
    && writeGranted.value[accountId!] === false;
});

const quickWriteAccessMissing = computed(() => {
  const accountId = newEventAccountId.value;
  return Boolean(quick.value) && Boolean(accountId) && isGoogleCalendarAccount(accountId)
    && writeGranted.value[accountId!] === false;
});

async function grantFromQuick() {
  const accountId = newEventAccountId.value;
  if (accountId) await grantWriteAccess(accountId);
}

async function grantFromEditor() {
  const accountId = editorAccountId.value;
  if (accountId) await grantWriteAccess(accountId);
}

// A reminder opened from its notification: show that event's day and card.
watch(() => calendarUi.focusEventId, (id) => {
  if (id) void showFocusedEvent(id);
}, { immediate: true });

watch(() => invites.events, () => {
  if (calendarUi.focusEventId) void showFocusedEvent(calendarUi.focusEventId);
});

async function showFocusedEvent(id: string) {
  // An imported invitation reminds too, and it is an item of its own kind.
  const found = focusedItem(allItems.value, id, calendarUi.focusStartsAt);
  if (!found) return;
  calendarUi.focusEvent(null);
  calendarUi.setAnchor(found.day);
  if (viewMode.value === 'month') setViewMode('day');
  await nextTick();
  const width = window.innerWidth;
  selected.value = { item: found.item, anchor: { left: width / 2 - 20, right: width / 2 + 20, top: 140, bottom: 160 } };
}

/**
 * The backend refreshed the account's Outlook or Google calendar before it refused the
 * write; show that version, so reopening the event retries against it.
 */
async function reloadAfterRemoteConflict(err: unknown) {
  const key = backendErrorKey(err);
  if (key !== 'backend.errors.outlookEventChangedRemotely' && key !== 'backend.errors.googleEventChangedRemotely') return;
  try {
    await invites.load();
  } catch {
    // The toast below still says what happened; the next poll reloads.
  }
}

/** The account a new event goes to: the active one, else the first. */
const newEventAccountId = computed(() =>
  accounts.emailAccounts.find((account) => account.id === accounts.activeAccountId)?.id ||
  accounts.emailAccounts[0]?.id);

/** Asked when a new event is started: the backend decides where it will go. */
const { limit: newEventReminderLimit, refresh: refreshReminderLimit } =
  useReminderLimit(newEventAccountId);

/**
 * New events of a connected Outlook or Google calendar keep their guests only
 * with invitations on: both mail everyone on an event's list.
 */

const guestsNeedInvites = computed(() => {
  const accountId = newEventAccountId.value;
  return Boolean(accountId) && invites.sources.some(
    (source) => (source.source === 'outlook' || source.source === 'google') && source.account_id === accountId);
});

/** The account the open editor's event belongs to, or goes to when new. */
const editorAccountId = computed(() => {
  const id = editorDraft.value?.id;
  return (id ? invites.events.find((event) => event.id === id)?.account_id : undefined)
    ?? newEventAccountId.value ?? null;
});

async function saveEvent(payload: EventEditorPayload): Promise<boolean> {
  if (saving.value) return false;
  const draft = editorDraft.value;
  // An edit belongs to the event's account — its calendar is where the change
  // goes; only a new event lands in the active account.
  const editedAccountId = payload.id
    ? invites.events.find((event) => event.id === payload.id)?.account_id
    : undefined;
  const accountId = editedAccountId || newEventAccountId.value;
  if (!accountId) {
    toast.error(t('calendar.toast.noAccount'));
    return false;
  }
  // One occurrence of a series asks which part the change reaches.
  let scope: RecurrenceScope = 'this';
  if (payload.id && draft?.occurrence) {
    const picked = await scopeQuestion.ask('edit', isSeriesMaster(payload.id));
    if (!picked) return false;
    scope = picked;
  }
  saving.value = true;
  try {
    const resumeOpener = holdOpener();
    const write = () => invites.createEvent({
      id: payload.id,
      expectedUpdatedAt: payload.expectedUpdatedAt,
      accountId,
      title: payload.title,
      description: payload.description,
      location: payload.location,
      startsAt: payload.startsAt,
      endsAt: payload.endsAt,
      allDay: payload.allDay,
      attendees: payload.attendees,
      sendInvites: payload.sendInvites,
      scope,
      reminders: payload.reminders,
      recurrence: payload.recurrence,
      timeZone: payload.timeZone,
    });
    try {
      await write();
    } catch (err) {
      // The draft stays; with consent the same write is sent once more.
      if (backendErrorKey(err) !== WRITE_ACCESS_MISSING) throw err;
      writeGranted.value = { ...writeGranted.value, [accountId]: false };
      resumeOpener();
      const confirmed = await ask({
        title: t('calendar.writeAccess.confirmTitle'),
        body: t('calendar.writeAccess.confirmBody'),
        confirmLabel: t('calendar.writeAccess.grant'),
      });
      if (!confirmed || !await grantWriteAccess(accountId)) throw err;
      await write();
    }
    // A series write moves rows beyond the returned one.
    if (payload.recurrence || (scope && scope !== 'this') || payload.id?.includes('#occ:')) await invites.load();
    if (editorDraft.value === draft) editorDraft.value = null;
    toast.success(t(payload.id ? 'calendar.toast.eventUpdated' : 'calendar.toast.eventCreated'));
    void seriesSplits.refresh();
    return true;
  } catch (err) {
    await reloadAfterRemoteConflict(err);
    void seriesSplits.refresh();
    if (await splitStored(err)) {
      if (editorDraft.value === draft) editorDraft.value = null;
      return true;
    }
    // The editor stays open; its banner offers the Google consent.
    if (backendErrorKey(err) === WRITE_ACCESS_MISSING) {
      writeGranted.value = { ...writeGranted.value, [accountId]: false };
    }
    toast.error(t('calendar.toast.saveFailed', { error: backendErrorLabel(err) }));
    return false;
  } finally {
    saving.value = false;
  }
}

async function importIcsFile(file: File) {
  try {
    const raw = await file.text();
    const invite = await invites.importIcs({ raw, sourceFilename: file.name });
    toast.success(t('calendar.toast.imported', { name: invite.summary || invite.uid }));
  } catch (err) {
    toast.error(t('calendar.toast.importFailed', { error: backendErrorLabel(err) }));
  }
}

function onFiles(event: Event) {
  const target = event.target as HTMLInputElement;
  for (const file of Array.from(target.files ?? [])) {
    void importIcsFile(file);
  }
  target.value = '';
}

function onKeydown(event: KeyboardEvent) {
  // Covers dialogs, the composer, text fields, chords and an armed `g` sequence.
  if (pageKeyBlocked(event)) return;
  if (selected.value || quick.value || editorDraft.value) return;
  const letters = settings.singleKeyShortcuts;
  if (event.key === 't' && letters) goToday();
  else if (event.key === 'ArrowLeft') navigate(-1);
  else if (event.key === 'ArrowRight') navigate(1);
  else if (event.key === '1' && letters) setViewMode('month');
  else if (event.key === '2' && letters) setViewMode('week');
  else if (event.key === '3' && letters) setViewMode('day');
  else return;
  event.preventDefault();
}
</script>

<template>
  <section class="calendar" :class="{ 'calendar--phone': ui.isMobile }">
    <header class="calendar__toolbar">
      <div class="calendar__heading">
        <h2 v-if="!ui.isMobile">{{ $t('calendar.title') }}</h2>
        <span class="calendar__range">{{ rangeLabel }}</span>
      </div>
      <!-- A phone has no room for a text toolbar: Import and New event become
           the two icons at the end of the title row, like a native app bar. -->
      <div v-if="ui.isMobile" class="calendar__phone-actions">
        <IconButton :title="$t('calendar.importIcs')" :aria-label="$t('calendar.importIcs')" @click="filePicker?.click()">
          <AppIcon :icon="Upload" />
        </IconButton>
        <IconButton tone="accent" :title="$t('calendar.newEvent')" :aria-label="$t('calendar.newEvent')" @click="newEvent">
          <AppIcon :icon="Plus" />
        </IconButton>
      </div>
      <div class="calendar__nav">
        <IconButton size="sm" :title="$t('calendar.nav.previous')" @click="navigate(-1)"><AppIcon :icon="ChevronLeft" /></IconButton>
        <AppButton variant="soft" size="sm" :title="$t('calendar.nav.today')" @click="goToday">{{ $t('common.today') }}</AppButton>
        <IconButton size="sm" :title="$t('calendar.nav.next')" @click="navigate(1)"><AppIcon :icon="ChevronRight" /></IconButton>
      </div>
      <div class="calendar__actions">
        <SegmentedControl
          :model-value="viewMode"
          :options="viewOptions"
          :aria-label="$t('calendar.view.label')"
          @update:model-value="setViewMode"
        />
        <AppButton v-if="!ui.isMobile" variant="ghost" size="sm" :title="$t('calendar.importIcsHint')" @click="filePicker?.click()">
          {{ $t('calendar.importIcs') }}
        </AppButton>
        <AppButton v-if="!ui.isMobile" variant="primary" size="sm" :title="$t('calendar.createHint')" @click="newEvent">{{ $t('calendar.newEvent') }}</AppButton>
        <input
          ref="filePicker"
          type="file"
          accept=".ics,text/calendar"
          multiple
          style="display: none"
          @change="onFiles"
        />
      </div>
    </header>

    <AppBanner
      v-if="invites.loaded && invites.loadError != null"
      tone="warning"
      :title="$t('calendar.refreshFailed')"
      :detail="loadErrorText"
    >
      <template #actions>
        <AppButton size="sm" variant="soft" :disabled="invites.loading" @click="invites.load()">
          {{ $t('common.retry') }}
        </AppButton>
      </template>
    </AppBanner>

    <SeriesSplitNotices
      :splits="splits"
      :dismissed-count="dismissedCount"
      :show-dismissed="showDismissed"
      @stop="seriesSplits.stop"
      @dismiss="seriesSplits.dismiss"
      @toggle-dismissed="seriesSplits.toggleDismissed"
    />

    <div v-if="invites.loaded && undatedInvites.length > 0" class="calendar__undated">
      <p>{{ $t('calendar.undated.heading') }}</p>
      <div v-for="invite in undatedInvites" :key="invite.id" class="calendar__undated-row">
        <span class="calendar__undated-title">{{ invite.summary || $t('calendar.event.untitled') }}</span>
        <span class="calendar__undated-actions">
          <AppButton variant="primary" size="sm" @click="respondUndated(invite.id, 'accepted')">
            {{ $t(isWholeInviteSeries(invite) ? 'mail.invite.acceptSeries' : 'calendar.rsvp.accept') }}
          </AppButton>
          <AppButton variant="soft" size="sm" @click="respondUndated(invite.id, 'tentative')">
            {{ $t(isWholeInviteSeries(invite) ? 'mail.invite.maybeSeries' : 'calendar.rsvp.maybe') }}
          </AppButton>
          <AppButton variant="danger" size="sm" @click="respondUndated(invite.id, 'declined')">
            {{ $t(isWholeInviteSeries(invite) ? 'mail.invite.declineSeries' : 'calendar.rsvp.decline') }}
          </AppButton>
        </span>
      </div>
    </div>

    <ErrorState
      v-if="!invites.loaded && invites.loadError != null"
      :title="$t('calendar.loadFailed')"
      :detail="loadErrorText"
      :busy="invites.loading"
      @retry="invites.load()"
    />
    <p v-else-if="!invites.loaded" role="status">{{ $t('common.loading') }}</p>
    <div v-else class="calendar__grid">
      <CalendarMonthGrid
        v-if="viewMode === 'month'"
        :anchor="anchor"
        :items="items"
        :compact="phoneMonth"
        @select="selectItem"
        @create-at="createAt"
        @open-day="openDay"
        @pick-day="pickDay"
      />
      <CalendarDayAgenda
        v-if="phoneMonth"
        class="calendar__agenda"
        :days="agendaDays"
        :items="items"
        @select="selectItem"
      />
      <CalendarWeekGrid
        v-if="viewMode !== 'month'"
        :days="gridDays"
        :items="items"
        @select="selectItem"
        @create-at="createAt"
        @open-day="openDay"
      />
    </div>

    <CalendarPopover
      :anchor="selected?.anchor ?? null"
      :aria-label="$t('calendar.event.details')"
      @close="selected = null"
    >
      <EventDetailsPopover
        v-if="selected"
        :item="selected.item"
        @close="selected = null"
        @respond="respond"
        @edit="editItem"
        @remove="removeItem"
      />
    </CalendarPopover>
    <CalendarPopover
      :anchor="quick?.anchor ?? null"
      :width="300"
      :aria-label="$t('calendar.quick.create')"
      @close="quick = null"
    >
      <QuickCreatePopover
        v-if="quick"
        :key="quick.draft.start.getTime()"
        :draft="quick.draft"
        :saving="saving"
        :write-access-missing="quickWriteAccessMissing"
        @save="quickSave"
        @more="quickMore"
        @grant-write="grantFromQuick"
      />
    </CalendarPopover>
    <EventEditorDialog
      :draft="editorDraft"
      :saving="saving"
      :guests-need-invites="guestsNeedInvites"
      :new-event-reminder-limit="newEventReminderLimit"
      :account-id="editorAccountId"
      :write-access-missing="writeAccessMissing"
      @close="editorDraft = null"
      @save="saveEvent"
      @grant-write="grantFromEditor"
    />
    <RecurrenceScopeDialog />
  </section>
</template>

<style scoped>
.calendar {
  display: flex;
  flex-direction: column;
  gap: var(--space-md);
  height: 100%;
  min-height: 0;
  padding: var(--space-lg) var(--space-xl);
}

.calendar__toolbar {
  display: flex;
  align-items: center;
  gap: var(--space-lg);
  flex-wrap: wrap;
}

.calendar__heading {
  display: flex;
  align-items: baseline;
  gap: var(--space-md);
  min-width: 0;
}

.calendar__heading h2 {
  margin: 0;
  color: var(--text-primary);
  font-size: var(--font-size-lg);
  font-weight: var(--weight-bold);
  letter-spacing: -0.01em;
}

.calendar__range {
  color: var(--text-secondary);
  font-size: var(--font-size-md);
  font-weight: var(--weight-semibold);
  white-space: nowrap;
}

.calendar__nav {
  display: flex;
  align-items: center;
  gap: var(--space-xs);
}

.calendar__actions {
  display: flex;
  align-items: center;
  gap: var(--space-sm);
  margin-left: auto;
}

.calendar__undated {
  display: grid;
  gap: var(--space-sm);
  border: var(--border-muted);
  border-radius: var(--radius-md);
  background: var(--bg-surface);
  padding: var(--space-md) var(--space-lg);
}

.calendar__undated p {
  margin: 0;
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
  font-weight: var(--weight-semibold);
}

.calendar__undated-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-md);
}

.calendar__undated-title {
  min-width: 0;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
  color: var(--text-primary);
  font-size: var(--font-size-sm);
}

.calendar__undated-actions {
  display: flex;
  gap: var(--space-xs);
}

.calendar__grid {
  flex: 1;
  min-height: 0;
}

/* Phone: the title row carries the month and two icons; view switch and
   arrows share the row under it. Grid and agenda scroll together. */
.calendar--phone {
  gap: var(--space-sm);
  padding: var(--space-xs) var(--space-md) 0;
}

.calendar--phone .calendar__toolbar {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto;
  gap: var(--space-xs) var(--space-sm);
}

.calendar--phone .calendar__heading {
  align-items: center;
  gap: var(--space-xs);
}

.calendar--phone .calendar__range {
  overflow: hidden;
  color: var(--text-primary);
  font-size: var(--font-size-xl);
  font-weight: var(--weight-bold);
  text-overflow: ellipsis;
}

.calendar__phone-actions {
  display: flex;
  align-items: center;
  gap: var(--space-2xs);
}

.calendar--phone .calendar__actions {
  grid-row: 2;
  grid-column: 1;
  margin-left: 0;
}

.calendar--phone .calendar__nav {
  grid-row: 2;
  grid-column: 2;
}

.calendar--phone .calendar__grid {
  overflow-y: auto;
  padding-bottom: var(--space-lg);
}

.calendar__agenda {
  margin-top: var(--space-md);
}
</style>
