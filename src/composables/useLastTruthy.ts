import { shallowRef, watch } from 'vue';

/**
 * The last truthy value `source` had, `null` before the first. A parent keeps a closed
 * surface mounted from it, so the surface can animate out with what it was showing.
 */
export function useLastTruthy<T>(source: () => T) {
  const last = shallowRef<NonNullable<T> | null>(null);
  watch(source, (value) => { if (value) last.value = value; }, { immediate: true });
  return last;
}
