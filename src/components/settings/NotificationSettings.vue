<script lang="ts">
// Settings sections are separate component instances. Finish writes from the
// previous section before reading preferences in the next one.
let writeQueue = Promise.resolve();
</script>

<script setup lang="ts">
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import { useI18n } from 'vue-i18n';
import {
  backendGetNotificationPreferences,
  backendSetBackgroundSync,
  backendCommandsAvailable,
  backendSetNotificationPreferences,
  type BackendNotificationPreferences,
} from '@/services/backend';
import { ensureNotificationPermission } from '@/composables/useNotifications';
import AppButton from '@/components/ui/AppButton.vue';
import SegmentedControl from '@/components/ui/SegmentedControl.vue';
import ToggleSwitch from '@/components/ui/ToggleSwitch.vue';
import NotificationAccountSettings from './NotificationAccountSettings.vue';
import VipSendersEditor from './VipSendersEditor.vue';
import { useSettingsStore } from '@/stores/settings';
import { useUiStore } from '@/stores/ui';

const props = withDefaults(defineProps<{ section?: 'notifications' | 'sending' | 'data' }>(), {
  section: 'notifications',
});
const { t } = useI18n();
const appSettings = useSettingsStore();
const ui = useUiStore();

const prefs = ref<BackendNotificationPreferences | null>(null);
const loading = ref(true);
const loadError = ref('');
const saveError = ref('');
const permissionDenied = ref(false);

/**
 * Turning the switch on is the moment to ask the system.
 *
 * Android 13 and newer refuse to post anything until the user has been asked,
 * and refuse silently — the preference read "an" while nothing ever arrived.
 * Asking here rather than at startup also puts the prompt where the user can
 * see what it is for. A denial has to hold the switch back, which is what
 * ToggleSwitch's `before-change` is for.
 */
async function confirmEnabled(next: boolean): Promise<boolean> {
  if (!prefs.value) return false;
  if (!next) {
    permissionDenied.value = false;
    return true;
  }
  const granted = await ensureNotificationPermission();
  permissionDenied.value = !granted;
  return granted;
}

type Changes = Partial<BackendNotificationPreferences>;
let pendingChanges: Changes = {};
let failedChanges: Changes = {};
let saveTimer: ReturnType<typeof setTimeout> | undefined;

function edit<K extends keyof BackendNotificationPreferences>(key: K, value: BackendNotificationPreferences[K]) {
  if (!prefs.value || prefs.value[key] === value) return;
  prefs.value[key] = value;
  pendingChanges[key] = value;
  clearTimeout(saveTimer);
  // The main switch takes the background connection with it immediately.
  if (key === 'enabled') flushChanges();
  else saveTimer = setTimeout(flushChanges, 400);
}

function flushChanges() {
  clearTimeout(saveTimer);
  saveTimer = undefined;
  const changes = pendingChanges;
  pendingChanges = {};
  writeQueue = writeQueue.then(async () => {
    const patch = { ...failedChanges, ...changes };
    if (Object.keys(patch).length === 0) return;
    try {
      await backendSetNotificationPreferences(patch);
      // Only a change to the master toggle takes the background connection with it.
      if (patch.enabled !== undefined) await backendSetBackgroundSync(patch.enabled);
      failedChanges = {};
      saveError.value = '';
    } catch (err) {
      failedChanges = patch;
      saveError.value = backendErrorLabel(err);
    }
  });
}

onBeforeUnmount(() => {
  if (saveTimer !== undefined) flushChanges();
});

const UNDO_PRESETS = [0, 5, 10, 30];
const undoOptions = computed(() => {
  const current = prefs.value?.undo_send_seconds;
  if (current === undefined) return [];
  const values = UNDO_PRESETS.includes(current) ? UNDO_PRESETS : [...UNDO_PRESETS, current].sort((a, b) => a - b);
  return values.map((value) => ({
    value: String(value),
    label: value === 0 ? t('settings.notifications.undoOff') : t('settings.notifications.secondsShort', { n: value }),
  }));
});
/** Day counts as choices, not a number field with spinner arrows; a value
 * set before (or elsewhere) stays selectable. 0 means "no limit". */
const BODY_PRESETS = [0, 30, 90, 365];
const TRASH_PRESETS = [0, 7, 30, 90];
function dayOptions(current: number, presets: number[], zeroKey: string) {
  const values = presets.includes(current) ? presets : [...presets, current].sort((a, b) => a - b);
  return values.map((value) => ({
    value: String(value),
    label: value === 0 ? t(zeroKey) : t('settings.notifications.daysShort', { n: value }),
  }));
}

const scopeOptions = computed(() => [
  { value: 'all', label: t('settings.notifications.scopeAllShort') },
  { value: 'inbox', label: t('settings.notifications.scopeInboxShort') },
  { value: 'vip', label: t('settings.notifications.scopeVipShort') },
  { value: 'off', label: t('common.none') },
].map((option) => ({ ...option, disabled: !prefs.value?.enabled })));

const heading = computed(() => ({
  notifications: [t('settings.notifications.title'), t('settings.notifications.description')],
  sending: [
    t('settings.sections.composing.label'),
    t('settings.notifications.sendingDescription'),
  ],
  data: [t('settings.notifications.dataTitle'), t('settings.notifications.dataDescription')],
}[props.section]));

async function load() {
  loading.value = true;
  try {
    if (!backendCommandsAvailable()) {
      loadError.value = t('backend.errors.desktopUnavailable');
      return;
    }
    await writeQueue;
    prefs.value = await backendGetNotificationPreferences();
    loadError.value = '';
  } catch (err) {
    loadError.value = backendErrorLabel(err);
  } finally {
    loading.value = false;
  }
}

onMounted(load);
</script>

<template>
  <section class="settings-section">
    <header>
      <h3 class="settings-page-title">{{ heading[0] }}</h3>
      <p>{{ heading[1] }}</p>
    </header>

    <p v-if="loading" class="status" role="status">{{ $t('common.loading') }}</p>
    <div v-else-if="loadError">
      <p class="status error" role="alert">{{ $t('settings.notifications.loadFailed', { error: loadError }) }}</p>
      <AppButton size="sm" @click="load">{{ $t('common.retry') }}</AppButton>
    </div>

    <template v-if="props.section === 'notifications' && prefs">
      <div class="setting-group">
        <div class="setting-row">
          <div class="setting-info">
            <strong>{{ $t('settings.notifications.enabledLabel') }}</strong>
            <span>{{ $t('settings.notifications.enabledHint') }}</span>
          </div>
          <ToggleSwitch
            :model-value="prefs.enabled"
            :label="$t('settings.notifications.enabledLabel')"
            :before-change="confirmEnabled"
            @update:model-value="edit('enabled', $event)"
          />
        </div>
        <!-- Without this the switch simply refused to move and the user had no
             way to know the system had said no, or where to change it. -->
        <p v-if="permissionDenied" class="permission-note">
          {{ $t('settings.notifications.permissionDenied') }}
        </p>
        <div class="setting-row">
          <div class="setting-info">
            <strong>{{ $t('settings.notifications.scopeLabel') }}</strong>
            <span>{{ $t('settings.notifications.scopeHint') }}</span>
          </div>
          <SegmentedControl
            :model-value="prefs.scope"
            :options="scopeOptions"
            :aria-label="$t('settings.notifications.scopeLabel')"
            @update:model-value="edit('scope', $event)"
          />
        </div>
        <div class="setting-row">
          <div class="setting-info">
            <strong>{{ $t('settings.notifications.soundLabel') }}</strong>
            <span>{{ $t('settings.notifications.soundHint') }}</span>
          </div>
          <ToggleSwitch
            :model-value="prefs.sound"
            :disabled="!prefs.enabled"
            :label="$t('settings.notifications.soundLabel')"
            @update:model-value="edit('sound', $event)"
          />
        </div>
      </div>
      <section class="otp-block">
        <header>
          <h4>{{ $t('settings.notifications.otpTitle') }}</h4>
        </header>
        <div class="setting-group" data-testid="otp-settings">
          <div v-if="!ui.isMobile" class="setting-row">
            <div class="setting-info">
              <strong>{{ $t('settings.notifications.otpAutoCopyLabel') }}</strong>
              <span>{{ $t('settings.notifications.otpAutoCopyHint') }}</span>
            </div>
            <ToggleSwitch
              :model-value="prefs.otp_auto_copy"
              :disabled="!prefs.enabled"
              :label="$t('settings.notifications.otpAutoCopyLabel')"
              @update:model-value="edit('otp_auto_copy', $event)"
            />
          </div>
          <div class="setting-row">
            <div class="setting-info">
              <strong>{{ $t('settings.notifications.otpArchiveOnCopyLabel') }}</strong>
              <span>{{ $t('settings.notifications.otpArchiveOnCopyHint') }}</span>
            </div>
            <ToggleSwitch
              :model-value="prefs.otp_archive_on_copy"
              :label="$t('settings.notifications.otpArchiveOnCopyLabel')"
              @update:model-value="edit('otp_archive_on_copy', $event)"
            />
          </div>
        </div>
      </section>
      <NotificationAccountSettings :disabled="!prefs.enabled || prefs.scope === 'off'" />
      <VipSendersEditor />
    </template>

    <div v-else-if="props.section === 'sending'" class="setting-group">
      <!-- Writing in plain text is a composing choice; it sat under General. -->
      <div class="setting-row">
        <div class="setting-info">
          <strong>{{ $t('settings.theme.plainTextCompose') }}</strong>
          <span>{{ $t('settings.theme.plainTextComposeHint') }}</span>
        </div>
        <ToggleSwitch v-model="appSettings.composePlainText" :label="$t('settings.theme.plainTextCompose')" />
      </div>
      <div v-if="prefs" class="setting-row">
        <div class="setting-info">
          <strong>{{ $t('settings.notifications.undoLabel') }}</strong>
          <span>{{ $t('settings.notifications.undoHint') }}</span>
        </div>
        <SegmentedControl
          :model-value="String(prefs.undo_send_seconds)"
          :options="undoOptions"
          :aria-label="$t('settings.notifications.undoLabel')"
          @update:model-value="edit('undo_send_seconds', Number($event))"
        />
      </div>
      <div v-if="prefs" class="setting-row">
        <div class="setting-info">
          <strong>{{ $t('settings.notifications.receiptsLabel') }}</strong>
          <span>{{ $t('settings.notifications.receiptsHint') }}</span>
        </div>
        <ToggleSwitch
          :model-value="prefs.send_read_receipts"
          :label="$t('settings.notifications.receiptsLabel')"
          @update:model-value="edit('send_read_receipts', $event)"
        />
      </div>
    </div>

    <div v-else-if="props.section === 'data' && prefs" class="setting-group">
      <div class="setting-row">
        <div class="setting-info">
          <strong>{{ $t('settings.notifications.bodyWindowLabel') }}</strong>
          <span>{{ $t('settings.notifications.bodyWindowHint') }}</span>
        </div>
        <SegmentedControl
          :model-value="String(prefs.body_window_days)"
          :options="dayOptions(prefs.body_window_days, BODY_PRESETS, 'settings.notifications.keepAll')"
          :aria-label="$t('settings.notifications.bodyWindowLabel')"
          @update:model-value="edit('body_window_days', Number($event))"
        />
      </div>
      <div class="setting-row">
        <div class="setting-info">
          <strong>{{ $t('settings.notifications.trashLabel') }}</strong>
          <span>{{ $t('settings.notifications.trashHint') }}</span>
        </div>
        <SegmentedControl
          :model-value="String(prefs.trash_auto_delete_days)"
          :options="dayOptions(prefs.trash_auto_delete_days, TRASH_PRESETS, 'settings.notifications.never')"
          :aria-label="$t('settings.notifications.trashLabel')"
          @update:model-value="edit('trash_auto_delete_days', Number($event))"
        />
      </div>
    </div>

    <div v-if="saveError">
      <p class="status error" role="alert">{{ saveError }}</p>
      <AppButton size="sm" @click="flushChanges">{{ $t('common.retry') }}</AppButton>
    </div>
  </section>
</template>

<style scoped>
.settings-section { display:grid; gap:20px; }
.otp-block { display: grid; gap: var(--space-md); }
.otp-block h4 { margin: 0; font-size: var(--font-size-md); font-weight: var(--weight-strong); color: var(--text-primary); }
.status { margin:0; font-size: var(--font-size-sm); }
.status.error { color:var(--accent-red); }

.permission-note {
  margin: 0 0 8px;
  padding: 10px 12px;
  border: 1px solid color-mix(in srgb, var(--accent-amber) 30%, var(--border-color));
  border-radius: var(--radius-sm);
  background: color-mix(in srgb, var(--accent-amber) 10%, var(--bg-raised));
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
  line-height: 1.5;
}
</style>

<style scoped src="./settingsRows.css"></style>
