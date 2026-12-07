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
  translateBackendError,
  type BackendSentCopyMode,
} from '@/services/backend';
import SegmentedControl from '@/components/ui/SegmentedControl.vue';

const props = defineProps<{ accountId: string }>();
const { t } = useI18n();

const mode = ref<BackendSentCopyMode>('auto');
const busy = ref(false);
const error = ref('');
const options = computed(() => [
  { value: 'auto', label: t('accountSentCopy.auto') },
  { value: 'append', label: t('accountSentCopy.append') },
  { value: 'skip', label: t('accountSentCopy.skip') },
]);

onMounted(async () => {
  try {
    mode.value = await backendGetAccountSentCopyMode(props.accountId);
  } catch (failure) {
    error.value = translateBackendError(failure) ?? '';
  }
});

async function choose(next: string) {
  if (busy.value) return;
  const previous = mode.value;
  busy.value = true;
  error.value = '';
  mode.value = next as BackendSentCopyMode;
  try {
    await backendSetAccountSentCopyMode(props.accountId, mode.value);
  } catch (failure) {
    mode.value = previous;
    error.value = translateBackendError(failure) ?? '';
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
    <p v-if="error" class="sent-copy-settings__error" role="alert">{{ error }}</p>
  </section>
</template>

<style scoped>
.sent-copy-settings { display: grid; gap: var(--space-sm); }
.sent-copy-settings__modes { justify-self: start; max-width: 100%; }
.sent-copy-settings__title { color: var(--text-primary); font-size: var(--font-size-sm); font-weight: var(--weight-semibold); }
.sent-copy-settings__help { margin: 0; color: var(--text-secondary); font-size: var(--font-size-xs); }
.sent-copy-settings__error { margin: 0; color: var(--accent-red-soft); font-size: var(--font-size-xs); }
</style>
