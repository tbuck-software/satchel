import { onBeforeUnmount, onMounted, type Ref } from 'vue';
import { activeMailFrame, READER_BODY_ATTRIBUTE, selectReaderBody } from '@/utils/mailFrameSelection';
import { hasHoverCapablePointer } from '@/utils/pointerCapabilities';

const MESSAGE = '[data-thread-message-id]';

function isEditable(target: EventTarget | null): boolean {
  const element = target as HTMLElement | null;
  if (!element?.tagName) return false;
  return /^(input|textarea|select)$/i.test(element.tagName) || element.isContentEditable;
}

function hasBody(message: Element | null | undefined): message is Element {
  return Boolean(message?.querySelector(`[${READER_BODY_ATTRIBUTE}]`));
}

function messageOf(node: Node | null, root: HTMLElement): Element | null {
  const message = (node?.nodeType === Node.ELEMENT_NODE ? node as Element : node?.parentElement)?.closest(MESSAGE);
  return message && root.contains(message) && hasBody(message) ? message : null;
}

/**
 * A selection over the whole page, as the platform's Select All makes it:
 * it encloses the reader and reaches past it. Android reports it from the
 * first to the last text on the screen, toolbars included.
 */
function enclosesReader(selection: Selection, root: HTMLElement): boolean {
  if (selection.isCollapsed || selection.rangeCount === 0) return false;
  const range = selection.getRangeAt(0);
  const reader = document.createRange();
  reader.selectNodeContents(root);
  const start = range.compareBoundaryPoints(Range.START_TO_START, reader);
  const end = range.compareBoundaryPoints(Range.END_TO_END, reader);
  return start <= 0 && end >= 0 && (start < 0 || end > 0);
}

/**
 * The message Select All selects: the one holding the current selection, the
 * one last clicked or selected in, else the one reached with the keyboard,
 * else the newest open one.
 */
function messageToSelect(root: HTMLElement, focusedMessageId: string, lastSelected: Element | null): Element | null {
  const selection = document.getSelection();
  const fromSelection = selection && !selection.isCollapsed && !enclosesReader(selection, root)
    ? messageOf(selection.anchorNode, root)
    : null;
  if (fromSelection) return fromSelection;
  const fromFrame = messageOf(activeMailFrame(), root);
  if (fromFrame) return fromFrame;
  if (lastSelected?.isConnected && root.contains(lastSelected)) return lastSelected;
  const focused = focusedMessageId
    ? root.querySelector(`[data-thread-message-id="${CSS.escape(focusedMessageId)}"]`)
    : null;
  if (hasBody(focused)) return focused;
  return Array.from(root.querySelectorAll(MESSAGE)).reverse().find(hasBody) ?? null;
}

/**
 * Select All in the reader selects a message's text, not the sidebar, list
 * and toolbars around it that the page-wide default takes along: Cmd/Ctrl+A,
 * and the Edit menu's Select All, which no event announces and is recognised
 * by what it selected.
 *
 * Not on a touch screen: Android drops its Copy bar when a script changes the
 * selection. There the reader limits what can be selected instead
 * (ThreadView's `user-select`), and the copy leaves out what was not.
 */
export function useReaderSelectAll(options: {
  root: Ref<HTMLElement | null>;
  focusedMessageId: Ref<string>;
  /** False while something covers the reader, such as a dialog. */
  enabled: () => boolean;
}) {
  function onKeyDown(event: KeyboardEvent) {
    if (event.defaultPrevented || !(event.metaKey || event.ctrlKey) || event.altKey || event.shiftKey) return;
    if (event.key.toLowerCase() !== 'a' || isEditable(event.target) || !options.enabled()) return;
    const root = options.root.value;
    if (!root) return;
    const target = event.target as Node | null;
    // Focus in another pane (the list) keeps the platform's behaviour there.
    if (target && target !== document.body && target !== document.documentElement && !root.contains(target)) return;
    const message = messageToSelect(root, options.focusedMessageId.value, lastSelected);
    if (message && selectReaderBody(message)) event.preventDefault();
  }

  let lastSelected: Element | null = null;
  function onSelectionChange() {
    const root = options.root.value;
    const selection = document.getSelection();
    if (!root || !selection || selection.isCollapsed || !options.enabled()) return;
    if (!enclosesReader(selection, root)) {
      lastSelected = messageOf(selection.anchorNode, root) ?? lastSelected;
      return;
    }
    if (!hasHoverCapablePointer()) return;
    const message = messageToSelect(root, options.focusedMessageId.value, lastSelected);
    if (message) selectReaderBody(message);
  }

  onMounted(() => {
    window.addEventListener('keydown', onKeyDown);
    document.addEventListener('selectionchange', onSelectionChange);
  });
  onBeforeUnmount(() => {
    window.removeEventListener('keydown', onKeyDown);
    document.removeEventListener('selectionchange', onSelectionChange);
  });
}
