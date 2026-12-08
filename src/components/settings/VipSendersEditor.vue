<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import { useI18n } from 'vue-i18n';
import {
  backendCommandsAvailable,
  backendListVipSenders,
  backendSetVipSender,
} from '@/services/backend';
import { normalizeVipAddress } from '@/utils/vipAddress';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import AppButton from '@/components/ui/AppButton.vue';

const { t } = useI18n();
const senders = ref<string[]>([]);
const draft = ref('');
const error = ref('');

const valid = computed(() => /^[^\s@]+@[^\s@]+$/.test(draft.value.trim()));

async function load() {
  if (!backendCommandsAvailable()) return;
  try {
    senders.value = await backendListVipSenders();
  } catch (err) {
    error.value = backendErrorLabel(err);
  }
}

onMounted(load);

async function add() {
  if (!valid.value) {
    error.value = t('settings.notifications.vipInvalid');
    return;
  }
  error.value = '';
  try {
    await backendSetVipSender(normalizeVipAddress(draft.value), true);
    draft.value = '';
    await load();
  } catch (err) {
    error.value = backendErrorLabel(err);
  }
}

async function remove(email: string) {
  try {
    await backendSetVipSender(email, false);
    await load();
  } catch (err) {
    error.value = backendErrorLabel(err);
  }
}
</script>

<template>
  <section class="vip-block">
    <header>
      <h4>{{ $t('settings.notifications.vipTitle') }}</h4>
      <p class="hint">{{ $t('settings.notifications.vipHint') }}</p>
    </header>
    <div class="setting-group" data-testid="vip-senders">
      <form class="setting-row add-row" @submit.prevent="add">
        <input
          v-model="draft"
          type="email"
          :placeholder="$t('settings.notifications.vipPlaceholder')"
          :aria-label="$t('settings.notifications.vipPlaceholder')"
        />
        <AppButton type="submit" variant="secondary" size="sm" :disabled="!draft.trim()">
          {{ $t('settings.notifications.vipAdd') }}
        </AppButton>
      </form>
      <div v-for="email in senders" :key="email" class="setting-row">
        <span class="setting-label">{{ email }}</span>
        <AppButton variant="ghost" size="sm" @click="remove(email)">
          {{ $t('settings.notifications.vipRemove') }}
        </AppButton>
      </div>
      <div v-if="senders.length === 0" class="setting-row setting-row--single">
        <span class="setting-hint">{{ $t('settings.notifications.vipEmpty') }}</span>
      </div>
    </div>
    <p v-if="error" class="status error" role="alert">{{ error }}</p>
  </section>
</template>

<style scoped>
.vip-block { display: grid; gap: var(--space-md); }
.setting-row.add-row { grid-template-columns: minmax(0, 1fr) auto; }
.add-row input { width: 100%; max-width: none; }
.status { margin: 0; font-size: var(--font-size-sm); }
.status.error { color: var(--accent-red); }
</style>

<style scoped src="./settingsForms.css"></style>

<style scoped src="./settingsRows.css"></style>
