<script setup lang="ts">
import AppBanner from '@/components/ui/AppBanner.vue';
import AppButton from '@/components/ui/AppButton.vue';

/** A popout's closing note: Undo Send while its window is open, or what needs attention. */
defineProps<{
  /** Seconds left to undo; `null` when the popout shows a notice instead. */
  undoSecondsLeft: number | null;
  notice: string | null;
  undoing: boolean;
}>();

const emit = defineEmits<{ undo: []; close: [] }>();
</script>

<template>
  <div class="compose-after-send">
    <AppBanner
      v-if="undoSecondsLeft !== null"
      tone="info"
      :title="$t('compose.afterSend.sendingIn', { seconds: undoSecondsLeft }, undoSecondsLeft)"
      :detail="$t('compose.afterSend.undoHint')"
    >
      <template #actions>
        <AppButton size="sm" variant="primary" :disabled="undoing" @click="emit('undo')">{{ $t('app.mail.undo') }}</AppButton>
        <AppButton size="sm" variant="ghost" :disabled="undoing" @click="emit('close')">{{ $t('common.close') }}</AppButton>
      </template>
    </AppBanner>
    <AppBanner v-else tone="warning" :title="notice ?? ''">
      <template #actions>
        <AppButton size="sm" variant="soft" @click="emit('close')">{{ $t('common.close') }}</AppButton>
      </template>
    </AppBanner>
  </div>
</template>

<style scoped>
.compose-after-send {
  flex: none;
  display: grid;
  /* An auto track grows to the banner's longest line and pushes its actions
     past the composer's edge, out of reach. */
  grid-template-columns: minmax(0, 1fr);
  gap: var(--space-xs);
  margin-bottom: var(--space-sm);
}

.compose-after-send :deep(.banner) {
  border: var(--border-muted);
  border-radius: var(--radius-sm);
}
</style>
