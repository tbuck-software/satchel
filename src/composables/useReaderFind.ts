import { computed, onBeforeUnmount, ref, watch, type Ref } from 'vue';
import { clearHits, findInReader, paintHits, revealHit, type FindHit } from '@/utils/readerFind';

/**
 * Find-in-conversation state for one reader. `root` holds the message bodies.
 *
 * The search runs again when the reader's DOM changes (a message unfolds, a
 * frame finishes loading) so the marks never point into replaced documents.
 */
export function useReaderFind(root: Ref<HTMLElement | null>) {
  const isOpen = ref(false);
  const query = ref('');
  const hits = ref<readonly FindHit[]>([]);
  const index = ref(0);
  const capped = ref(false);
  let painted = new Set<Window>();
  let observer: MutationObserver | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;

  const count = computed(() => hits.value.length);

  function paint(reveal: boolean) {
    painted = paintHits(hits.value, index.value, painted);
    const hit = hits.value[index.value];
    if (reveal && hit) revealHit(hit);
  }

  /** `keepPlace` holds the current match across a refresh the user did not ask for. */
  function search(keepPlace = false) {
    const container = root.value;
    if (!isOpen.value || !container) return;
    const result = findInReader(container, query.value);
    const previous = hits.value[index.value];
    hits.value = result.hits;
    capped.value = result.capped;
    const same = keepPlace && previous
      ? result.hits.findIndex((hit) => hit.range.startContainer === previous.range.startContainer
        && hit.range.startOffset === previous.range.startOffset)
      : -1;
    index.value = same >= 0 ? same : 0;
    paint(same < 0);
  }

  function scheduleRefresh() {
    if (timer !== null) clearTimeout(timer);
    timer = setTimeout(() => {
      timer = null;
      search(true);
    }, 150);
  }

  function clear() {
    clearHits(painted);
    painted = new Set();
    hits.value = [];
    index.value = 0;
    capped.value = false;
  }

  function observe() {
    const container = root.value;
    if (!container) return;
    observer = new MutationObserver(scheduleRefresh);
    observer.observe(container, { childList: true, subtree: true });
    // `load` does not bubble, but a capturing listener still sees an iframe's.
    container.addEventListener('load', scheduleRefresh, true);
  }

  function stopObserving() {
    observer?.disconnect();
    observer = null;
    root.value?.removeEventListener('load', scheduleRefresh, true);
    if (timer !== null) clearTimeout(timer);
    timer = null;
  }

  function open() {
    if (isOpen.value) return;
    isOpen.value = true;
    observe();
    search();
  }

  function close() {
    if (!isOpen.value) return;
    isOpen.value = false;
    stopObserving();
    clear();
  }

  function step(delta: 1 | -1) {
    if (hits.value.length === 0) return;
    index.value = (index.value + delta + hits.value.length) % hits.value.length;
    paint(true);
  }

  watch(query, () => search());
  onBeforeUnmount(close);

  return { isOpen, query, count, index, capped, open, close, next: () => step(1), prev: () => step(-1) };
}
