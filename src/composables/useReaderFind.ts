import { computed, onBeforeUnmount, ref, shallowRef, watch, type Ref } from 'vue';
import { clearHits, countMatches, findInReader, MAX_HITS, paintHits, revealElement, revealHit, type FindHit } from '@/utils/readerFind';

export interface FindAttachment {
  id: string;
  name: string;
  /** The message's server generation: text read under another one is not this file's. */
  generation?: number | null;
  /**
   * Reads the file's text; absent when only the name is searched. `null` when
   * that takes a download the user has not asked for.
   */
  read?: (download: boolean) => Promise<string | null>;
}

const textKey = (file: FindAttachment) => `${file.id}@${file.generation ?? ''}`;

/** What a message's source says, independent of whether it is mounted. */
export interface FindMessageText {
  id: string;
  html?: string | null;
  text: string;
  attachments?: readonly FindAttachment[];
}

export interface FindSource {
  /** Every message of the conversation in reading order, folded ones included. */
  messages: () => Promise<readonly FindMessageText[]>;
  /** Unfolds the message and its quoted history so its text is on the page. */
  reveal: (messageId: string) => Promise<void>;
}

/**
 * One match: the nth in a message's text, or the nth on the page without a
 * source. An attachment is one stop, however often its name or text matches.
 */
interface Entry {
  messageId: string | null;
  occurrence: number;
  attachment?: FindAttachment;
}

function sameEntry(a: Entry, b: Entry): boolean {
  return a.messageId === b.messageId && a.occurrence === b.occurrence && a.attachment?.id === b.attachment?.id;
}

/** How long the query has to rest before files are read. */
const READ_AFTER_MS = 400;

/**
 * Find-in-conversation state for one reader. `root` holds the message bodies.
 *
 * With a `source` the matches are counted in the messages' own text, so folded
 * and not yet mounted messages count too; stepping to one unfolds it and the
 * mark is painted there. The search runs again when the reader's DOM changes
 * (a message unfolds, a frame finishes loading) so marks never point into
 * replaced documents.
 */
export function useReaderFind(root: Ref<HTMLElement | null>, source?: FindSource) {
  const isOpen = ref(false);
  const query = ref('');
  const entries = shallowRef<readonly Entry[]>([]);
  const index = ref(0);
  const capped = ref(false);
  let domHits: readonly FindHit[] = [];
  let painted = new Set<Window>();
  let texts: readonly FindMessageText[] | null = null;
  let observer: MutationObserver | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let run = 0;
  /** Messages already asked to unfold for the current match; a refresh must not ask again. */
  let revealed = new Set<string>();
  /** Messages unfolded in full: what the page shows for them is their count, not their source's. */
  let settled = new Set<string>();
  let epoch = 0;
  let inflight: Promise<void> | null = null;
  let dirty = false;
  /** Attachment texts by `textKey` until `forgetFiles`, so each file is read once; '' while loading or after a failure. */
  let fileTexts = new Map<string, string>();
  /** Files that need a download, and those the user then asked for. */
  let withheld = new Set<string>();
  let requested = new Set<string>();
  let settling: ReturnType<typeof setTimeout> | null = null;
  /** Large files not yet asked for, and asked-for ones not yet searched. */
  const largerWaiting = ref(0);
  const largerPending = ref(0);
  let markedCard: Element | null = null;

  const count = computed(() => entries.value.length);
  /** The file holding the current match, when it is not in a message's text. */
  const attachmentName = computed(() => entries.value[index.value]?.attachment?.name ?? null);

  function domFor(entry: Entry | undefined): FindHit | undefined {
    if (!entry) return undefined;
    if (entry.attachment) return domHits.find((hit) => hit.attachmentId === entry.attachment!.id);
    if (entry.messageId === null) return domHits.filter((hit) => !hit.attachmentId)[entry.occurrence];
    return domHits.filter((hit) => hit.messageId === entry.messageId && !hit.attachmentId)[entry.occurrence];
  }

  function cardFor(entry: Entry | undefined): Element | null {
    const id = entry?.attachment?.id;
    if (!id) return null;
    return root.value?.querySelector(`[data-reader-attachment-card="${CSS.escape(id)}"]`) ?? null;
  }

  function onPage(entry: Entry): boolean {
    return entry.attachment ? cardFor(entry) !== null : domFor(entry) !== undefined;
  }

  function markCard(card: Element | null) {
    if (markedCard !== card) markedCard?.removeAttribute('data-find-current');
    card?.setAttribute('data-find-current', '');
    markedCard = card;
  }

  function attachmentMatches(file: FindAttachment): boolean {
    return countMatches({ text: file.name }, query.value) > 0
      || countMatches({ text: fileTexts.get(textKey(file)) ?? '' }, query.value) > 0;
  }

  let reading: string | null = null;

  function files(): FindAttachment[] {
    return (texts ?? []).flatMap((message) => message.attachments ?? []);
  }

  function countLarger() {
    const keys = files().filter((file) => file.read).map(textKey).filter((key) => withheld.has(key));
    largerWaiting.value = keys.filter((key) => !requested.has(key)).length;
    largerPending.value = keys.filter((key) => requested.has(key) && (!fileTexts.has(key) || reading === key)).length;
  }

  /** Reads attachment texts one at a time, marking matches as they arrive. */
  async function readAttachments() {
    if (reading !== null) return;
    try {
      while (query.value.trim()) {
        const file = files().find((candidate) => candidate.read && !fileTexts.has(textKey(candidate))
          && (!withheld.has(textKey(candidate)) || requested.has(textKey(candidate))));
        if (!file) return;
        const session = fileTexts;
        const key = textKey(file);
        const asked = requested.has(key);
        reading = key;
        session.set(key, '');
        countLarger();
        try {
          const text = await file.read!(asked);
          if (text === null) {
            session.delete(key);
            withheld.add(key);
          } else {
            session.set(key, text);
          }
        } catch {
          // Offline or gone: the name is still searched. A file asked for is offered again.
          if (asked) {
            session.delete(key);
            requested.delete(key);
          }
        }
        reading = null;
        countLarger();
        if (session === fileTexts && countMatches({ text: session.get(key) ?? '' }, query.value) > 0) scheduleRefresh();
      }
    } finally {
      reading = null;
    }
  }

  function readWhenSettled() {
    if (settling !== null) clearTimeout(settling);
    settling = setTimeout(() => {
      settling = null;
      if (isOpen.value) void readAttachments();
    }, READ_AFTER_MS);
  }

  function searchLarger() {
    for (const key of files().map(textKey)) if (withheld.has(key)) requested.add(key);
    countLarger();
    void readAttachments();
  }

  /** Another conversation: its files are read afresh. */
  function forgetFiles() {
    fileTexts = new Map();
    withheld = new Set();
    requested = new Set();
  }

  /** Per message the larger of what its source holds and what is on screen, so every mark can be stepped to. */
  function buildEntries(): { list: Entry[]; capped: boolean } {
    const list: Entry[] = [];
    if (!source || !texts) {
      domHits.filter((hit) => !hit.attachmentId).forEach((_hit, occurrence) => list.push({ messageId: null, occurrence }));
      return { list, capped: list.length >= MAX_HITS };
    }
    const onScreen = new Map<string | null, number>();
    for (const hit of domHits) {
      if (!hit.attachmentId) onScreen.set(hit.messageId, (onScreen.get(hit.messageId) ?? 0) + 1);
    }
    let isCapped = false;
    const known = new Set<string | null>();
    for (const message of texts) {
      known.add(message.id);
      const shown = onScreen.get(message.id) ?? 0;
      // Source text can hold what the page never shows (hidden by a stylesheet); once the message is open, trust the page.
      const total = settled.has(message.id) ? shown : Math.max(countMatches(message, query.value), shown);
      for (let occurrence = 0; occurrence < total; occurrence++) {
        if (list.length >= MAX_HITS) { isCapped = true; break; }
        list.push({ messageId: message.id, occurrence });
      }
      for (const attachment of message.attachments ?? []) {
        if (isCapped || !attachmentMatches(attachment)) continue;
        if (list.length >= MAX_HITS) isCapped = true;
        else list.push({ messageId: message.id, occurrence: 0, attachment });
      }
      if (isCapped) break;
    }
    // Text on the page that no message owns (a plugin panel) still counts.
    for (const [id, total] of onScreen) {
      if (known.has(id) || id !== null) continue;
      for (let occurrence = 0; occurrence < total && list.length < MAX_HITS; occurrence++) list.push({ messageId: id, occurrence });
    }
    return { list, capped: isCapped };
  }

  /** The match last scrolled to, so a refresh scrolls only once the match is first on the page. */
  let scrolledFor = '';

  function paint(scroll: boolean) {
    const entry = entries.value[index.value];
    const current = domFor(entry);
    painted = paintHits(domHits, current ? domHits.indexOf(current) : -1, painted);
    const card = cardFor(entry);
    markCard(card);
    if (!entry || (!current && !card)) return;
    const key = `${entry.messageId}:${entry.attachment?.id ?? entry.occurrence}:${query.value}`;
    if (scroll || scrolledFor !== key) {
      scrolledFor = key;
      if (current && !card) revealHit(current);
      else if (card) revealElement(card);
    }
  }

  /** Brings the current match's message into the page, once, then paints it. */
  async function unfoldCurrent(token: number) {
    const entry = entries.value[index.value];
    if (!source || !entry?.messageId || onPage(entry) || revealed.has(entry.messageId)) return;
    revealed.add(entry.messageId);
    await source.reveal(entry.messageId);
    if (token !== run || !isOpen.value || !root.value) return;
    domHits = findInReader(root.value, query.value).hits;
    settled.add(entry.messageId);
    // Reconcile the count with what the opened message really shows.
    const built = buildEntries();
    entries.value = built.list;
    capped.value = built.capped;
    const kept = built.list.findIndex((candidate) => sameEntry(candidate, entry));
    index.value = kept >= 0 ? kept : Math.min(index.value, Math.max(0, built.list.length - 1));
    paint(true);
    // The match may have been a phantom: the next one can need its own message opened.
    void unfoldCurrent(token);
  }

  /** One load of the messages' text at a time; a request made meanwhile runs once more afterwards. */
  async function loadTexts(force: boolean) {
    if (!source) return;
    if (inflight) {
      if (force) dirty = true;
      await inflight;
      return;
    }
    if (texts && !force) return;
    const mine = epoch;
    inflight = (async () => {
      do {
        dirty = false;
        try {
          const loaded = await source.messages();
          if (mine === epoch) texts = loaded;
        } catch {
          if (mine === epoch) texts = texts ?? [];
        }
      } while (dirty && mine === epoch);
    })().finally(() => { inflight = null; });
    await inflight;
  }

  /** `keepPlace` holds the current match across a refresh the user did not ask for. */
  async function search(keepPlace = false, reload = false) {
    const container = root.value;
    if (!isOpen.value || !container) return;
    const token = ++run;
    if (!query.value.trim()) {
      domHits = [];
      entries.value = [];
      index.value = 0;
      capped.value = false;
      paint(false);
      return;
    }
    if (source && (!texts || reload)) {
      await loadTexts(reload);
      if (token !== run || !isOpen.value) return;
    }
    domHits = findInReader(container, query.value).hits;
    const previous = entries.value[index.value];
    const built = buildEntries();
    entries.value = built.list;
    capped.value = built.capped;
    const same = keepPlace && previous
      ? built.list.findIndex((entry) => sameEntry(entry, previous))
      : -1;
    if (same < 0) {
      revealed = new Set();
      if (!keepPlace) settled = new Set();
    }
    index.value = same >= 0 ? same : 0;
    paint(same < 0);
    countLarger();
    void unfoldCurrent(token);
    if (settling === null) void readAttachments();
  }

  function scheduleRefresh() {
    if (timer !== null) clearTimeout(timer);
    timer = setTimeout(() => {
      timer = null;
      void search(true);
    }, 150);
  }

  function clear() {
    run++;
    clearHits(painted);
    painted = new Set();
    domHits = [];
    entries.value = [];
    index.value = 0;
    capped.value = false;
    texts = null;
    epoch++;
    revealed = new Set();
    settled = new Set();
    scrolledFor = '';
    if (settling !== null) clearTimeout(settling);
    settling = null;
    largerWaiting.value = 0;
    largerPending.value = 0;
    markCard(null);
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
    void search();
  }

  function close() {
    if (!isOpen.value) return;
    isOpen.value = false;
    stopObserving();
    clear();
  }

  function step(delta: 1 | -1) {
    if (entries.value.length === 0) return;
    index.value = (index.value + delta + entries.value.length) % entries.value.length;
    revealed = new Set();
    paint(true);
    void unfoldCurrent(run);
  }

  /** The messages changed (loaded, sent, folded): read their text again. */
  function refreshSource() {
    if (isOpen.value) void search(true, true);
  }

  watch(query, () => {
    if (isOpen.value) readWhenSettled();
    void search();
  });
  onBeforeUnmount(close);

  return {
    isOpen, query, count, index, capped, attachmentName, open, close, next: () => step(1), prev: () => step(-1), refreshSource,
    largerWaiting, largerPending, searchLarger, forgetFiles,
  };
}
