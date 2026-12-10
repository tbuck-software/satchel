<script setup lang="ts">
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import AppIcon from '@/components/ui/AppIcon.vue';
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import { Check } from 'lucide';
import { useI18n } from 'vue-i18n';
import AppButton from '@/components/ui/AppButton.vue';
import NavItem from '@/components/ui/NavItem.vue';
import AppBanner from '@/components/ui/AppBanner.vue';
import { ensureNotificationPermission } from '@/composables/useNotifications';
import {
  backendOpenExactAlarmSettings,
  backendOpenNotificationSettings,
  backendReminderStatus,
  type NotificationPermission,
} from '@/services/backend/reminders';
import GoogleConnections from '@/components/settings/GoogleConnections.vue';
import AvailabilitySettings from '@/components/settings/AvailabilitySettings.vue';
import { useCalendarUiStore } from '@/stores/calendarUi';
import { useInvitesStore } from '@/stores/invites';
import { useCalendarDefaultsStore } from '@/stores/calendarDefaults';
import { REMINDER_PRESETS } from '@/utils/reminders';
import { reminderLabel } from '@/utils/reminderLabel';
import {
  calendarSourceKey,
  collectSources,
  itemFromEvent,
  itemFromInvite,
  type CalendarItem,
} from '@/utils/calendarGrid';

const emit = defineEmits<{ manageAccounts: [] }>();
const calendarDefaults = useCalendarDefaultsStore();
const { t } = useI18n();
const invites = useInvitesStore();
const calendarUi = useCalendarUiStore();
const syncing = ref(false);
const syncMessage = ref('');

function localizedBackendError(error: unknown): string {
  return backendErrorLabel(error);
}

const sources = computed(() => {
  const items: CalendarItem[] = [
    ...invites.events.map(itemFromEvent),
    ...invites.items.map(itemFromInvite).filter((item): item is CalendarItem => item !== null),
  ];
  // Declared names: Outlook calendar ids are opaque, Google's often too.
  const definitions = invites.sources.map((source) => ({
    key: calendarSourceKey(source.source, source.remote_id),
    label: source.name,
  }));
  return collectSources(items, definitions);
});

onMounted(() => void invites.load());

const permission = ref<NotificationPermission>('unknown');
const permissionError = ref('');
const exactAlarms = ref(true);
const exactAlarmError = ref('');

async function readPermission() {
  try {
    const status = await backendReminderStatus();
    permission.value = status.state;
    exactAlarms.value = status.exactAlarms;
  } catch {
    permission.value = 'unknown';
    exactAlarms.value = true;
  }
}

async function allowExactAlarms() {
  exactAlarmError.value = '';
  try {
    await backendOpenExactAlarmSettings();
  } catch (error) {
    exactAlarmError.value = localizedBackendError(error);
  }
  await readPermission();
}

async function fixPermission() {
  permissionError.value = '';
  try {
    if (permission.value === 'prompt') await ensureNotificationPermission();
    else await backendOpenNotificationSettings();
  } catch (error) {
    permissionError.value = localizedBackendError(error);
  }
  await readPermission();
}

// The user comes back from the system settings through a focus or visibility change.
onMounted(() => {
  void readPermission();
  window.addEventListener('focus', readPermission);
  document.addEventListener('visibilitychange', readPermission);
});
onBeforeUnmount(() => {
  window.removeEventListener('focus', readPermission);
  document.removeEventListener('visibilitychange', readPermission);
});

const reminderOptions = computed(() => [
  { value: 'none', label: t('calendar.reminders.none') },
  ...REMINDER_PRESETS.map((minutes) => ({ value: String(minutes), label: reminderLabel(minutes) })),
]);
// A stored custom value outside the presets keeps showing as itself.
const reminderValue = computed(() => calendarDefaults.defaultReminder === null ? 'none' : String(calendarDefaults.defaultReminder));

function setDefaultReminder(event: Event) {
  const value = (event.target as HTMLSelectElement).value;
  calendarDefaults.defaultReminder = value === 'none' ? null : Number(value);
}

async function syncNow() {
  if (syncing.value) return;
  syncing.value = true;
  syncMessage.value = '';
  try {
    const errors = await invites.syncRemote();
    syncMessage.value = errors.length
      ? t('settings.calendar.syncPartial', { error: localizedBackendError(errors[0]) })
      : t('settings.calendar.syncUpToDate');
  } catch (error) {
    syncMessage.value = t('settings.calendar.syncFailed', {
      error: localizedBackendError(error),
    });
  } finally {
    syncing.value = false;
  }
}
</script>

<template>
  <section class="calendar-settings">
    <header>
      <h3 class="settings-page-title">{{ $t('settings.sections.calendar.label') }}</h3>
      <p>{{ $t('settings.calendar.description') }}</p>
    </header>

    <GoogleConnections purpose="calendar" @connected="syncNow" />
    <GoogleConnections purpose="calendar_write" />
    <GoogleConnections provider="outlook" purpose="calendar" @connected="syncNow" />

    <AppBanner
      v-if="permission === 'denied' || permission === 'prompt'"
      tone="warning"
      variant="card"
      data-testid="notifications-off"
      :title="$t('settings.calendar.notificationsOff')"
      :detail="permissionError || $t('settings.calendar.notificationsOffHint')"
    >
      <template #actions>
        <AppButton variant="soft" size="sm" @click="fixPermission">
          {{ permission === 'prompt' ? $t('settings.calendar.allowNotifications') : $t('settings.calendar.openNotificationSettings') }}
        </AppButton>
      </template>
    </AppBanner>

    <!-- Only where reminders are posted at all; a refusal above comes first. -->
    <AppBanner
      v-if="permission === 'granted' && !exactAlarms"
      tone="warning"
      variant="card"
      data-testid="exact-alarms-off"
      :title="$t('settings.calendar.remindersLate')"
      :detail="exactAlarmError || $t('settings.calendar.remindersLateHint')"
    >
      <template #actions>
        <AppButton variant="soft" size="sm" @click="allowExactAlarms">
          {{ $t('settings.calendar.allowExactAlarms') }}
        </AppButton>
      </template>
    </AppBanner>

    <label class="default-reminder">
      <span class="default-reminder__text">
        <strong>{{ $t('settings.calendar.defaultReminder') }}</strong>
        <small>{{ $t('settings.calendar.defaultReminderHint') }}</small>
      </span>
      <select
        :value="reminderValue"
        :aria-label="$t('settings.calendar.defaultReminder')"
        data-testid="default-reminder"
        @change="setDefaultReminder"
      >
        <option v-for="option in reminderOptions" :key="option.value" :value="option.value">{{ option.label }}</option>
      </select>
    </label>

    <div class="source-panel">
      <div class="source-panel__heading">
        <span>{{ $t('settings.calendar.visibleCalendars') }}</span>
        <small>
          {{ $t('settings.calendar.sourceCount', { count: sources.length }, sources.length) }}
        </small>
      </div>
      <div v-if="sources.length" class="source-list">
        <NavItem
          v-for="source in sources"
          :key="source.key"
          class="source-row"
          :class="{ 'source-row--hidden': calendarUi.isSourceHidden(source.key) }"
          :label="source.label"
          :pressed="!calendarUi.isSourceHidden(source.key)"
          @click="calendarUi.toggleSource(source.key)"
        >
          <template #leading>
            <span class="source-dot" :style="{ backgroundColor: source.color }" aria-hidden="true">
              <AppIcon v-if="!calendarUi.isSourceHidden(source.key)" size="sm" :icon="Check" />
            </span>
          </template>
          <template #trailing>
            <span class="source-count">
              {{ $t('settings.calendar.eventCount', { count: source.count }, source.count) }}
            </span>
          </template>
        </NavItem>
      </div>
      <p v-else class="source-empty">{{ $t('settings.calendar.noSources') }}</p>
      <!-- The actions belong to the calendars above, as the card's footer. -->
      <div class="calendar-actions">
        <AppButton variant="secondary" size="sm" :disabled="syncing" @click="syncNow">
          {{ syncing ? $t('settings.calendar.syncing') : $t('settings.calendar.syncNow') }}
        </AppButton>
        <AppButton variant="ghost" size="sm" @click="emit('manageAccounts')">
          {{ $t('settings.calendar.manageAccounts') }}
        </AppButton>
      </div>
    </div>

    <p v-if="syncMessage" class="sync-message" role="status">{{ syncMessage }}</p>

    <!-- Invitations are not a calendar: one accepted counts until a calendar mirrors it. -->
    <AvailabilitySettings :sources="sources.filter((source) => source.key !== 'invites')" />
  </section>
</template>

<style scoped>
.calendar-settings {
  display: grid;
  gap: 20px;
}

header h3 {
  margin: 0;
  color: var(--text-primary);
  font-size: var(--font-size-2xl);
  font-weight: var(--weight-bold);
  letter-spacing: -0.02em;
}

header p {
  margin: 4px 0 0;
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
}

.default-reminder {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-md);
  padding: var(--space-md);
  border: var(--border-default);
  border-radius: var(--radius-md);
  background: var(--bg-surface);
}

.default-reminder__text {
  display: grid;
  gap: var(--space-2xs);
  min-width: 0;
}

.default-reminder__text strong {
  color: var(--text-primary);
  font-size: var(--font-size-sm);
}

.default-reminder__text small {
  color: var(--text-tertiary);
  font-size: var(--font-size-xs);
}

.default-reminder select {
  flex-shrink: 0;
  border: var(--border-default);
  border-radius: var(--radius-sm);
  padding: var(--space-sm) var(--space-md);
  background: var(--bg-raised);
  color: var(--text-primary);
  font: inherit;
  font-size: var(--font-size-sm);
}

.default-reminder select:focus-visible {
  outline: var(--border-focus);
  outline-offset: var(--focus-outline-offset);
}

.source-panel {
  overflow: hidden;
  border: var(--border-default);
  border-radius: var(--radius-md);
  background: var(--bg-surface);
}

.source-panel__heading {
  display: flex;
  align-items: center;
  justify-content: space-between;
  min-height: 42px;
  padding: 0 var(--space-md);
  border-bottom: var(--border-muted);
  color: var(--text-secondary);
  font-size: var(--font-size-xs);
  font-weight: var(--weight-strong);
}

.source-panel__heading small,
.source-count {
  color: var(--text-tertiary);
  font-size: var(--font-size-2xs);
  font-weight: var(--weight-medium);
}

.source-list {
  display: grid;
  padding: 6px;
}

.source-dot {
  display: grid;
  place-items: center;
  width: 16px;
  height: 16px;
  border-radius: var(--radius-xs);
  color: var(--text-on-accent);
}

.source-row--hidden .source-dot {
  opacity: 0.3;
}

/* The row is a NavItem; only the muted state is ours. */
.source-row--hidden :deep(.nav-item__label) {
  color: var(--text-tertiary);
}

.source-empty {
  margin: 0;
  padding: 24px;
  color: var(--text-tertiary);
  font-size: var(--font-size-sm);
  text-align: center;
}

.sync-message {
  margin: -8px 0 0;
  color: var(--text-secondary);
  font-size: var(--font-size-xs);
}

.calendar-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-sm);
  padding: var(--space-sm) var(--space-md);
  border-top: 1px solid var(--border-color-muted);
}
</style>
