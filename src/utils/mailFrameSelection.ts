import { selectContents } from './selectionClipboard';

/**
 * The mail frame whose selection Copy acts on.
 *
 * WebKit runs no listener inside the scriptless mail frame, so after a click
 * into it the reader takes focus back (IsolatedEmailDocument `onWindowBlur`)
 * and copies the frame's selection itself. Quoted parts render frames of
 * their own; only the one last clicked or selected into counts.
 */
let activeFrame: HTMLIFrameElement | null = null;

export function activeMailFrame(): HTMLIFrameElement | null {
  return activeFrame?.isConnected ? activeFrame : null;
}

export function setActiveMailFrame(frame: HTMLIFrameElement | null) {
  activeFrame = frame;
}

/** The frame's selected text, when Copy should take it rather than the page's. */
export function activeMailFrameSelection(frame: HTMLIFrameElement | null): Selection | null {
  if (!frame || frame !== activeMailFrame()) return null;
  const page = document.getSelection();
  if (page && !page.isCollapsed && page.toString()) return null;
  const selection = frame.contentDocument?.getSelection() ?? null;
  return selection && !selection.isCollapsed && selection.toString() ? selection : null;
}

/** Select the mail inside `frame`, as Cmd/Ctrl+A in the reader does. */
export function selectMailFrame(frame: HTMLIFrameElement): boolean {
  const doc = frame.contentDocument;
  const body = doc?.querySelector('.satchel-email-body') ?? doc?.body;
  if (!body) return false;
  document.getSelection()?.removeAllRanges();
  selectContents(body);
  activeFrame = frame;
  return true;
}

/** Marks the element that holds one message's body: its mail frame, or its text. */
export const READER_BODY_ATTRIBUTE = 'data-reader-body';

/**
 * Select one message's body — the mail in its frame, or its text — and
 * nothing of the app around it. Quoted history stays out, as it is folded.
 */
export function selectReaderBody(container: Element): boolean {
  const body = container.matches(`[${READER_BODY_ATTRIBUTE}]`)
    ? container
    : container.querySelector(`[${READER_BODY_ATTRIBUTE}]`);
  if (!body) return false;
  const frame = body.querySelector<HTMLIFrameElement>('iframe.satchel-email-document');
  if (frame) return selectMailFrame(frame);
  activeMailFrame()?.contentDocument?.getSelection()?.removeAllRanges();
  activeFrame = null;
  selectContents(body);
  return true;
}
