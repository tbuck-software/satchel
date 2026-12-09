import { onMounted, onUnmounted } from 'vue';
import { useI18n } from 'vue-i18n';
import { useToast } from '@/composables/useToast';
import { listenToBackend } from '@/services/appEvents';
import { backendTakeCalendarSplitNotices } from '@/services/backend/calendarSplits';

/** Report series changes undone in the background, now and whenever one settles. */
export function useCalendarSplitNotices(onSettled: () => void) {
  const { t } = useI18n();
  const toast = useToast();
  let stop: (() => void) | null = null;
  let unmounted = false;

  async function report() {
    const names = await backendTakeCalendarSplitNotices().catch(() => []);
    for (const name of names) toast.error(t('calendar.toast.splitReverted', { name }));
  }

  onMounted(async () => {
    void report();
    const unlisten = await listenToBackend('calendar:split-settled', () => {
      onSettled();
      void report();
    });
    if (unmounted) unlisten();
    else stop = unlisten;
  });

  onUnmounted(() => {
    unmounted = true;
    stop?.();
  });
}
