<script setup lang="ts">
import { onBeforeUnmount, ref } from 'vue';
import { useI18n } from 'vue-i18n';
import { useContactCardsStore, type ContactExportFormat } from '@/stores/contactCards';
import { useUiStore } from '@/stores/ui';
import { useToast } from '@/composables/useToast';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import ModalShell from '@/components/ui/ModalShell.vue';
import PaneHeader from '@/components/ui/PaneHeader.vue';
import AppButton from '@/components/ui/AppButton.vue';
import SectionHeading from '@/components/ui/SectionHeading.vue';

const emit = defineEmits<{ dismiss: [] }>();
const { t } = useI18n();
const cards = useContactCardsStore();
const ui = useUiStore();
const toast = useToast();

const importTo = ref('');
const format = ref<ContactExportFormat>('vcard3');
const busy = ref(false);
const result = ref('');

function dismiss() {
  if (!busy.value) emit('dismiss');
}
onBeforeUnmount(ui.registerOverlay({ isOpen: () => true, dismiss }));

async function importFile() {
  busy.value = true;
  result.value = '';
  try {
    const outcome = await cards.importFile(importTo.value || null, { filterName: t('contacts.transfer.vcardType') });
    if (outcome) result.value = t('contacts.transfer.imported', outcome);
  } catch (cause) {
    toast.error(t('contacts.transfer.importFailed', { error: backendErrorLabel(cause) }));
  } finally {
    busy.value = false;
  }
}

async function exportFile() {
  busy.value = true;
  result.value = '';
  try {
    const name = format.value === 'csv' ? t('contacts.transfer.csvType') : t('contacts.transfer.vcardType');
    const outcome = await cards.exportFile(format.value, name);
    if (outcome) result.value = t('contacts.transfer.exported', { count: outcome.count }, outcome.count);
  } catch (cause) {
    toast.error(t('contacts.transfer.exportFailed', { error: backendErrorLabel(cause) }));
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <ModalShell :label="t('contacts.transfer.title')" width="460px" height="auto" @dismiss="dismiss">
    <PaneHeader :title="t('contacts.transfer.title')" />
    <div class="transfer">
      <SectionHeading :label="t('contacts.transfer.import')" />
      <p>{{ t('contacts.transfer.importHint') }}</p>
      <label v-if="cards.destinations.length">
        {{ t('contacts.transfer.importTo') }}
        <select v-model="importTo" :disabled="busy">
          <option value="">{{ t('contacts.editor.localOnly') }}</option>
          <option v-for="item in cards.destinations" :key="item.account_id" :value="item.account_id">{{ item.email }}</option>
        </select>
      </label>
      <AppButton variant="secondary" :disabled="busy" @click="importFile">{{ t('contacts.transfer.import') }}</AppButton>

      <SectionHeading :label="t('contacts.transfer.export')" />
      <p>{{ t('contacts.transfer.exportHint') }}</p>
      <label>
        {{ t('contacts.transfer.format') }}
        <select v-model="format" :disabled="busy">
          <option value="vcard3">{{ t('contacts.transfer.vcard3') }}</option>
          <option value="vcard4">{{ t('contacts.transfer.vcard4') }}</option>
          <option value="csv">{{ t('contacts.transfer.csv') }}</option>
        </select>
      </label>
      <AppButton variant="secondary" :disabled="busy" @click="exportFile">{{ t('contacts.transfer.export') }}</AppButton>

      <p v-if="result" role="status" class="result">{{ result }}</p>
      <div class="actions">
        <AppButton variant="ghost" :disabled="busy" @click="dismiss">{{ t('common.close') }}</AppButton>
      </div>
    </div>
  </ModalShell>
</template>

<style scoped>
.transfer {
  display: grid;
  gap: var(--space-md);
  padding: var(--space-lg);
}
p {
  margin: 0;
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
}
label {
  display: grid;
  gap: var(--space-sm);
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
}
select {
  width: 100%;
  box-sizing: border-box;
  padding: var(--space-2-5) var(--space-md);
  border: 1px solid var(--border-color);
  border-radius: var(--radius-sm);
  background: var(--bg-raised);
  color: var(--text-primary);
  font: inherit;
}
.result { color: var(--text-primary); }
.actions {
  display: flex;
  justify-content: flex-end;
}
</style>
