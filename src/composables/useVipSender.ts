import { ref, watch, type Ref } from 'vue';
import { backendCommandsAvailable, backendListVipSenders, backendSetVipSender } from '@/services/backend';

/** VIP state of one sender address, shared by every place that offers the toggle. */
export function useVipSender(email: Ref<string>) {
  const isVip = ref(false);
  let request = 0;

  watch(
    email,
    async (address) => {
      const current = ++request;
      isVip.value = false;
      if (!address || !backendCommandsAvailable()) return;
      try {
        const vips = await backendListVipSenders();
        if (current === request) isVip.value = vips.includes(address);
      } catch {
        // Unreadable list: the toggle reads off rather than blocking the menu.
      }
    },
    { immediate: true },
  );

  /** Resolves to whether the change was stored. */
  async function toggle(): Promise<boolean> {
    const next = !isVip.value;
    await backendSetVipSender(email.value, next);
    isVip.value = next;
    return true;
  }

  return { isVip, toggle };
}
