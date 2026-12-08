import { READER_BODY_ATTRIBUTE } from '@/utils/mailFrameSelection';

/*
 * Find in the open conversation.
 *
 * The mail iframe is sandboxed without `allow-scripts` but keeps
 * `allow-same-origin`, so the parent reads and paints its document directly;
 * nothing runs inside the frame and its CSP stays as it is. Matches are painted
 * with the CSS Custom Highlight API. Where a webview lacks it, the current
 * match is selected instead and the others stay unmarked.
 */

export interface FindHit {
  range: Range;
  /** The message whose body holds the match; null outside a message. */
  messageId: string | null;
  /** The attachment whose file name holds the match. */
  attachmentId: string | null;
  /** The mail frame the range lives in; null for text in the app's own document. */
  frame: HTMLIFrameElement | null;
}

export interface FindResult {
  hits: FindHit[];
  /** The search stopped at `MAX_HITS`. */
  capped: boolean;
}

export const MAX_HITS = 1000;
/** Marks an expanded quoted part of a message, searched like its body. */
export const READER_QUOTE_ATTRIBUTE = 'data-reader-quote';
/** An attachment's file name; its value is the attachment id. */
const ATTACHMENT_NAME_ATTRIBUTE = 'data-reader-attachment';
const HIGHLIGHT_ALL = 'satchel-find';
const HIGHLIGHT_CURRENT = 'satchel-find-current';
const FRAME_STYLE_ID = 'satchel-find-style';

/**
 * The marks' colours for a mail frame, from the app's tokens (the frame has none
 * of its own). Opaque pairs that carry their own contrast, whatever the mail's
 * canvas is: a translucent wash vanishes on white mail in the dark theme.
 */
function frameStyle(): string {
  const root = getComputedStyle(document.documentElement);
  const pick = (name: string, fallback: string) => root.getPropertyValue(name).trim() || fallback;
  return `
::highlight(${HIGHLIGHT_ALL}) { background-color: ${pick('--find-frame-match-bg', 'Mark')}; color: ${pick('--find-frame-match-fg', 'MarkText')}; }
::highlight(${HIGHLIGHT_CURRENT}) { background-color: ${pick('--find-frame-current-bg', 'Highlight')}; color: ${pick('--find-frame-current-fg', 'HighlightText')}; }
`;
}

const SKIPPED = new Set(['STYLE', 'SCRIPT', 'NOSCRIPT', 'TEMPLATE', 'HEAD', 'TITLE']);
const BLOCK = /^(P|DIV|LI|TR|TD|TH|BLOCKQUOTE|PRE|H[1-6]|UL|OL|TABLE|SECTION|ARTICLE|HEADER|FOOTER|BR|HR)$/;

interface TextRoot {
  root: Node;
  frame: HTMLIFrameElement | null;
  messageId: string | null;
  attachmentId: string | null;
}

/** Each message body's own text, the document of every mail frame in it, and its file names. */
function textRoots(container: ParentNode): TextRoot[] {
  const roots: TextRoot[] = [];
  // Quoted history sits beside its message's body, in reading order once expanded.
  const selector = `[${READER_BODY_ATTRIBUTE}], [${READER_QUOTE_ATTRIBUTE}], [${ATTACHMENT_NAME_ATTRIBUTE}]`;
  for (const body of container.querySelectorAll(selector)) {
    const messageId = body.closest<HTMLElement>('[data-thread-message-id]')?.dataset.threadMessageId ?? null;
    const attachmentId = body.getAttribute(ATTACHMENT_NAME_ATTRIBUTE);
    roots.push({ root: body, frame: null, messageId, attachmentId });
    for (const frame of body.querySelectorAll<HTMLIFrameElement>('iframe.satchel-email-document')) {
      const doc = frame.contentDocument;
      // The frame's own document cannot tell that the frame itself is hidden.
      if (doc?.body && frame.checkVisibility?.() !== false) roots.push({ root: doc.body, frame, messageId, attachmentId });
    }
  }
  return roots;
}

function blockOf(node: Node, root: Node): Node {
  let el: Element | null = node.parentElement;
  while (el && el !== root && !BLOCK.test(el.tagName)) el = el.parentElement;
  return el ?? root;
}

function fold(text: string): string {
  const lower = text.toLocaleLowerCase();
  // A fold that changes the length would shift every offset after it.
  return lower.length === text.length ? lower : text;
}

interface Segment {
  node: Text;
  start: number;
  end: number;
}

/**
 * All text of `root` as one string, so a match may cross inline elements, not blocks.
 * With `live`, text the page does not show (display:none, a closed details, a
 * hidden pane) is left out; a parsed document has no layout to ask.
 */
function collectText(root: Node, live = true): { text: string; segments: Segment[] } {
  const doc = root.ownerDocument ?? (root as Document);
  const shown = new Map<Element, boolean>();
  const isShown = (el: Element): boolean => {
    let value = shown.get(el);
    if (value === undefined) {
      const check = (el as Element & { checkVisibility?: (options?: object) => boolean }).checkVisibility;
      value = live && check ? check.call(el, { visibilityProperty: true }) : !(el as HTMLElement).style?.display?.startsWith('none');
      shown.set(el, value);
    }
    return value;
  };
  const walker = doc.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
    acceptNode(node) {
      for (let el = node.parentElement; el && el !== root; el = el.parentElement) {
        if (SKIPPED.has(el.tagName) || el.hasAttribute('hidden') || el.getAttribute('aria-hidden') === 'true') {
          return NodeFilter.FILTER_REJECT;
        }
        // A parsed document has no layout; an inline `display: none` on any ancestor is all it can tell.
        if (!live && (el as HTMLElement).style?.display?.startsWith('none')) return NodeFilter.FILTER_REJECT;
      }
      const parent = node.parentElement;
      return parent && !isShown(parent) ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT;
    },
  });
  const segments: Segment[] = [];
  let text = '';
  let previousBlock: Node | null = null;
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const block = blockOf(node, root);
    if (previousBlock && block !== previousBlock) text += '\n';
    previousBlock = block;
    const data = (node as Text).data;
    segments.push({ node: node as Text, start: text.length, end: text.length + data.length });
    text += data;
  }
  return { text, segments };
}

function locate(segments: Segment[], offset: number, from: number, atEnd: boolean): number {
  for (let i = from; i < segments.length; i++) {
    const segment = segments[i]!;
    if (atEnd ? offset <= segment.end : offset < segment.end) return i;
  }
  return segments.length - 1;
}

/** Matches of `needle` in a message's source, counted the way `rangesIn` finds them on screen. */
export function countMatches(source: { html?: string | null; text: string }, query: string): number {
  const needle = fold(query.trim());
  if (!needle) return 0;
  let text = source.text;
  if (source.html) {
    const doc = new DOMParser().parseFromString(source.html, 'text/html');
    text = collectText(doc.body, false).text;
  }
  const haystack = fold(text);
  let count = 0;
  for (let at = haystack.indexOf(needle); at >= 0; at = haystack.indexOf(needle, at + needle.length)) count++;
  return count;
}

function rangesIn(root: Node, needle: string, limit: number): Range[] {
  const { text, segments } = collectText(root);
  if (segments.length === 0) return [];
  const doc = root.ownerDocument ?? (root as Document);
  const haystack = fold(text);
  const ranges: Range[] = [];
  let cursor = 0;
  let segment = 0;
  for (let at = haystack.indexOf(needle); at >= 0 && ranges.length < limit; at = haystack.indexOf(needle, cursor)) {
    const end = at + needle.length;
    cursor = end;
    segment = locate(segments, at, segment, false);
    const first = segments[segment]!;
    // A match starting on the separator between two blocks belongs to the next text.
    if (at < first.start) continue;
    const last = segments[locate(segments, end, segment, true)]!;
    const range = doc.createRange();
    range.setStart(first.node, at - first.start);
    range.setEnd(last.node, Math.min(end, last.end) - last.start);
    ranges.push(range);
  }
  return ranges;
}

/** Every match of `query` in the reader, in reading order. */
export function findInReader(container: ParentNode, query: string): FindResult {
  const needle = fold(query.trim());
  if (!needle) return { hits: [], capped: false };
  const hits: FindHit[] = [];
  for (const { root, frame, messageId, attachmentId } of textRoots(container)) {
    for (const range of rangesIn(root, needle, MAX_HITS - hits.length)) hits.push({ range, frame, messageId, attachmentId });
    if (hits.length >= MAX_HITS) break;
  }
  return { hits, capped: hits.length >= MAX_HITS };
}

interface HighlightRegistry {
  set: (name: string, highlight: unknown) => void;
  delete: (name: string) => void;
}

function highlightApi(win: Window | null | undefined): { registry: HighlightRegistry; Highlight: new (...ranges: Range[]) => unknown } | null {
  const scope = win as (Window & { CSS?: { highlights?: HighlightRegistry }; Highlight?: new (...ranges: Range[]) => unknown }) | null | undefined;
  const registry = scope?.CSS?.highlights;
  return registry && scope?.Highlight ? { registry, Highlight: scope.Highlight } : null;
}

function windowOf(hit: FindHit): Window | null {
  return hit.frame ? hit.frame.contentWindow : hit.range.startContainer.ownerDocument?.defaultView ?? null;
}

/** Windows whose selection holds the current match because they cannot paint highlights. */
const selecting = new WeakMap<Window, Range>();

/** Removes the marks from every window `paintHits` touched. */
export function clearHits(windows: Iterable<Window>) {
  for (const win of windows) {
    const api = highlightApi(win);
    api?.registry.delete(HIGHLIGHT_ALL);
    api?.registry.delete(HIGHLIGHT_CURRENT);
    const installed = selecting.get(win);
    if (installed) {
      selecting.delete(win);
      // Only if the selection is still the one Find made; the reader may have selected text since.
      const selection = win.getSelection();
      const held = selection?.rangeCount ? selection.getRangeAt(0) : null;
      if (held && (held === installed || (held.startContainer === installed.startContainer
        && held.startOffset === installed.startOffset
        && held.endContainer === installed.endContainer
        && held.endOffset === installed.endOffset))) selection?.removeAllRanges();
    }
  }
}

function ensureFrameStyle(doc: Document) {
  let style = doc.getElementById(FRAME_STYLE_ID);
  if (!style) {
    style = doc.createElement('style');
    style.id = FRAME_STYLE_ID;
    doc.head.append(style);
  }
  const css = frameStyle();
  if (style.textContent !== css) style.textContent = css;
}

/**
 * Marks every hit and the current one apart. Returns the windows it painted
 * into so the caller can clear them. Without the Highlight API the current
 * match is selected, which every webview paints.
 */
export function paintHits(hits: readonly FindHit[], current: number, previous: Iterable<Window> = []): Set<Window> {
  clearHits(previous);
  const painted = new Set<Window>();
  const byWindow = new Map<Window, FindHit[]>();
  for (const hit of hits) {
    const win = windowOf(hit);
    if (!win) continue;
    const list = byWindow.get(win) ?? [];
    list.push(hit);
    byWindow.set(win, list);
  }
  const currentHit = hits[current];
  let supported = false;
  for (const [win, list] of byWindow) {
    const api = highlightApi(win);
    if (!api) continue;
    supported = true;
    if (list[0]!.frame?.contentDocument) ensureFrameStyle(list[0]!.frame.contentDocument);
    api.registry.set(HIGHLIGHT_ALL, new api.Highlight(...list.map((hit) => hit.range)));
    if (currentHit && list.includes(currentHit)) {
      api.registry.set(HIGHLIGHT_CURRENT, new api.Highlight(currentHit.range));
    }
    painted.add(win);
  }
  if (!supported && currentHit) {
    const win = windowOf(currentHit);
    const selection = win?.getSelection();
    if (win && selection) {
      selection.removeAllRanges();
      selection.addRange(currentHit.range);
      selecting.set(win, currentHit.range);
      painted.add(win);
    }
  }
  return painted;
}

function scrollParent(el: HTMLElement): HTMLElement | null {
  for (let parent = el.parentElement; parent; parent = parent.parentElement) {
    const overflow = getComputedStyle(parent).overflowY;
    if ((overflow === 'auto' || overflow === 'scroll') && parent.scrollHeight > parent.clientHeight) return parent;
  }
  return null;
}

/** Same as `revealHit` for a whole element, such as an attachment card. */
export function revealElement(element: Element) {
  const range = element.ownerDocument.createRange();
  range.selectNode(element);
  revealHit({ range, frame: null, messageId: null, attachmentId: null });
}

/** Brings the match itself to the middle of the reader's scroll area unless it is already comfortably in view. */
export function revealHit(hit: FindHit) {
  const anchor = hit.frame ?? hit.range.startContainer.parentElement;
  if (!anchor) return;
  // The match's own box, not its element's: a plain-text body is one tall element.
  if (typeof hit.range.getBoundingClientRect !== 'function') {
    anchor.scrollIntoView?.({ block: 'center', inline: 'nearest' });
    return;
  }
  const scroller = scrollParent(anchor);
  if (!scroller) return;
  const box = hit.range.getBoundingClientRect();
  const offset = hit.frame?.getBoundingClientRect().top ?? 0;
  const area = scroller.getBoundingClientRect();
  const y = offset + box.top;
  const margin = area.height * 0.15;
  if (y >= area.top + margin && y + box.height <= area.bottom - margin) return;
  scroller.scrollTop += y - (area.top + area.height / 2);
}
