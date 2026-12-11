<script setup lang="ts">
import AppIcon from '@/components/ui/AppIcon.vue';
import { Check, ChevronRight, Zap } from 'lucide';
import EmptyState from '@/components/ui/EmptyState.vue';
import CardButton from '@/components/ui/CardButton.vue';
import { computed, defineAsyncComponent, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import type { Thread } from '@/types/mail';
import type { BackendTopic } from '@/types/topics';
import type {
  NewSenderDomainSuggestion,
  NewSenderGroup,
  ThreadListEntry,
} from '@/stores/threads';
import AppButton from '@/components/ui/AppButton.vue';
import SectionHeading from '@/components/ui/SectionHeading.vue';
import ThreadGroupCard from '@/components/mail/ThreadGroupCard.vue';
import ThreadListBucketRow from '@/components/mail/ThreadListBucketRow.vue';
import ThreadListFolderSection from '@/components/mail/ThreadListFolderSection.vue';
import ThreadListItem from '@/components/mail/ThreadListItem.vue';
import ErrorState from '@/components/ui/ErrorState.vue';
import SkeletonRow from '@/components/ui/SkeletonRow.vue';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { newSenderFooter, visibleNewSenders } from '@/utils/newSenderStack';
// Lazy with its spoofing check (confusables table); the wrapper below keeps the row height meanwhile.
const ThreadListNewSenders = defineAsyncComponent(() => import('@/components/mail/ThreadListNewSenders.vue'));
import { registerListScrollTop } from '@/composables/listScrollTop';

const props = defineProps<{
  items: ThreadListEntry[];
  activeThreadId?: string;
  selectedThreadIds: string[];
  activeGroupId?: string;
  focusedTargetKey?: string;
  keyboardNavigationActive?: boolean;
  emptyLabel?: string;
  loading?: boolean;
  /** The next page failed to load: the list ends here for a reason. */
  loadMoreFailed?: boolean;
  loadPreviousFailed?: boolean;
  hasPreviousThreads?: boolean;
  paginationBusy?: boolean;
  /** Raw backend text of a failed load; translated here before it is shown. */
  error?: string | null;
  /** First-sync progress. While it runs, an empty list is not an empty mailbox. */
  backfill?: { remaining: number; total: number } | null;
  senderReviewSetupComplete: boolean;
  /** The new-sender review shows its sender rows instead of the one-line banner. */
  newSendersExpanded?: boolean;
  bulkBusy: boolean;
  /** When set, the topics folder joins the smart folder section as its first card. */
  topics?: BackendTopic[];
  /**
   * The phone Inbox: the new-sender review is a plain row instead of a card,
   * and the priority header and its "more" row are thumb-sized.
   */
  phoneLayout?: boolean;
  /**
   * Whether every one of these threads is done already. A date section or
   * folder of done mail has nothing to check off, so it offers no "check
   * all"; sending a whole day back to the Inbox is a selection's job.
   */
  allDone?: (threadIds: readonly string[]) => boolean;
}>();

const emit = defineEmits<{
  activate: [payload: { threadId: string; shiftKey: boolean; metaKey: boolean; ctrlKey: boolean; keyboard?: boolean }];
  check: [payload: { threadId: string; shiftKey: boolean; metaKey: boolean; ctrlKey: boolean }];
  openGroup: [groupId: string];
  openBucket: [bucketId: string];
  openTopics: [];
  createTopic: [];
  openNewSenders: [];
  toggleNewSenders: [];
  acceptExistingSenders: [];
  bucketAction: [payload: { threadIds: string[]; action: 'done' | 'read' }];
  groupDone: [threadIds: string[]];
  dateGroupDone: [payload: { groupId: string; threadIds: string[] }];
  newSenderAction: [payload: { sender: NewSenderGroup; action: 'accept' | 'block' }];
  acceptDomain: [suggestion: NewSenderDomainSuggestion];
  loadMore: [];
  loadPrevious: [];
  retryLoadMore: [];
  /** First row the virtualizer renders, so the store can trim what is far behind it. */
  viewportStart: [threadId: string];
  retry: [];
}>();
const { t } = useI18n();

const backfillRunning = computed(() => (props.backfill?.remaining ?? 0) > 0);
const backfillLabel = computed(() => {
  const remaining = props.backfill?.remaining ?? 0;
  const total = props.backfill?.total ?? 0;
  // Without a total the percentage would be invented; say what is known.
  if (total <= 0) return t('thread.list.backfillPlain', { remaining });
  return t('thread.list.backfill', { done: Math.max(total - remaining, 0), total });
});

const OVERSCAN_ROWS = 8;

/*
 * Row heights: the virtualizer adds these up, the markup has to render exactly
 * them. Carrying a number twice — here and again as a pixel class in a wrapper
 * — is what AGENTS.md calls out as silently breaking: change one and the
 * scrolling drifts a few pixels per row until clicks land on the wrong thread.
 * Every height below is bound as a custom property on the scroller root and
 * the wrappers reference that; `ThreadGroupList.heights.test.ts` holds the line.
 */
interface RowMetrics {
  thread: number;
  dateHeader: number;
  folderCard: number;
  /** The collapsed new-sender review: one line, a button tall. */
  banner: number;
}

/*
 * A date header belongs to the rows below it, so its label sits on the
 * header's bottom edge (`pb-0`) and the free space goes above it. With 12px
 * under the label and the folder section's own inset on top, "Today" floated
 * alone, closer to the section it ends than to the one it starts.
 *
 * A collection row is a label and one preview line, so it stays clearly
 * shorter than a message: the mail, not the summaries, carries the list.
 */
const DESK_ROWS: RowMetrics = { thread: 72, dateHeader: 32, folderCard: 64, banner: 44 };
/*
 * tokens.css lifts every font token by 2px at 1020px and below. Three-line
 * rows at 72px then had no room left: snippet and next sender touched.
 */
/*
 * The review banner is a 44px thumb row on the phone too: at 52px with 16px
 * around it, sender review took a fifth of a small screen before any mail.
 */
const PHONE_ROWS: RowMetrics = { thread: 88, dateHeader: 28, folderCard: 72, banner: 44 };
const PHONE_TYPE_QUERY = '(max-width: 1020px)';

const BUCKET_HEIGHT = 76;
/** Group header, and the "+N more" / domain-allow footer that matches it. */
const CARD_HEADER_HEIGHT = 32;
const PHONE_CARD_HEADER_HEIGHT = 32;
/** Priority group `pt-1 pb-2`: it has no card, only its header and rows. */
const PRIORITY_SECTION_PADDING = 12;
/** New-sender section `py-2` around its card; `py-1` on the phone. */
const REVIEW_SECTION_PADDING = 16;
const PHONE_REVIEW_SECTION_PADDING = 8;
/** Expanded review card `pb-1`. */
const REVIEW_CARD_BOTTOM_PADDING = 4;
/** Phone priority header and "N more priority emails" row: thumb rows, not captions. */
const PHONE_PRIORITY_ROW_HEIGHT = 44;
/** The phone's review is one plain list row with a hairline, no card and no inset. */
const SLIM_REVIEW_ROW_HEIGHT = 48;
const FOLDER_CARD_GAP = 2;
const FOLDER_SECTION_FOOTER_HEIGHT = 12;
/*
 * At or below this list width, scrollbar included, thread rows tighten their
 * inset. The list decides once for all rows: a container query per row left
 * WebKit rows on a stale result until hovered. The scrollbar is counted
 * because macOS swaps overlay and classic scrollbars with the input device.
 */
const COMPACT_ROW_MAX_WIDTH = 366;

const phoneTypeScale = ref(
  typeof window !== 'undefined' && typeof window.matchMedia === 'function'
    && window.matchMedia(PHONE_TYPE_QUERY).matches,
);
let phoneTypeQuery: MediaQueryList | null = null;
function onPhoneTypeChange(event: MediaQueryListEvent) {
  phoneTypeScale.value = event.matches;
}

const rows = computed(() => (phoneTypeScale.value ? PHONE_ROWS : DESK_ROWS));
const cardHeaderHeight = computed(() => phoneTypeScale.value ? PHONE_CARD_HEADER_HEIGHT : CARD_HEADER_HEIGHT);
/**
 * A collection row carries one preview line: two sender names on the desktop,
 * one at the phone type scale, where two halves would truncate both.
 */
const folderPreviewLimit = computed(() => (phoneTypeScale.value ? 1 : 2));
/*
 * The priority section overrides `--card-header-h` for its own header and
 * "more" row, so both read this one number; the review footer keeps the
 * list-wide value.
 */
const priorityRowHeight = computed(() => (props.phoneLayout ? PHONE_PRIORITY_ROW_HEIGHT : cardHeaderHeight.value));
const reviewBannerHeight = computed(() => (props.phoneLayout ? SLIM_REVIEW_ROW_HEIGHT : rows.value.banner));
const reviewSectionPadding = computed(() => {
  if (props.phoneLayout) return 0;
  return phoneTypeScale.value ? PHONE_REVIEW_SECTION_PADDING : REVIEW_SECTION_PADDING;
});
/** The review row sits inside a thread-height wrapper, inset two pixels a side. */
const reviewRowHeight = computed(() => rows.value.thread - 4);

const compactRows = ref(false);

/** The heights the markup needs, as custom properties on the scroller root. */
const rowHeights = computed(() => ({
  '--thread-row-h': `${rows.value.thread}px`,
  '--thread-row-inset': compactRows.value ? '9px' : '12px',
  '--thread-row-header-gap': compactRows.value ? '4px' : '8px',
  '--date-header-h': `${rows.value.dateHeader}px`,
  '--bucket-h': `${BUCKET_HEIGHT - 4}px`,
  '--folder-card-h': `${rows.value.folderCard}px`,
  '--folder-card-gap': `${FOLDER_CARD_GAP}px`,
  '--card-header-h': `${cardHeaderHeight.value}px`,
  '--review-row-h': `${reviewRowHeight.value}px`,
  '--review-banner-h': `${reviewBannerHeight.value}px`,
}));

const scrollerRef = ref<HTMLElement | null>(null);
const scrollTop = ref(0);
const viewportHeight = ref(0);
const showLoadingFeedback = ref(false);
let resizeObserver: ResizeObserver | null = null;
let scrollFrame: number | null = null;
let pendingScrollTop = 0;
let loadingFeedbackTimer: number | null = null;

watch(
  () => props.loading,
  (loading) => {
    if (loadingFeedbackTimer !== null) {
      window.clearTimeout(loadingFeedbackTimer);
      loadingFeedbackTimer = null;
    }
    if (!loading) {
      showLoadingFeedback.value = false;
      return;
    }
    // Match the documented loading grace period: quick cache hits should feel
    // immediate, while a real cold load still gets stable reserved geometry.
    loadingFeedbackTimer = window.setTimeout(() => {
      loadingFeedbackTimer = null;
      showLoadingFeedback.value = true;
    }, 160);
  },
  { immediate: true },
);

const emptyLabel = computed(() => {
  if (props.emptyLabel) return props.emptyLabel;
  return props.activeGroupId ? t('thread.list.emptyGroup') : t('thread.list.emptyView');
});

// An empty topics folder stays out of the smart folder section entirely.
const topicsCardVisible = computed(() => Boolean(props.topics?.length));

function itemHeight(item: ThreadListEntry): number {
  const { thread, dateHeader, folderCard } = rows.value;
  if (item.kind === 'folder-row') {
    const cardCount = item.folders.length + (topicsCardVisible.value ? 1 : 0);
    return cardCount * folderCard
      + Math.max(0, cardCount - 1) * FOLDER_CARD_GAP
      + FOLDER_SECTION_FOOTER_HEIGHT;
  }
  if (item.kind === 'priority-card') {
    // Rows add a thread height each, the optional "+N weitere" footer a header's.
    return PRIORITY_SECTION_PADDING + priorityRowHeight.value
      + item.threads.length * thread
      + (item.hiddenCount > 0 ? priorityRowHeight.value : 0);
  }
  if (item.kind === 'date-header') return dateHeader;
  if (item.kind === 'bucket') return BUCKET_HEIGHT;
  if (item.kind === 'new-sender-stack') {
    const collapsed = reviewSectionPadding.value + reviewBannerHeight.value;
    if (!props.newSendersExpanded) return collapsed;
    const footer = newSenderFooter(item.stack, props.senderReviewSetupComplete);
    return collapsed
      + visibleNewSenders(item.stack, true).length * thread
      + (footer.domain ? cardHeaderHeight.value : 0)
      + (footer.more ? cardHeaderHeight.value : 0)
      + REVIEW_CARD_BOTTOM_PADDING;
  }
  return thread;
}

function activateSender(sender: NewSenderGroup) {
  emit('activate', { threadId: sender.topThreadId, shiftKey: false, metaKey: false, ctrlKey: false });
}

interface ListLayout {
  offsets: number[];
  total: number;
}

/*
 * Offsets and total height come out of one walk over the items. The scroll
 * anchor below reads the layout of the array it is leaving, which the computed
 * no longer holds by then; the weak map keeps it for exactly that array.
 */
const layoutsByItems = new WeakMap<readonly ThreadListEntry[], ListLayout>();
const layout = computed<ListLayout>(() => {
  let offset = 0;
  const offsets = props.items.map((item) => {
    const current = offset;
    offset += itemHeight(item);
    return current;
  });
  const next = { offsets, total: offset };
  layoutsByItems.set(props.items, next);
  return next;
});
const itemOffsets = computed(() => layout.value.offsets);
const totalHeight = computed(() => layout.value.total);

function findStartIndex(top: number): number {
  const offsets = itemOffsets.value;
  let low = 0;
  let high = offsets.length - 1;
  let result = 0;

  while (low <= high) {
    const mid = Math.floor((low + high) / 2);
    const offset = offsets[mid];
    const entry = props.items[mid];
    if (offset === undefined || !entry) break;
    const itemBottom = offset + itemHeight(entry);
    if (itemBottom < top) {
      low = mid + 1;
    } else {
      result = mid;
      high = mid - 1;
    }
  }

  return Math.max(0, result - OVERSCAN_ROWS);
}

const startIndex = computed(() => findStartIndex(scrollTop.value));
const endIndex = computed(() => {
  const bottom = scrollTop.value + viewportHeight.value;
  let index = startIndex.value;
  while (index < props.items.length && (itemOffsets.value[index] ?? Infinity) < bottom) {
    index += 1;
  }
  return Math.min(props.items.length, index + OVERSCAN_ROWS);
});
type ThreadEntry = Extract<ThreadListEntry, { kind: 'thread' }>;

/*
 * A listbox may only own options. Each run of consecutive thread rows is its
 * own listbox, named after its date section; headers and cards stay outside.
 */
interface ThreadRun {
  key: string;
  label: string;
  size: number;
}

const threadRuns = computed(() => {
  const runs = new Map<string, { run: ThreadRun; position: number }>();
  let label = t('thread.list.ariaLabel');
  let run: ThreadRun | null = null;
  for (const item of props.items) {
    if (item.kind === 'thread') {
      run ??= { key: `run-${item.id}`, label, size: 0 };
      run.size += 1;
      runs.set(item.id, { run, position: run.size });
      continue;
    }
    run = null;
    if (item.kind === 'date-header') label = item.label;
  }
  return runs;
});

type VisibleSegment =
  | { kind: 'threads'; key: string; label: string; items: ThreadEntry[] }
  | { kind: 'entry'; key: string; items: [ThreadListEntry] };

const visibleSegments = computed(() => {
  const segments: VisibleSegment[] = [];
  for (const item of props.items.slice(startIndex.value, endIndex.value)) {
    const run = item.kind === 'thread' ? threadRuns.value.get(item.id)?.run : undefined;
    if (item.kind !== 'thread' || !run) {
      segments.push({ kind: 'entry', key: item.id, items: [item] });
      continue;
    }
    const last = segments[segments.length - 1];
    if (last?.kind === 'threads' && last.key === run.key) last.items.push(item);
    else segments.push({ kind: 'threads', key: run.key, label: run.label, items: [item] });
  }
  return segments;
});

// aria-posinset/setsize describe the whole run, not the rendered window;
// without them a screen reader announces "1 of 12" for a run of 300.
function threadPosition(id: string): number | undefined {
  return threadRuns.value.get(id)?.position;
}
function threadSetSize(id: string): number | undefined {
  return threadRuns.value.get(id)?.run.size;
}
const topSpacerHeight = computed(() => itemOffsets.value[startIndex.value] ?? 0);
/**
 * Scroll past the last row far enough that it clears the floating undo FAB
 * and the mobile compose FAB instead of hiding behind it: the compose FAB's
 * footprint (56px, 20px off the edge) plus a 20px gap. The safe-area inset the
 * FAB also sits above is added in the template, where the variable resolves.
 * Constant — the FAB appears and disappears, but the list geometry must not.
 */
const LIST_BOTTOM_INSET = 96;
const bottomSpacerHeight = computed(() => {
  const endOffset = itemOffsets.value[endIndex.value] ?? totalHeight.value;
  return Math.max(0, totalHeight.value + LIST_BOTTOM_INSET - endOffset);
});

const dateHeaderPositions = computed(() => {
  const offsets = itemOffsets.value;
  return props.items.flatMap((item, index) => {
    if (item.kind !== 'date-header') return [];
    const offset = offsets[index];
    return offset === undefined ? [] : [{ item, top: offset }];
  });
});

/**
 * Stand-in for `position: sticky`: the virtualiser unmounts the real header
 * row once it leaves the render window, so the current section's header is
 * re-rendered as an overlay pinned to the top of the scroller. `lift` slides
 * it away while the next section's header pushes in.
 */
const stickyHeader = computed(() => {
  let current: (typeof dateHeaderPositions.value)[number] | null = null;
  let nextTop = Infinity;
  for (const header of dateHeaderPositions.value) {
    if (header.top < scrollTop.value) {
      current = header;
    } else {
      nextTop = header.top;
      break;
    }
  }
  if (!current) return null;
  return {
    item: current.item,
    lift: Math.max(0, rows.value.dateHeader - (nextTop - scrollTop.value)),
  };
});

/**
 * The section under the pointer. The bulk button of a date section only shows
 * while the pointer is inside that section, so tracking has to work across
 * plain rows — CSS hover on the header alone cannot express that.
 */
const hoveredSectionId = ref('');
let lastPointerClientY: number | null = null;

function sectionIdAt(contentY: number): string {
  let id = '';
  for (const header of dateHeaderPositions.value) {
    if (header.top <= contentY) {
      id = header.item.id;
    } else {
      break;
    }
  }
  return id;
}

function refreshHoveredSection() {
  const el = scrollerRef.value;
  if (!el || lastPointerClientY === null) return;
  const rect = el.getBoundingClientRect();
  hoveredSectionId.value = sectionIdAt(lastPointerClientY - rect.top + scrollTop.value);
}

function onPointerMove(event: PointerEvent) {
  lastPointerClientY = event.clientY;
  refreshHoveredSection();
}

function onPointerLeave() {
  lastPointerClientY = null;
  hoveredSectionId.value = '';
}

function isActive(thread: Thread): boolean {
  return thread.id === props.activeThreadId;
}

function isSelected(thread: Thread): boolean {
  return props.selectedThreadIds.includes(thread.id);
}

function refreshViewportHeight() {
  viewportHeight.value = scrollerRef.value?.clientHeight ?? 0;
}

function refreshRowInset(width = scrollerRef.value?.offsetWidth ?? 0) {
  // jsdom and a detached list report 0; keep the last real answer.
  if (width > 0) compactRows.value = width <= COMPACT_ROW_MAX_WIDTH;
}

// Start fetching roughly two viewports before the end so the next page is
// usually there by the time the user reaches it.
const LOAD_MORE_THRESHOLD_PX = 1200;

function maybeLoadMore() {
  const el = scrollerRef.value;
  if (!el) return;
  const remaining = el.scrollHeight - el.scrollTop - el.clientHeight;
  if (remaining < LOAD_MORE_THRESHOLD_PX) emit('loadMore');
}

let reportedViewportStartId = '';

/** The first rendered row that stands for a thread; headers and cards have none. */
function reportViewportStart() {
  for (let index = startIndex.value; index < props.items.length; index += 1) {
    const item = props.items[index];
    const threadId = item?.kind === 'thread'
      ? item.thread.id
      : item?.kind === 'group' ? item.group.threads[0]?.id : undefined;
    if (!threadId) continue;
    if (threadId !== reportedViewportStartId) {
      reportedViewportStartId = threadId;
      emit('viewportStart', threadId);
    }
    return;
  }
}

function onScroll(event: Event) {
  const el = event.target as HTMLElement;
  pendingScrollTop = el.scrollTop;
  if (scrollFrame !== null) return;

  // Scroll events may outpace paint on a high-refresh display. One reactive
  // update per animation frame keeps virtualization and sticky-header work
  // aligned with what the browser can actually show.
  scrollFrame = window.requestAnimationFrame(() => {
    scrollFrame = null;
    scrollTop.value = pendingScrollTop;
    // Wheel scrolling moves sections beneath a resting pointer.
    refreshHoveredSection();
    reportViewportStart();
    if (el.scrollTop < LOAD_MORE_THRESHOLD_PX) emit('loadPrevious');
    maybeLoadMore();
  });
}

/** The Mail tab tapped again: back to the newest mail. */
function scrollToTop() {
  const el = scrollerRef.value;
  if (!el) return;
  const reduce = typeof window.matchMedia === 'function'
    && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  if (typeof el.scrollTo === 'function') el.scrollTo({ top: 0, behavior: reduce ? 'auto' : 'smooth' });
  else el.scrollTop = 0;
}
onBeforeUnmount(registerListScrollTop(scrollToTop));

function targetKeysForItem(item: ThreadListEntry): string[] {
  if (item.kind === 'folder-row') {
    return [
      ...(topicsCardVisible.value ? ['topics'] : []),
      ...item.folders.map((folder) => `bucket:${folder.id}`),
    ];
  }
  if (item.kind === 'priority-card') {
    return [
      ...item.threads.map((thread) => `thread:${thread.id}`),
      ...(item.hiddenCount > 0 ? [`bucket:${item.bucket.id}`] : []),
    ];
  }
  if (item.kind === 'bucket') return [`bucket:${item.bucket.id}`];
  if (item.kind === 'group') return [`group:${item.group.id}`];
  if (item.kind === 'new-sender-stack') {
    return [
      `new-senders:${item.stack.id}`,
      ...visibleNewSenders(item.stack, Boolean(props.newSendersExpanded)).map((sender) => `new-sender:${sender.id}`),
    ];
  }
  if (item.kind === 'thread') return [`thread:${item.thread.id}`];
  return [];
}

async function revealFocusedTarget() {
  if (!props.keyboardNavigationActive || !props.focusedTargetKey) return;
  const el = scrollerRef.value;
  if (!el) return;

  const itemIndex = props.items.findIndex((item) =>
    targetKeysForItem(item).includes(props.focusedTargetKey!),
  );
  if (itemIndex < 0) return;

  const focusedEntry = props.items[itemIndex];
  if (!focusedEntry) return;
  const itemTop = itemOffsets.value[itemIndex] ?? 0;
  const itemBottom = itemTop + itemHeight(focusedEntry);
  const visibleTop = el.scrollTop;
  const visibleBottom = visibleTop + el.clientHeight;
  let nextTop = visibleTop;
  if (itemTop < visibleTop) nextTop = itemTop;
  else if (itemBottom > visibleBottom) nextTop = itemBottom - el.clientHeight;

  if (nextTop !== visibleTop) {
    el.scrollTop = Math.max(0, nextTop);
    scrollTop.value = el.scrollTop;
  }

  await nextTick();
  const target = Array.from(el.querySelectorAll<HTMLElement>('[data-list-target-key]'))
    .find((node) => node.dataset.listTargetKey === props.focusedTargetKey);
  target?.focus({ preventScroll: true });
}

watch(
  [() => props.focusedTargetKey, () => props.keyboardNavigationActive],
  () => { void revealFocusedTarget(); },
  { flush: 'post' },
);

/** The first row reaching below `top` and how far `top` sits into it. */
function scrollAnchor(items: readonly ThreadListEntry[], top: number): { id: string; offset: number } | undefined {
  const offsets = layoutsByItems.get(items)?.offsets;
  if (!offsets) {
    let offset = 0;
    for (const item of items) {
      const height = itemHeight(item);
      if (offset + height > top) return { id: item.id, offset: top - offset };
      offset += height;
    }
    return undefined;
  }
  // Binary search over the retained offsets for the last row starting at or
  // above `top`; it holds `top` unless `top` lies past the end of the list.
  let low = 0;
  let high = items.length - 1;
  let found = -1;
  while (low <= high) {
    const mid = (low + high) >> 1;
    if (offsets[mid]! <= top) {
      found = mid;
      low = mid + 1;
    } else {
      high = mid - 1;
    }
  }
  if (found < 0) return undefined;
  const item = items[found]!;
  const offset = offsets[found]!;
  if (offset + itemHeight(item) > top) return { id: item.id, offset: top - offset };
  return undefined;
}

watch(
  // Reference comparison is enough: the store rebuilds this array on every
  // change. A deep watch here walked thousands of thread objects on each
  // mutation just to re-measure the viewport.
  () => props.items,
  async (items, previous) => {
    const el = scrollerRef.value;
    // Capture the actual visible row rather than the overscan start. Its
    // position survives a prepend, a trim, and inserted date headers.
    const top = el?.scrollTop ?? 0;
    const anchor = el ? scrollAnchor(previous, top) : undefined;
    if (el && anchor) {
      const index = items.findIndex((item) => item.id === anchor.id);
      const nextOffset = index < 0 ? undefined : itemOffsets.value[index];
      if (nextOffset !== undefined) {
        const nextTop = nextOffset + anchor.offset;
        el.scrollTop = nextTop;
        scrollTop.value = nextTop;
        pendingScrollTop = nextTop;
      }
    }
    await nextTick();
    refreshViewportHeight();
    reportViewportStart();
    // Fill an initially short viewport. Loaded pages never trigger another
    // request just because trimming left the total height unchanged.
    if (totalHeight.value <= viewportHeight.value) maybeLoadMore();
    await revealFocusedTarget();
  },
);

watch(totalHeight, (next) => {
  const el = scrollerRef.value;
  if (!el) {
    return;
  }

  const maxTop = Math.max(0, next - viewportHeight.value);
  if (el.scrollTop > maxTop) {
    el.scrollTop = maxTop;
    scrollTop.value = maxTop;
  }
});

onMounted(() => {
  if (typeof window.matchMedia === 'function') {
    phoneTypeQuery = window.matchMedia(PHONE_TYPE_QUERY);
    phoneTypeScale.value = phoneTypeQuery.matches;
    phoneTypeQuery.addEventListener('change', onPhoneTypeChange);
  }
  refreshViewportHeight();
  refreshRowInset();
  maybeLoadMore();

  if (typeof ResizeObserver !== 'undefined' && scrollerRef.value) {
    resizeObserver = new ResizeObserver((entries) => {
      refreshViewportHeight();
      refreshRowInset(entries[0]?.borderBoxSize?.[0]?.inlineSize);
      maybeLoadMore();
    });
    resizeObserver.observe(scrollerRef.value);
  }
});

onBeforeUnmount(() => {
  if (loadingFeedbackTimer !== null) {
    window.clearTimeout(loadingFeedbackTimer);
    loadingFeedbackTimer = null;
  }
  if (scrollFrame !== null) {
    window.cancelAnimationFrame(scrollFrame);
    scrollFrame = null;
  }
  resizeObserver?.disconnect();
  resizeObserver = null;
  phoneTypeQuery?.removeEventListener('change', onPhoneTypeChange);
  phoneTypeQuery = null;
});
</script>

<template>
  <div
    ref="scrollerRef"
    class="thread-list-scroller h-full min-h-0 overflow-x-hidden overflow-y-auto bg-list"
    :class="{ 'thread-list--phone': props.phoneLayout }"
    :style="rowHeights"
    role="group"
    :aria-label="$t('thread.list.ariaLabel')"
    @scroll="onScroll"
    @pointermove="onPointerMove"
    @pointerleave="onPointerLeave"
  >
    <div v-if="props.loadPreviousFailed" class="sticky top-0 z-10 h-0 overflow-visible">
      <div class="thread-list-more-failed bg-list" role="alert">
        <span>{{ $t('thread.list.loadPreviousFailed') }}</span>
        <AppButton size="sm" variant="secondary" @click="emit('retryLoadMore')">
          {{ $t('common.retry') }}
        </AppButton>
      </div>
    </div>
    <div
      v-else-if="props.hasPreviousThreads && scrollTop < LOAD_MORE_THRESHOLD_PX"
      class="sticky top-0 z-10 h-0 overflow-visible"
    >
      <div class="flex justify-end px-3 pt-2">
        <AppButton
          data-load-previous
          size="sm"
          variant="secondary"
          :disabled="props.paginationBusy"
          @click="emit('loadPrevious')"
        >
          {{ $t('thread.list.loadPrevious') }}
        </AppButton>
      </div>
    </div>
    <div v-if="props.items.length > 0">
      <div v-if="stickyHeader" class="sticky-header-anchor">
        <div
          class="sticky-header flex h-[var(--date-header-h)] items-end bg-list px-5 pb-0 pt-3"
          :style="{ transform: `translateY(-${stickyHeader.lift}px)` }"
        >
          <SectionHeading :label="stickyHeader.item.label" :count="stickyHeader.item.count > 0 ? stickyHeader.item.count : undefined" class="w-full">
            <template #trailing>
              <AppButton
                v-if="stickyHeader.item.threadIds.length > 0 && !props.allDone?.(stickyHeader.item.threadIds)"
                tabindex="-1"
                class="section-done-button"
                :class="{ 'section-done-button--visible': hoveredSectionId === stickyHeader.item.id }"
                :title="$t('thread.list.checkAllInSection', { label: stickyHeader.item.label })"
                :aria-label="$t('thread.list.checkAllInSection', { label: stickyHeader.item.label })"
                :disabled="props.bulkBusy"
                @click="emit('dateGroupDone', { groupId: stickyHeader.item.id, threadIds: stickyHeader.item.threadIds })"
                variant="ghost"
                size="sm"
              >
                <AppIcon :icon="Check" size="sm" />
                {{ $t('thread.list.checkAll') }}
              </AppButton>
            </template>
          </SectionHeading>
        </div>
      </div>

      <div aria-hidden="true" :style="{ height: `${topSpacerHeight}px` }" />

      <template v-for="segment in visibleSegments" :key="segment.key">
        <div
          v-if="segment.kind === 'threads'"
          role="listbox"
          :aria-label="segment.label"
          aria-multiselectable="true"
        >
          <div
            v-for="item in segment.items"
            :key="item.id"
            class="thread-list-row flex h-[var(--thread-row-h)] items-center px-2"
            role="presentation"
          >
            <ThreadListItem
              class="w-full"
              :thread="item.thread"
              :pos-in-set="threadPosition(item.id)"
              :set-size="threadSetSize(item.id)"
              :active="isActive(item.thread)"
              :selected="isSelected(item.thread)"
              :keyboard-focused="props.keyboardNavigationActive && props.focusedTargetKey === `thread:${item.thread.id}`"
              :selection-mode="props.selectedThreadIds.length > 0"
              :data-list-target-key="`thread:${item.thread.id}`"
              @activate="emit('activate', $event)"
              @check="emit('check', $event)"
            />
          </div>
        </div>

        <template v-else>
          <template v-for="item in segment.items" :key="item.id">
            <ThreadListFolderSection
              v-if="item.kind === 'folder-row'"
              :style="{ height: `${itemHeight(item)}px` }"
              :folders="item.folders"
              :topics="props.topics"
              :topics-visible="topicsCardVisible"
              :preview-limit="folderPreviewLimit"
              :keyboard-navigation-active="props.keyboardNavigationActive"
              :focused-target-key="props.focusedTargetKey"
              @open-topics="emit('openTopics')"
              @create-topic="emit('createTopic')"
              @open-bucket="emit('openBucket', $event)"
            />

            <!-- No card: a group header in amber, then ordinary rows. The open
                 row's sheet is then the only surface in the group. -->
            <section
              v-else-if="item.kind === 'priority-card'"
              class="priority-group bg-list pb-2 pt-1"
              :style="{ height: `${itemHeight(item)}px`, '--card-header-h': `${priorityRowHeight}px` }"
              :aria-label="$t('thread.bucket.priority')"
            >
              <CardButton
                class="priority-group__header group/priority mx-2 flex h-[var(--card-header-h)] w-[calc(100%-16px)] cursor-pointer items-center gap-1.5 rounded-lg border-0 bg-transparent px-3 text-left"
                :title="$t('thread.list.showAllPriority')"
                @click="emit('openBucket', item.bucket.id)"
              >
                <AppIcon :icon="Zap" size="lg" class="priority-group__bolt shrink-0" />
                <h3 class="priority-group__title m-0 text-sm font-strong tracking-[0.01em]">{{ item.bucket.label }}</h3>
                <span class="pt-px text-2xs font-semibold text-tertiary tabular-nums">{{ item.bucket.count }}</span>
                <AppIcon :icon="ChevronRight" size="sm" class="shrink-0 text-tertiary" />
              </CardButton>

              <div role="listbox" :aria-label="item.bucket.label" aria-multiselectable="true">
                <div
                  v-for="(thread, index) in item.threads"
                  :key="thread.id"
                  class="thread-list-row flex h-[var(--thread-row-h)] items-center px-2"
                  role="presentation"
                >
                  <ThreadListItem
                    class="w-full"
                    :thread="thread"
                    :pos-in-set="index + 1"
                    :set-size="item.threads.length"
                    :active="isActive(thread)"
                    :selected="isSelected(thread)"
                    :keyboard-focused="props.keyboardNavigationActive && props.focusedTargetKey === `thread:${thread.id}`"
                    :selection-mode="props.selectedThreadIds.length > 0"
                    :data-list-target-key="`thread:${thread.id}`"
                    @activate="emit('activate', $event)"
                    @check="emit('check', $event)"
                  />
                </div>
              </div>

              <CardButton
                v-if="item.hiddenCount > 0"
                class="priority-group__more relative mx-2 flex h-[var(--card-header-h)] w-[calc(100%-16px)] cursor-pointer items-center gap-1.5 rounded-lg border-0 bg-transparent text-xs font-semibold"
                :class="{ 'list-target--keyboard-focused': props.keyboardNavigationActive && props.focusedTargetKey === `bucket:${item.bucket.id}` }"
                :data-list-target-key="`bucket:${item.bucket.id}`"
                :title="$t('thread.list.showAllPriority')"
                @click="emit('openBucket', item.bucket.id)"
              >
                {{ $t(props.phoneLayout ? 'thread.list.morePriorityRow' : 'thread.list.morePriority', { count: item.hiddenCount }) }}
                <AppIcon :icon="ChevronRight" v-if="props.phoneLayout" size="sm" class="shrink-0" />
              </CardButton>
            </section>

            <div
              v-else-if="item.kind === 'date-header'"
              class="flex h-[var(--date-header-h)] items-end bg-list px-5 pb-0 pt-3"
            >
              <SectionHeading :label="item.label" :count="item.count > 0 ? item.count : undefined" class="w-full">
                <template #trailing>
                  <AppButton
                    v-if="item.threadIds.length > 0 && !props.allDone?.(item.threadIds)"
                    class="section-done-button"
                    :class="{ 'section-done-button--visible': hoveredSectionId === item.id }"
                    :title="$t('thread.list.checkAllInSection', { label: item.label })"
                    :aria-label="$t('thread.list.checkAllInSection', { label: item.label })"
                    :disabled="props.bulkBusy"
                    @click="emit('dateGroupDone', { groupId: item.id, threadIds: item.threadIds })"
                    variant="ghost"
                    size="sm"
                  >
                    <AppIcon :icon="Check" size="sm" />
                    {{ $t('thread.list.checkAll') }}
                  </AppButton>
                </template>
              </SectionHeading>
            </div>

            <div v-else-if="item.kind === 'new-sender-stack'" :style="{ height: `${itemHeight(item)}px` }">
              <ThreadListNewSenders
                class="h-full"
                :stack="item.stack"
                :expanded="Boolean(props.newSendersExpanded)"
                :setup-complete="props.senderReviewSetupComplete"
                :compact="phoneTypeScale"
                :keyboard-navigation-active="props.keyboardNavigationActive"
                :focused-target-key="props.focusedTargetKey"
                @toggle="emit('toggleNewSenders')"
                @open-all="emit('openNewSenders')"
                @accept-existing="emit('acceptExistingSenders')"
                @accept-domain="emit('acceptDomain', $event)"
                @sender-action="emit('newSenderAction', $event)"
                @activate-sender="activateSender"
              />
            </div>

            <ThreadListBucketRow
              v-else-if="item.kind === 'bucket'"
              :bucket="item.bucket"
              :keyboard-focused="props.keyboardNavigationActive && props.focusedTargetKey === `bucket:${item.bucket.id}`"
              :all-done="props.allDone"
              @open="emit('openBucket', item.bucket.id)"
              @action="emit('bucketAction', $event)"
            />

            <ThreadGroupCard
              v-else-if="item.kind === 'group'"
              :group="item.group"
              :busy="props.bulkBusy"
              :target-key="`group:${item.group.id}`"
              :keyboard-focused="props.keyboardNavigationActive && props.focusedTargetKey === `group:${item.group.id}`"
              @open="emit('openGroup', $event)"
              @done="emit('groupDone', $event)"
            />
          </template>
        </template>
      </template>

      <div aria-hidden="true" :style="{ height: `calc(${bottomSpacerHeight}px + var(--satchel-safe-area-bottom, 0px))` }" />
      <div v-if="props.loadMoreFailed && !props.loadPreviousFailed" class="thread-list-more-failed" role="alert">
        <span>{{ $t('thread.list.loadMoreFailed') }}</span>
        <AppButton size="sm" variant="secondary" @click="emit('retryLoadMore')">
          {{ $t('common.retry') }}
        </AppButton>
      </div>
    </div>

    <!-- A failed load leaves the array empty. Without this branch the empty
         state would claim the mailbox is empty, which is a different sentence. -->
    <ErrorState
      v-else-if="props.error"
      :title="$t('thread.list.loadFailed')"
      :detail="backendErrorLabel(props.error)"
      :busy="props.loading"
      @retry="emit('retry')"
    />

    <div
      v-else-if="props.loading && !showLoadingFeedback"
      class="mail-list-loading-reserve"
      aria-busy="true"
      :aria-label="$t('thread.list.loading')"
    />

    <div v-else-if="props.loading" class="mail-list-skeleton" role="status" :aria-label="$t('thread.list.loading')">
      <SkeletonRow :count="6" height="84px" />
    </div>

    <!-- Ordered after the failure and before the empty state on purpose: mail
         that is still on its way is neither a fault nor an empty mailbox. -->
    <div
      v-else-if="backfillRunning"
      class="mail-list-backfill"
      role="status"
      aria-busy="true"
    >
      <p class="mail-list-backfill__label">{{ backfillLabel }}</p>
      <SkeletonRow :count="4" height="84px" />
    </div>

    <template v-else>
      <slot name="empty">
        <EmptyState :title="emptyLabel" />
      </slot>
    </template>
  </div>
</template>

<style scoped>
.mail-list-backfill {
  display: flex;
  flex-direction: column;
  min-height: 200px;
}

.mail-list-backfill__label {
  margin: 0;
  padding: var(--space-lg) var(--space-lg) 0;
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
}

.thread-list-scroller {
  container-type: inline-size;
  scrollbar-gutter: stable;
}

@media (max-width: 1020px) {
  .thread-list-scroller {
    padding-bottom: calc(3 * var(--space-2xl) + env(safe-area-inset-bottom, 0px));
  }
}

/* Priority is a group, not a card: the amber stays on the bolt and the label,
   the rows sit on the pane like every other mail. A full-card wash read as a
   warning surface in the dark theme and nested the open row's sheet inside a
   second one. The label takes the soft amber — the fill amber is 3.2:1 on
   paper. */
.priority-group__header {
  transition: background-color var(--duration-fast) var(--ease-out);
}

.priority-group__bolt {
  color: var(--accent-amber);
}

.priority-group__title {
  color: var(--accent-amber-soft);
}

/* Lines up with the text column of the rows: 12px inset, 36px avatar, 12px gap. */
.priority-group__more {
  padding-inline-start: 60px;
  color: var(--text-tertiary);
  transition: background-color var(--duration-fast) var(--ease-out), color var(--duration-fast) var(--ease-out);
}

/* The phone's "N more priority emails": a row of its own in the priority ink,
   not a caption under the last mail. */
.thread-list--phone .priority-group__more {
  color: var(--accent-amber-soft);
  font-size: var(--font-size-sm);
}

.mail-list-skeleton {
  min-height: 100%;
  overflow: hidden;
}

.mail-list-loading-reserve {
  min-height: 100%;
}

/* The row content exits first; then its reserved virtual-list slot closes.
   Keeping both phases in one timeline avoids the abrupt 92px jump that used
   to make checking off a mail look like a rendering failure. */
.thread-list-row {
  overflow: hidden;
}

.thread-list-row:has(.thread-row--leaving) {
  pointer-events: none;
  animation: thread-list-row-collapse var(--duration-slow) cubic-bezier(0.32, 0, 0.15, 1) forwards;
}

@keyframes thread-list-row-collapse {
  0%, 42% {
    height: var(--thread-row-h);
    padding-block: 0;
  }
  100% {
    height: 0;
    padding-block: 0;
  }
}

.sticky-header-anchor {
  position: sticky;
  top: 0;
  z-index: 30;
  height: 0;
}

.sticky-header {
  box-shadow: 0 10px 18px -14px rgba(0, 0, 0, 0.55);
}

.section-done-button {
  opacity: 0;
  pointer-events: none;
  transition: opacity var(--duration-fast) var(--ease-out);
}

.section-done-button--visible,
.section-done-button:focus-visible {
  opacity: 1;
  pointer-events: auto;
}

@media (prefers-reduced-motion: reduce) {
  .thread-list-row:has(.thread-row--leaving) {
    animation: none;
  }
}

.thread-list-more-failed {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: var(--space-md);
  padding: var(--space-lg) var(--space-xl);
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
}

/* Rows answer a hovering pointer only: a tap left WebKit's :hover on the row
   under the finger, and "+3 more" stayed lit after the composer closed. */
@media (hover: hover) {
  .priority-group__header:hover {
    background: var(--bg-hover);
  }

  .priority-group__more:hover {
    background: var(--bg-hover);
    color: var(--text-primary);
  }
}
</style>

<style scoped src="./threadListTarget.css"></style>
