<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import { useI18n } from 'vue-i18n';
import {
  backendCommandsAvailable,
  backendGetNotificationOverrides,
  backendSetNotificationOverride,
  type BackendNotificationOverride,
} from '@/services/backend';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { useAccountsStore } from '@/stores/accounts';
import SegmentedControl from '@/components/ui/SegmentedControl.vue';

/** Per-account overrides of the global defaults. `off` is the account's own
 *  mute (`enabled: false`); `default` stores nothing and inherits. */
defineProps<{ disabled?: boolean }>();

const { t } = useI18n();
const accounts = useAccountsStore();
const overrides = ref(new Map<string, BackendNotificationOverride>());
const error = ref('');

onMounted(async () => {
  if (!backendCommandsAvailable()) return;
  try {
    const rows = await backendGetNotificationOverrides();
    overrides.value = new Map(rows.map((row) => [row.subject_id, row]));
  } catch (err) {
    error.value = backendErrorLabel(err);
  }
});

const scopeOptions = computed(() => [
  { value: 'default', label: t('settings.notifications.accountDefault') },
  { value: 'all', label: t('settings.notifications.scopeAllShort') },
  { value: 'inbox', label: t('settings.notifications.scopeInboxShort') },
  { value: 'vip', label: t('settings.notifications.scopeVipShort') },
  { value: 'off', label: t('common.none') },
]);
const soundOptions = computed(() => [
  { value: 'default', label: t('settings.notifications.accountDefault') },
  { value: 'on', label: t('settings.notifications.accountOn') },
  { value: 'off', label: t('settings.notifications.accountOff') },
]);

function scopeValue(id: string): string {
  const row = overrides.value.get(id);
  if (!row) return 'default';
  if (row.enabled === false || row.scope === 'off') return 'off';
  return row.scope ?? 'default';
}

function soundValue(id: string): string {
  const sound = overrides.value.get(id)?.sound;
  return sound == null ? 'default' : sound ? 'on' : 'off';
}

async function store(next: BackendNotificationOverride) {
  error.value = '';
  try {
    await backendSetNotificationOverride(next);
    const copy = new Map(overrides.value);
    if (next.enabled === null && next.scope === null && next.sound === null) copy.delete(next.subject_id);
    else copy.set(next.subject_id, next);
    overrides.value = copy;
  } catch (err) {
    error.value = backendErrorLabel(err);
  }
}

function current(id: string): BackendNotificationOverride {
  return overrides.value.get(id) ?? { subject_id: id, enabled: null, scope: null, sound: null };
}

function setScope(id: string, value: string) {
  void store({
    ...current(id),
    enabled: value === 'off' ? false : null,
    scope: value === 'default' || value === 'off' ? null : value,
  });
}

function setSound(id: string, value: string) {
  void store({ ...current(id), sound: value === 'default' ? null : value === 'on' });
}
</script>

<template>
  <div v-if="accounts.emailAccounts.length" class="accounts-block">
    <header>
      <h4>{{ $t('settings.notifications.accountsTitle') }}</h4>
      <p class="hint">{{ $t('settings.notifications.accountsHint') }}</p>
    </header>
    <div class="setting-group" data-testid="notification-accounts">
      <template v-for="account in accounts.emailAccounts" :key="account.id">
        <div class="setting-row">
          <div class="setting-info">
            <strong>{{ account.displayName }}</strong>
            <span>{{ account.email }}</span>
          </div>
          <SegmentedControl
            :model-value="scopeValue(account.id)"
            :options="scopeOptions.map((option) => ({ ...option, disabled }))"
            :aria-label="$t('settings.notifications.accountScopeLabel', { account: account.displayName })"
            @update:model-value="setScope(account.id, $event)"
          />
        </div>
        <div class="setting-row">
          <div class="setting-info">
            <span class="setting-label">{{ $t('settings.notifications.accountSoundTitle') }}</span>
          </div>
          <SegmentedControl
            :model-value="soundValue(account.id)"
            :options="soundOptions.map((option) => ({ ...option, disabled }))"
            :aria-label="$t('settings.notifications.accountSoundLabel', { account: account.displayName })"
            @update:model-value="setSound(account.id, $event)"
          />
        </div>
      </template>
    </div>
    <p v-if="error" class="status error" role="alert">{{ error }}</p>
  </div>
</template>

<style scoped>
.accounts-block { display: grid; gap: var(--space-md); }
.status { margin: 0; font-size: var(--font-size-sm); }
.status.error { color: var(--accent-red); }
</style>

<style scoped src="./settingsForms.css"></style>

<style scoped src="./settingsRows.css"></style>
