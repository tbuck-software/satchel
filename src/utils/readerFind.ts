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
  /** The mail frame the range lives in; null for text in the app's own document. */
  frame: HTMLIFrameElement | null;
}

export interface FindResult {
  hits: FindHit[];
  /** The search stopped at `MAX_HITS`. */
  capped: boolean;
}

export const MAX_HITS = 1000;
const HIGHLIGHT_ALL = 'satchel-find';
const HIGHLIGHT_CURRENT = 'satchel-find-current';
const FRAME_STYLE_ID = 'satchel-find-style';

// System colours: the frame has no tokens. The app's own document styles the marks in base.css.
const FRAME_STYLE = `
::highlight(${HIGHLIGHT_ALL}) { background-color: Mark; color: MarkText; }
::highlight(${HIGHLIGHT_CURRENT}) { background-color: Highlight; color: HighlightText; }
`;

const SKIPPED = new Set(['STYLE', 'SCRIPT', 'NOSCRIPT', 'TEMPLATE', 'HEAD', 'TITLE']);
const BLOCK = /^(P|DIV|LI|TR|TD|TH|BLOCKQUOTE|PRE|H[1-6]|UL|OL|TABLE|SECTION|ARTICLE|HEADER|FOOTER|BR|HR)$/;

interface TextRoot {
  root: Node;
  frame: HTMLIFrameElement | null;
}

/** Each message body's own text, plus the document of every mail frame in it. */
function textRoots(container: ParentNode): TextRoot[] {
  const roots: TextRoot[] = [];
  for (const body of container.querySelectorAll(`[${READER_BODY_ATTRIBUTE}]`)) {
    roots.push({ root: body, frame: null });
    for (const frame of body.querySelectorAll<HTMLIFrameElement>('iframe.satchel-email-document')) {
      const doc = frame.contentDocument;
      if (doc?.body) roots.push({ root: doc.body, frame });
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

/** All text of `root` as one string, so a match may cross inline elements, not blocks. */
function collectText(root: Node): { text: string; segments: Segment[] } {
  const doc = root.ownerDocument ?? (root as Document);
  const walker = doc.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
    acceptNode(node) {
      for (let el = node.parentElement; el && el !== root; el = el.parentElement) {
        if (SKIPPED.has(el.tagName) || el.hasAttribute('hidden') || el.getAttribute('aria-hidden') === 'true') {
          return NodeFilter.FILTER_REJECT;
        }
      }
      return NodeFilter.FILTER_ACCEPT;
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
  for (const { root, frame } of textRoots(container)) {
    for (const range of rangesIn(root, needle, MAX_HITS - hits.length)) hits.push({ range, frame });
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

/** Removes the marks from every window `paintHits` touched. */
export function clearHits(windows: Iterable<Window>) {
  for (const win of windows) {
    const api = highlightApi(win);
    api?.registry.delete(HIGHLIGHT_ALL);
    api?.registry.delete(HIGHLIGHT_CURRENT);
  }
}

function ensureFrameStyle(doc: Document) {
  if (doc.getElementById(FRAME_STYLE_ID)) return;
  const style = doc.createElement('style');
  style.id = FRAME_STYLE_ID;
  style.textContent = FRAME_STYLE;
  doc.head.append(style);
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
    const selection = (currentHit.frame?.contentDocument ?? currentHit.range.startContainer.ownerDocument)?.getSelection();
    selection?.removeAllRanges();
    selection?.addRange(currentHit.range);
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

/** Brings a hit to the middle of the reader's scroll area unless it is already comfortably in view. */
export function revealHit(hit: FindHit) {
  if (!hit.frame) {
    const target = hit.range.startContainer.parentElement;
    target?.scrollIntoView?.({ block: 'center', inline: 'nearest' });
    return;
  }
  const scroller = scrollParent(hit.frame);
  if (!scroller) return;
  const inFrame = hit.range.getBoundingClientRect();
  const frameTop = hit.frame.getBoundingClientRect().top;
  const area = scroller.getBoundingClientRect();
  const y = frameTop + inFrame.top;
  const margin = area.height * 0.15;
  if (y >= area.top + margin && y + inFrame.height <= area.bottom - margin) return;
  scroller.scrollTop += y - (area.top + area.height / 2);
}
