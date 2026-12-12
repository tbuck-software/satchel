<script setup lang="ts">
import AppBanner from '@/components/ui/AppBanner.vue';
import AppButton from '@/components/ui/AppButton.vue';
import type { ComposerSaveError } from '@/composables/useComposerDraftPersistence';

/** What the composer has to tell before the fields: a failed save, setup or a recovered backup. */
defineProps<{
  /** Set when the recovered backup's sender no longer exists. */
  missingSenderNotice: string | null;
  missingFiles: string[];
  saveError: ComposerSaveError | null;
  retryingSave: boolean;
  setupFailed: boolean;
  setupErrorDetail: string;
  retryingSetup: boolean;
  backupOffer: boolean;
  restoringBackup: boolean;
  backupOfferTitle: string;
  backupOfferDetail: string;
}>();

const emit = defineEmits<{
  saveAsNew: [];
  discardMine: [];
  retrySave: [];
  retrySetup: [];
  restoreBackup: [];
  dismissBackup: [];
  acknowledgeMissingFiles: [];
}>();
</script>

<template>
  <div class="compose-notices">
    <AppBanner
      v-if="missingSenderNotice"
      tone="warning"
      :title="missingSenderNotice"
      :detail="$t('compose.backup.chooseSender')"
    />
    <AppBanner
      v-if="missingFiles.length"
      tone="warning"
      :title="$t('compose.backup.checkAttachments')"
      :detail="$t('compose.backup.attachmentsMissing', { names: missingFiles.join(', ') })"
      full-detail
    >
      <template #actions>
        <AppButton size="sm" variant="soft" @click="emit('acknowledgeMissingFiles')">{{ $t('compose.backup.acknowledge') }}</AppButton>
      </template>
    </AppBanner>
    <AppBanner
      v-if="saveError"
      tone="danger"
      :title="saveError.kind === 'conflict' ? $t('compose.unsaved.conflictTitle') : $t('compose.unsaved.title')"
      :detail="saveError.message"
    >
      <template #actions>
        <template v-if="saveError.kind === 'conflict'">
          <AppButton size="sm" variant="soft" :disabled="retryingSave" @click="emit('saveAsNew')">{{ $t('compose.unsaved.saveAsNew') }}</AppButton>
          <AppButton size="sm" variant="ghost" :disabled="retryingSave" @click="emit('discardMine')">{{ $t('compose.unsaved.discardMine') }}</AppButton>
        </template>
        <AppButton v-else size="sm" variant="soft" :disabled="retryingSave" @click="emit('retrySave')">{{ $t('common.retry') }}</AppButton>
      </template>
    </AppBanner>
    <AppBanner
      v-if="setupFailed"
      tone="warning"
      :title="$t('compose.setup.failed')"
      :detail="setupErrorDetail"
    >
      <template #actions>
        <AppButton size="sm" variant="soft" :disabled="retryingSetup" @click="emit('retrySetup')">{{ $t('common.retry') }}</AppButton>
      </template>
    </AppBanner>
    <AppBanner
      v-if="backupOffer"
      tone="info"
      :title="backupOfferTitle"
      :detail="backupOfferDetail"
    >
      <template #actions>
        <AppButton size="sm" variant="primary" :disabled="restoringBackup" @click="emit('restoreBackup')">{{ $t('compose.backup.restore') }}</AppButton>
        <AppButton size="sm" variant="ghost" :disabled="restoringBackup" @click="emit('dismissBackup')">{{ $t('common.discard') }}</AppButton>
      </template>
    </AppBanner>
  </div>
</template>

<style scoped>
/* Banners sit in the composer's flow, inset like the fields below them. */
.compose-notices {
  flex: none;
  display: grid;
  /* An auto track grows to the banner's longest line and pushes its actions
     past the composer's edge, out of reach. */
  grid-template-columns: minmax(0, 1fr);
  gap: var(--space-xs);
  margin-bottom: var(--space-sm);
}

.compose-notices :deep(.banner) {
  border: var(--border-muted);
  border-radius: var(--radius-sm);
}

/* The detail says what is at stake; cut off with an ellipsis it says nothing. */
.compose-notices :deep(.banner__detail) {
  white-space: normal;
}

/* Too narrow for copy and actions side by side, the actions take a row of
   their own instead of squeezing the title to a word or two per line. */
.compose-notices :deep(.banner) {
  flex-wrap: wrap;
}

.compose-notices :deep(.banner__copy) {
  flex: 1 1 22rem;
}

.compose-notices :deep(.banner__actions) {
  flex-wrap: wrap;
  justify-content: flex-end;
  margin-left: auto;
}
</style>
