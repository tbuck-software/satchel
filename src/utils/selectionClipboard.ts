/**
 * What a copy out of the reader puts on the clipboard.
 *
 * The browser's own copy serializes the app around the text: computed
 * colours, the reader's font and canvas, Vue's scoped attributes. Copied
 * from the dark theme, that pasted as near-white text on white paper — in
 * Word, in Pages, and in our own composer, which keeps text colours.
 */

import { emailBodyForExport } from './emailExport';
import { escapeHtml } from './html';

/** Marks a subtree whose selections are copied through `readerSelectionClipboard`. */
export const READER_COPY_ATTRIBUTE = 'data-reader-copy';
/** Set for the length of one copy on elements whose own text the reader does not let be selected. */
const UNSELECTABLE_TEXT = 'data-copy-unselectable';

const DROPPED_ELEMENTS = 'svg, script, style, template, input, select, textarea, [aria-hidden="true"], [hidden]';
const KEPT_ATTRIBUTES: Record<string, readonly string[]> = {
  a: ['href'],
  img: ['src', 'alt', 'width', 'height'],
  td: ['colspan', 'rowspan'],
  th: ['colspan', 'rowspan'],
  ol: ['start'],
};
const KEEP_EMPTY = new Set(['img', 'br', 'hr', 'td', 'th']);
/** Interactive and layout wrappers that should paste as their text only. */
const UNWRAPPED = new Set(['button', 'label', 'summary', 'details', 'time']);

export interface ClipboardPayload {
  text: string;
  html: string;
}

/** Plain text as paragraphs, keeping its line breaks once whitespace no longer preserves them. */
export function plainTextHtml(text: string): string {
  return text
    .replace(/\r\n?/g, '\n')
    .split(/\n{2,}/)
    .filter((paragraph) => paragraph.trim())
    .map((paragraph) => `<p>${escapeHtml(paragraph).replace(/\n/g, '<br>')}</p>`)
    .join('');
}

function preservesWhitespace(element: Element | null): boolean {
  const view = element?.ownerDocument.defaultView;
  if (!element || !view) return false;
  return /^(pre|pre-wrap|break-spaces)$/.test(view.getComputedStyle(element).whiteSpace);
}

function selectable(element: Element, cache: Map<Element, boolean>): boolean {
  const known = cache.get(element);
  if (known !== undefined) return known;
  const style = element.ownerDocument.defaultView?.getComputedStyle(element);
  const value = style?.userSelect || style?.webkitUserSelect || 'auto';
  // `auto` takes after the parent: only an explicit value decides.
  const result = value === 'none' ? false
    : value === 'auto' && element.parentElement ? selectable(element.parentElement, cache)
    : true;
  cache.set(element, result);
  return result;
}

/**
 * Mark the elements whose text inside the range cannot be selected. Chrome
 * counts it in `Selection.toString()` and the copy anyway: Select All on a
 * phone, bounded to the messages, copied their headers along.
 */
function markUnselectableText(range: Range): Element[] {
  const common = range.commonAncestorContainer;
  const root = common.nodeType === Node.ELEMENT_NODE ? common as Element : common.parentElement;
  if (!root) return [];
  const cache = new Map<Element, boolean>();
  const marked = new Set<Element>();
  const walker = root.ownerDocument.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  for (let node = walker.currentNode.nodeType === Node.TEXT_NODE ? walker.currentNode : walker.nextNode();
    node; node = walker.nextNode()) {
    const parent = node.parentElement;
    if (!parent || marked.has(parent) || !node.textContent?.trim() || !range.intersectsNode(node)) continue;
    if (!selectable(parent, cache)) marked.add(parent);
  }
  marked.forEach((element) => element.setAttribute(UNSELECTABLE_TEXT, ''));
  return [...marked];
}

function dropUnselectableText(root: Element) {
  root.querySelectorAll(`[${UNSELECTABLE_TEXT}]`).forEach((element) => {
    for (const child of Array.from(element.childNodes)) {
      if (child.nodeType === Node.TEXT_NODE) child.remove();
    }
    element.removeAttribute(UNSELECTABLE_TEXT);
  });
}

/**
 * Strip a parsed fragment down to structure, links and images, in place: no
 * styles, classes or app attributes. Shared by the reader's selection copy
 * and Copy with images.
 */
export function cleanClipboardHtml(root: Element) {
  dropUnselectableText(root);
  root.querySelectorAll(DROPPED_ELEMENTS).forEach((node) => node.remove());
  const comments = root.ownerDocument.createTreeWalker(root, NodeFilter.SHOW_COMMENT);
  const dropped: Node[] = [];
  while (comments.nextNode()) dropped.push(comments.currentNode);
  dropped.forEach((node) => node.parentNode?.removeChild(node));
  // Deepest first, so unwrapping a node never skips one of its descendants.
  for (const element of Array.from(root.querySelectorAll('*')).reverse()) {
    const tag = element.tagName.toLowerCase();
    if (tag === 'pre') {
      element.replaceWith(...parseFragment(element.ownerDocument, plainTextHtml(element.textContent ?? '')));
      continue;
    }
    if (UNWRAPPED.has(tag)) {
      element.replaceWith(...Array.from(element.childNodes));
      continue;
    }
    const kept = KEPT_ATTRIBUTES[tag] ?? [];
    for (const attribute of Array.from(element.attributes)) {
      if (!kept.includes(attribute.name)) element.removeAttribute(attribute.name);
    }
    // Wrappers left empty by what was dropped above.
    if (!KEEP_EMPTY.has(tag) && !element.textContent?.trim() && !element.querySelector('img, br, hr')) element.remove();
  }
}

function parseFragment(doc: Document, html: string): Node[] {
  const holder = doc.createElement('div');
  holder.innerHTML = html;
  return Array.from(holder.childNodes);
}

/**
 * The selection as clean text and HTML: no app styling, only structure,
 * links and the sender's images. A selection inside one plain-text body
 * keeps its line breaks as paragraphs.
 */
export function selectionClipboard(selection: Selection): ClipboardPayload | null {
  if (selection.isCollapsed || selection.rangeCount === 0) return null;
  const text = selection.toString();
  if (!text.trim()) return null;
  const range = selection.getRangeAt(0);
  const common = range.commonAncestorContainer;
  const commonElement = common.nodeType === Node.ELEMENT_NODE ? common as Element : common.parentElement;
  if (preservesWhitespace(commonElement)) return { text, html: plainTextHtml(text) };
  const marked = markUnselectableText(range);
  // Serialize in an inert document: nodes adopted into a live one would start
  // loading their images under that document's policy.
  const holder = document.implementation.createHTMLDocument('').createElement('div');
  try {
    holder.appendChild(range.cloneContents());
  } finally {
    marked.forEach((element) => element.removeAttribute(UNSELECTABLE_TEXT));
  }
  cleanClipboardHtml(holder);
  const html = holder.innerHTML;
  // The browser's text holds what was skipped; rebuild it from what is left.
  return { text: marked.length ? emailBodyForExport(html, '', 'text') : text, html };
}

/** The reader's copy, for a selection that lies inside a `data-reader-copy` subtree. */
export function readerSelectionClipboard(selection: Selection | null): ClipboardPayload | null {
  if (!selection || selection.isCollapsed || selection.rangeCount === 0) return null;
  const common = selection.getRangeAt(0).commonAncestorContainer;
  const element = common.nodeType === Node.ELEMENT_NODE ? common as Element : common.parentElement;
  if (!element?.closest(`[${READER_COPY_ATTRIBUTE}]`)) return null;
  return selectionClipboard(selection);
}

export function writeClipboardPayload(event: ClipboardEvent, payload: ClipboardPayload) {
  if (!event.clipboardData) return false;
  event.clipboardData.setData('text/plain', payload.text);
  if (payload.html) event.clipboardData.setData('text/html', payload.html);
  event.preventDefault();
  return true;
}

let readerCopyUsers = 0;
function onReaderCopy(event: ClipboardEvent) {
  if (event.defaultPrevented) return;
  const payload = readerSelectionClipboard(document.getSelection());
  if (payload) writeClipboardPayload(event, payload);
}

/** One document listener however many readers are mounted; returns its release. */
export function installReaderCopy(): () => void {
  if (readerCopyUsers === 0) document.addEventListener('copy', onReaderCopy);
  readerCopyUsers += 1;
  let released = false;
  return () => {
    if (released) return;
    released = true;
    readerCopyUsers -= 1;
    if (readerCopyUsers === 0) document.removeEventListener('copy', onReaderCopy);
  };
}

/** Select everything inside `element`, replacing the document's selection. */
export function selectContents(element: Element) {
  const selection = element.ownerDocument.getSelection();
  if (!selection) return;
  const range = element.ownerDocument.createRange();
  range.selectNodeContents(element);
  selection.removeAllRanges();
  selection.addRange(range);
}
