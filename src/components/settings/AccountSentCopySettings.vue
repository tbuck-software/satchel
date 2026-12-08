<script setup lang="ts">
/**
 * Who files the Sent copy of mail an IMAP account sends. Most servers need
 * Satchel to; Gmail and Microsoft 365 file it themselves, and Satchel then
 * leaves it alone.
 */
import { computed, onMounted, ref } from 'vue';
import { useI18n } from 'vue-i18n';
import {
  backendGetAccountSentCopyMode,
  backendSetAccountSentCopyMode,
  type BackendSentCopyMode,
} from '@/services/backend';
import { useConnectionStore } from '@/stores/connection';
import AppButton from '@/components/ui/AppButton.vue';
import SegmentedControl from '@/components/ui/SegmentedControl.vue';

const props = defineProps<{ accountId: string }>();
const { t } = useI18n();
const connection = useConnectionStore();

const mode = ref<BackendSentCopyMode>('auto');
const loaded = ref(false);
const loadFailed = ref(false);
const busy = ref(false);
// A read that returns after the user chose must not replace the choice.
let choiceMade = false;
const options = computed(() =>
  (['auto', 'append', 'skip'] as const).map(value => ({
    value,
    label: t(`accountSentCopy.${value}`),
    disabled: !loaded.value || busy.value,
  })),
);

async function load() {
  loadFailed.value = false;
  try {
    const current = await backendGetAccountSentCopyMode(props.accountId);
    if (!choiceMade) mode.value = current;
    loaded.value = true;
    connection.clearBackendError('accounts');
  } catch (failure) {
    loadFailed.value = true;
    connection.reportBackendError('accounts', failure);
  }
}

onMounted(load);

async function choose(next: string) {
  if (busy.value || !loaded.value) return;
  const previous = mode.value;
  busy.value = true;
  choiceMade = true;
  mode.value = next as BackendSentCopyMode;
  try {
    await backendSetAccountSentCopyMode(props.accountId, mode.value);
    connection.clearBackendError('accounts');
  } catch (failure) {
    mode.value = previous;
    connection.reportBackendError('accounts', failure);
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <section class="sent-copy-settings" :aria-label="t('accountSentCopy.title')">
    <span class="sent-copy-settings__title">{{ t('accountSentCopy.title') }}</span>
    <SegmentedControl
      class="sent-copy-settings__modes"
      :model-value="mode"
      :options="options"
      :aria-label="t('accountSentCopy.title')"
      @update:model-value="choose"
    />
    <p class="sent-copy-settings__help">{{ t('accountSentCopy.help') }}</p>
    <p v-if="loadFailed" class="sent-copy-settings__error" role="alert">
      {{ t('accountSentCopy.loadFailed') }}
      <AppButton size="sm" variant="link" @click="load">{{ t('accountSentCopy.retry') }}</AppButton>
    </p>
  </section>
</template>

<style scoped>
.sent-copy-settings { display: grid; gap: var(--space-sm); }
.sent-copy-settings__modes { justify-self: start; max-width: 100%; }
.sent-copy-settings__title { color: var(--text-primary); font-size: var(--font-size-sm); font-weight: var(--weight-semibold); }
.sent-copy-settings__help { margin: 0; color: var(--text-secondary); font-size: var(--font-size-xs); }
.sent-copy-settings__error { margin: 0; color: var(--accent-red-soft); font-size: var(--font-size-xs); }
</style>
