import { computed, reactive, type Ref } from 'vue';
import { calendarReminderLimit } from '@/composables/calendarWriteGrant';

/**
 * How many reminders a new event of the account can carry, kept per account:
 * a lookup that fails must not leave another account's limit standing.
 */
export function useReminderLimit(accountId: Ref<string | undefined>) {
  const limits = reactive<Record<string, number | undefined>>({});
  const limit = computed(() => (accountId.value ? limits[accountId.value] : undefined));

  async function refresh() {
    const id = accountId.value;
    if (!id) return;
    try {
      limits[id] = await calendarReminderLimit(id);
    } catch {
      // Unknown: a refused save reports the limit itself.
      limits[id] = undefined;
    }
  }

  return { limit, refresh };
}
