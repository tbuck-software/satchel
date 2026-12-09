import { computed, onMounted, onUnmounted, ref } from 'vue';
import { useI18n } from 'vue-i18n';
import { useToast } from '@/composables/useToast';
import { listenToBackend } from '@/services/appEvents';
import {
  backendDismissCalendarSeriesSplit,
  backendListCalendarSeriesSplits,
  backendStopCalendarSeriesSplit,
  backendTakeCalendarSplitNotices,
  type SeriesSplitStatus,
} from '@/services/backend/calendarSplits';
import { backendErrorLabel } from '@/utils/backendErrorLabels';

export type { SeriesSplitStatus };

/**
 * Series changes that are not finished, and a report of those undone in the
 * background. `refresh` after a write: it may have settled an earlier one.
 */
export function useCalendarSplitNotices(onSettled: () => void) {
  const { t } = useI18n();
  const toast = useToast();
  const all = ref<SeriesSplitStatus[]>([]);
  const showDismissed = ref(false);
  const splits = computed(() =>
    all.value.filter((split) => showDismissed.value || split.progress !== 'dismissed'),
  );
  const dismissedCount = computed(() => all.value.filter((split) => split.progress === 'dismissed').length);
  let stopListening: (() => void) | null = null;
  let unmounted = false;

  async function refresh() {
    const names = await backendTakeCalendarSplitNotices().catch(() => []);
    for (const name of names) toast.error(t('calendar.toast.splitReverted', { name }));
    // A failed read keeps what is shown.
    all.value = await backendListCalendarSeriesSplits(true).catch(() => all.value);
  }

  async function close(command: (id: string) => Promise<void>, id: string) {
    try {
      await command(id);
    } catch (err) {
      toast.error(backendErrorLabel(err));
    }
    await refresh();
  }

  onMounted(async () => {
    // Listen first: a change settling during the first read is not missed.
    const unlisten = await listenToBackend('calendar:split-settled', () => {
      onSettled();
      void refresh();
    });
    if (unmounted) {
      unlisten();
      return;
    }
    stopListening = unlisten;
    await refresh();
  });

  onUnmounted(() => {
    unmounted = true;
    stopListening?.();
  });

  return {
    splits,
    dismissedCount,
    showDismissed,
    toggleDismissed: () => {
      showDismissed.value = !showDismissed.value;
    },
    refresh,
    stop: (id: string) => close(backendStopCalendarSeriesSplit, id),
    dismiss: (id: string) => close(backendDismissCalendarSeriesSplit, id),
  };
}
