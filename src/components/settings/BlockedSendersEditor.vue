<script setup lang="ts">
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { onMounted, ref } from 'vue';
import { useI18n } from 'vue-i18n';
import {
  backendBlockSender,
  backendCommandsAvailable,
  backendListBlockedSenders,
  backendUnblockSender,
  type BackendBlockedSender,
} from '@/services/backend';
import AppButton from '@/components/ui/AppButton.vue';

const { t } = useI18n();
const items = ref<BackendBlockedSender[]>([]);
const newPattern = ref('');
const status = ref('');
const loading = ref(true);
const loadError = ref('');
const actionError = ref('');
const mutating = ref(false);

async function load() {
  loading.value = true;
  try {
    if (!backendCommandsAvailable()) {
      loadError.value = t('backend.errors.desktopUnavailable');
      return;
    }
    items.value = await backendListBlockedSenders();
    loadError.value = '';
  } catch (err) {
    loadError.value = backendErrorLabel(err);
  } finally {
    loading.value = false;
  }
}

onMounted(load);

async function add() {
  const pattern = newPattern.value.trim();
  if (!pattern) return;
  await mutate(async () => {
    await backendBlockSender({ pattern });
    newPattern.value = '';
    status.value = t('settings.blocked.added');
  });
}

async function mutate(action: () => Promise<void>) {
  if (mutating.value || loading.value || loadError.value) return;
  mutating.value = true;
  status.value = '';
  actionError.value = '';
  try {
    await action();
    await load();
  } catch (err) {
    actionError.value = backendErrorLabel(err);
  } finally {
    mutating.value = false;
  }
}
</script>

<template>
  <section>
    <h3 class="settings-page-title">{{ $t('settings.sections.blocked.label') }}</h3>
    <p class="hint">{{ $t('settings.blocked.purpose') }}</p>

    <p v-if="loading" class="hint" role="status">{{ $t('common.loading') }}</p>
    <div v-else-if="loadError">
      <p class="state state--error" role="alert">{{ $t('settings.blocked.loadFailed', { error: loadError }) }}</p>
      <AppButton size="sm" @click="load">{{ $t('common.retry') }}</AppButton>
    </div>
    <div v-else class="setting-group list">
      <form class="setting-row add-row" @submit.prevent="add">
        <input v-model="newPattern" :disabled="mutating" :placeholder="$t('settings.blocked.placeholder')" :aria-label="$t('settings.blocked.placeholder')" />
        <AppButton type="submit" variant="secondary" size="sm" :disabled="mutating || !newPattern.trim()">{{ $t('settings.blocked.add') }}</AppButton>
      </form>
      <div v-for="item in items" :key="item.id" class="setting-row">
        <div class="setting-info">
          <span class="setting-label">{{ item.pattern }}</span>
          <span class="setting-hint">{{ item.pattern_type }}</span>
        </div>
        <AppButton variant="ghost" size="sm" :disabled="mutating" @click="mutate(() => backendUnblockSender(item.id))">
          {{ $t('settings.blocked.unblock') }}
        </AppButton>
      </div>
      <div v-if="items.length === 0" class="setting-row setting-row--single">
        <span class="setting-hint">{{ $t('settings.blocked.empty') }}</span>
      </div>
    </div>

    <p v-if="actionError" class="state state--error" role="alert">{{ actionError }}</p>
    <p v-if="status" class="status">{{ status }}</p>
  </section>
</template>

<style scoped>
.setting-row.add-row { grid-template-columns: minmax(0, 1fr) auto; }
.add-row input { width: 100%; max-width: none; }
.state--error { color: var(--accent-red); }
</style>

<style scoped src="./settingsForms.css"></style>

<style scoped src="./settingsRows.css"></style>
