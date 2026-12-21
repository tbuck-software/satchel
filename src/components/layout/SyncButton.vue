<script setup lang="ts">
import { defineAsyncSurface } from '@/composables/useFocusReturn';
import { useLastTruthy } from '@/composables/useLastTruthy';
import { computed, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import AppIcon from '@/components/ui/AppIcon.vue';
import { RefreshCw } from 'lucide';
import IconButton from '@/components/ui/IconButton.vue';
import { useMailSync } from '@/composables/useMailSync';
import { useConnectionStore } from '@/stores/connection';
import { useShellSignalsStore } from '@/stores/shellSignals';
import { formatListTime } from '@/utils/listTime';

const SyncFailures = defineAsyncSurface(() => import('./SyncFailures.vue'));
const failuresOpen = ref(false);
const progressOpen = ref(false);
// Mounted from the first opening, so closing still slides the sheet down.
const failuresUsed = useLastTruthy(() => failuresOpen.value);
const progressUsed = useLastTruthy(() => progressOpen.value);
const SyncProgressDetails = defineAsyncSurface(() => import('./SyncProgressDetails.vue'));
const { t } = useI18n();
const connection = useConnectionStore();
const { syncing, syncMail } = useMailSync();
const hasHistory = computed(() => connection.syncProgress.some(row => row.backfill_remaining > 0));
const canInspect = computed(() => syncing.value || hasHistory.value);

// A history import holds `syncing` for hours; its progress line says enough.
const spinWanted = computed(() => syncing.value && !hasHistory.value);
// Only a click turns the icon: the sidebar header stays still while automatic
// runs come and go, and nothing in it changes colour for them either. The click
// is answered until its run ends: with the turn in progress, or after 1.1 s
// under reduced motion (one 1 ms turn, which may never report an iteration).
const spinning = ref(false);
watch(spinWanted, (wanted, _previous, onCleanup) => {
  if (wanted || !spinning.value) return;
  const timer = setTimeout(() => { spinning.value = false; }, 1100);
  onCleanup(() => clearTimeout(timer));
});
function finishTurn() {
  if (!spinWanted.value) spinning.value = false;
}

const signals = useShellSignalsStore();
const failureCount = computed(() => Math.max(connection.failedSends, signals.outboxFailedSendCount)
  + Math.max(connection.failedRemoteMutations, signals.outboxFailedChangeCount));
const statusLabel = computed(() => {
  // Standing failures already have an actionable explanation in the banner.
  if (connection.syncStatus === 'error') return '';
  if (!connection.online) return t('app.sync.status.offline');
  if (syncing.value) return t('app.sync.status.syncing');
  if (hasHistory.value) return t('app.sync.progress.waiting');
  if (!connection.lastSyncAt) return t('app.sync.status.never');
  return t('app.sync.status.lastSynced', { time: formatListTime(connection.lastSyncAt) });
});
function activate(event: MouseEvent) {
  if (failureCount.value > 0) {
    (event.currentTarget as HTMLElement).focus();
    failuresOpen.value = true;
  } else if (canInspect.value) {
    (event.currentTarget as HTMLElement).focus();
    progressOpen.value = true;
  } else {
    spinning.value = connection.online;
    void syncMail();
  }
}
const title = computed(() => failureCount.value > 0 ? t('app.sync.failures.label', { count: failureCount.value }, failureCount.value) : canInspect.value ? t('app.sync.progress.details') : [t('commands.syncMail'), statusLabel.value].filter(Boolean).join(' · '));
</script>

<template>
  <span class="sync-control">
  <IconButton
    class="sync-button"
    size="sm"
    :title="title"
    :aria-label="failureCount > 0 ? title : t('commands.syncMail')"
    :aria-haspopup="failureCount > 0 || canInspect || progressOpen ? 'dialog' : undefined"
    :aria-expanded="failureCount > 0 ? failuresOpen : canInspect || progressOpen ? progressOpen : undefined"
    :aria-busy="syncing"
    :tone="failureCount > 0 || !connection.online ? 'warning' : 'default'"
    :disabled="failureCount === 0 && !connection.online && !canInspect"
    @mousedown.stop
    @click="activate"
  >
    <AppIcon :icon="RefreshCw" :class="{ 'sync-button__icon--spinning': spinning }" @animationiteration="finishTurn" />
    <span v-if="failureCount > 0" class="sync-button__failure" aria-hidden="true" />
    <span class="sr-only" role="status">{{ statusLabel }}</span>
  </IconButton>
  <SyncFailures v-if="failureCount > 0 || failuresUsed" :open="failuresOpen" @close="failuresOpen = false" />
  <SyncProgressDetails v-if="progressUsed" :open="progressOpen" @close="progressOpen = false" />
  </span>
</template>

<style scoped>
.sync-control { display: inline-flex; }
.sync-button { position: relative; }
.sync-button__failure { position: absolute; top: var(--space-xs); right: var(--space-xs); width: var(--space-sm); height: var(--space-sm); border-radius: var(--radius-full); background: var(--accent-red); box-shadow: 0 0 0 2px var(--bg-base); }
.sync-button__icon--spinning { animation: sync-button-spin 1s linear infinite; }
@keyframes sync-button-spin { to { transform: rotate(360deg); } }
.sync-button[aria-busy='true']:disabled {
  opacity: 1;
}
</style>
