import { useI18n } from 'vue-i18n';
import { useThreadActions } from '@/composables/useThreadActions';
import { useToast } from '@/composables/useToast';
import { useFollowUpsStore } from '@/stores/followUps';
import type { OmniReminderChoice } from '@/stores/ui';
import { localeFormatter } from '@/utils/listTime';
import { transportErrorLabel } from '@/utils/transportLabels';

export interface ReminderTarget {
  mode: 'snooze' | 'followUp';
  threadIds: string[];
  choice: OmniReminderChoice | null;
}

/** What a picked date does: snooze, schedule a follow-up, or hand it to the caller. */
export function useReminderApply() {
  const { t } = useI18n();
  const threadActions = useThreadActions();
  const followUps = useFollowUpsStore();
  const toast = useToast();

  async function scheduleFollowUps(threadIds: string[], date: Date) {
    try {
      for (const id of threadIds) await followUps.schedule(id, date.toISOString());
      toast.success(t('thread.followUp.scheduled', {
        date: localeFormatter('followUpScheduled', { day: '2-digit', month: 'short' }).format(date),
      }));
    } catch (error) {
      toast.error(t('thread.followUp.failed', { detail: transportErrorLabel(error) }));
    }
  }

  return function applyReminder(target: ReminderTarget, date: Date) {
    const isoDate = date.toISOString();
    if (target.choice) target.choice.onChoose(isoDate);
    else if (target.mode === 'followUp') void scheduleFollowUps(target.threadIds, date);
    else void threadActions.snoozeAt(target.threadIds, isoDate);
  };
}
