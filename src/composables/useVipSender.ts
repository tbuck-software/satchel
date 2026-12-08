import { computed, ref, watch, type Ref } from 'vue';
import { backendCommandsAvailable, backendListVipSenders, backendSetVipSender } from '@/services/backend';
import { normalizeVipAddress } from '@/utils/vipAddress';

/**
 * VIP state of one sender address, shared by every place that offers the toggle.
 * `known` is false until the list was read for the current address; callers
 * disable the toggle then, so an unread state is never shown (or saved) as "off".
 */
export function useVipSender(email: Ref<string>) {
  const isVip = ref(false);
  const loaded = ref<string | null>(null);
  let request = 0;

  watch(
    email,
    async (raw) => {
      const address = normalizeVipAddress(raw);
      const current = ++request;
      isVip.value = false;
      loaded.value = null;
      if (!address || !backendCommandsAvailable()) return;
      try {
        const vips = await backendListVipSenders();
        if (current !== request) return;
        isVip.value = vips.includes(address);
        loaded.value = address;
      } catch {
        // Stays unknown: the toggle remains disabled.
      }
    },
    { immediate: true },
  );

  const known = computed(() => loaded.value !== null && loaded.value === normalizeVipAddress(email.value));

  /** Resolves to whether the change was stored. */
  async function toggle(): Promise<boolean> {
    if (!known.value) return false;
    const address = normalizeVipAddress(email.value);
    const next = !isVip.value;
    await backendSetVipSender(address, next);
    // Ignore the completion when the sheet moved on to another sender meanwhile.
    if (normalizeVipAddress(email.value) === address) isVip.value = next;
    return true;
  }

  return { isVip, known, toggle };
}
