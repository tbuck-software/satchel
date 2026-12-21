<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, watch } from 'vue';
import type { LinkInteraction, MailContextInteraction } from '@/utils/externalLinks';
import { visibleLinkText } from '@/utils/linkLabel';
import { captureOpener, carryOpener } from '@/utils/focusReturn';
import { buildEmailCsp } from '@/utils/emailCsp';
import { hasHoverCapablePointer } from '@/utils/pointerCapabilities';
import {
  activeMailFrame, activeMailFrameSelection, selectMailFrame, setActiveMailFrame,
} from '@/utils/mailFrameSelection';
import { selectionClipboard, writeClipboardPayload } from '@/utils/selectionClipboard';
import AppButton from '@/components/ui/AppButton.vue';

const props = withDefaults(defineProps<{
  html: string;
  /**
   * The adapted HTML view's palette, resolved across the iframe boundary. The
   * reader passes `transparent` for the canvas, so the frame shows the surface
   * it lies on.
   */
  canvasColor?: string;
  textColor?: string;
  /** The reader's link colour, resolved like the two above. */
  linkColor?: string;
  /**
   * Mirrors the per-sender image policy. Drives the `img-src`/`media-src`/
   * `font-src` part of the CSP below — the actual enforcement of the
   * remote-content policy.
   */
  allowRemoteImages?: boolean;
  /** Reader text scale in percent; applied inside the isolated document. */
  zoom?: number;
  /** Mobile reading canvas: no nested card background or desktop document gutter. */
  flush?: boolean;
  /**
   * The desktop document without a visible sheet: the adapted view paints it
   * in the reader's own surface and drops its border. The 26px gutter that
   * keeps simple mail off the edge of a white sheet then has no edge to keep
   * off, and only pushed the text past the line the sender's name stands on.
   */
  frameless?: boolean;
  /** Let a parent scroller own touch drags over embedded quoted history. */
  passThroughTouchScroll?: boolean;
}>(), {
  allowRemoteImages: false,
  zoom: 100,
  flush: false,
  frameless: false,
  passThroughTouchScroll: false,
});

const emit = defineEmits<{
  'open-link': [payload: LinkInteraction];
  'link-hover': [payload: LinkInteraction | null];
  'context-menu': [payload: MailContextInteraction];
}>();

/**
 * How long a freshly navigated frame keeps being re-measured, in animation
 * frames (~10s at 60Hz). Long enough for a mail whose images trickle in,
 * bounded so a document that never settles cannot keep the loop alive.
 */
const SETTLE_MAX_FRAMES = 600;
/** Frames a superseded document may stay before its navigation counts as dropped; doubles per attempt. */
const DROPPED_NAVIGATION_FRAMES = 30;
/** Consecutive frames of unchanged height that count as settled. */
const SETTLE_STABLE_FRAMES = 3;

/**
 * A hover and click target for one line box of one mail link, expressed in the
 * frame's viewport coordinates.
 */
type LinkHotspot = {
  key: string;
  href: string;
  /** Read on interaction: the visible label needs computed styles, too costly per refresh. */
  anchor: HTMLAnchorElement;
  /** Only the first line box is a tab stop. */
  accessibleName: string | null;
  left: number;
  top: number;
  width: number;
  height: number;
};

const frameRef = ref<HTMLIFrameElement | null>(null);
const hostRef = ref<HTMLElement | null>(null);
const linkHotspots = ref<LinkHotspot[]>([]);
let hotspotFrameId: number | null = null;
let frameDocument: Document | null = null;
let contentResizeObserver: ResizeObserver | null = null;
let frameResizeObserver: ResizeObserver | null = null;
let resizeFrameId: number | null = null;
let settleFrameId: number | null = null;
let settleFramesLeft = 0;
let stableHeightFrames = 0;
let lastSettledHeight = '';
let observedFrameWidth = 0;
/** Number of the current `sourceDocument`, written on its root element. */
let documentNumber = 0;
let supersededFrames = 0;
let supersededLimit = DROPPED_NAVIGATION_FRAMES;

// Hex on purpose: this CSS is injected into the iframe srcdoc, a separate
// document that never sees the app's custom properties.
// iOS inflates text it judges too small, but not the line heights senders pin
// in px beside it, so lines run into each other; the mail keeps its sizes.
const shellCss = `
  html {
    -webkit-text-size-adjust: 100%;
    text-size-adjust: 100%;
  }

  html,
  body {
    box-sizing: border-box;
    width: 100%;
    max-width: 100%;
    margin: 0;
    padding: 0;
  }

  html {
    background: transparent;
  }

  body {
    overflow-x: auto;
    overflow-y: hidden;
  }

  /* flow-root keeps the content's outer margins inside the wrapper. Without
     it the first paragraph's margin collapsed through the wrapper and the
     body, past the height resizeFrame measures, and the frame cut off the
     mail's last line by as much. */
  .satchel-email-body {
    display: flow-root;
    box-sizing: border-box;
    width: 100%;
    max-width: 100%;
    margin: 0;
    padding: 0;
    overflow-wrap: normal;
    font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
    color: #202124;
    background: #fff;
  }

  .satchel-email-body[data-satchel-simple="on"] {
    padding: 24px 26px 28px !important;
    font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
    line-height: 1.55;
    overflow-wrap: anywhere;
  }

  .satchel-email-body[data-satchel-simple="on"] * {
    max-width: 100%;
    overflow-wrap: anywhere;
  }

  img,
  picture,
  video,
  canvas,
  svg {
    max-width: 100% !important;
    height: auto !important;
  }

  /* A blocked picture (useImagePolicy keeps its shape): its alt text as a
     quiet caption inside the box, not the sender's type jammed in a corner. */
  img[data-blocked-shape] {
    box-sizing: border-box;
    padding: 8px 10px;
    overflow: hidden;
    font: 12px/1.35 -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
    color: color-mix(in srgb, currentColor 62%, transparent);
  }

  /* Fades in late: most images are there before anyone misses them. */
  img[data-satchel-image="loading"] {
    animation: satchel-image-wait 200ms ease-out 400ms both;
  }

  @keyframes satchel-image-wait {
    from { opacity: 0; }
  }

  .satchel-email-body[data-satchel-auto-dark="on"] {
    color-scheme: dark;
    color: var(--satchel-email-ink) !important;
    background: var(--satchel-email-canvas) !important;
  }

  /* Dark neutral buttons still need an edge against a dark reader canvas. */
  .satchel-email-body[data-satchel-auto-dark="on"] [data-satchel-action-fill="on"] {
    outline: 1px solid color-mix(in srgb, var(--satchel-email-ink) 35%, transparent);
    outline-offset: -1px;
  }

  .satchel-email-body[data-satchel-auto-dark="on"][data-satchel-simple="on"] [style*="border"] {
    border-color: #525862 !important;
  }

  /* Links in the reader's accent, kept underlined; the risk marking below wins. */
  .satchel-email-body[data-satchel-auto-dark="on"] a[href]:not([data-satchel-link-risk="true"]) {
    color: var(--satchel-email-link) !important;
    text-decoration-line: underline;
  }

  a[data-satchel-link-risk="true"] {
    text-decoration-style: wavy !important;
    text-decoration-color: #d29922 !important;
  }

  a[data-satchel-link-risk="true"]::after {
    content: " ⚠";
    color: #d29922;
    font-size: 0.72em;
    vertical-align: 0.15em;
  }

  a:active {
    background: rgba(37, 112, 235, 0.2) !important;
    outline: 2px solid rgba(37, 112, 235, 0.32);
    outline-offset: 1px;
  }

  a[aria-disabled="true"] {
    color: inherit !important;
    cursor: not-allowed;
    text-decoration: line-through !important;
  }
`;

/**
 * Zoom and the adapted palette, as custom properties on the frame's root.
 *
 * They change while a message is open — a zoom step, a theme switch — and the
 * frame applies them in place. Written into `srcdoc` they re-navigated every
 * open frame instead: the mail parsed again, its images reloaded, and the
 * height settled from scratch.
 */
function presentationProperties(): Array<[name: string, value: string]> {
  const properties: Array<[string, string]> = [['--satchel-email-zoom', `${props.zoom}%`]];
  if (props.canvasColor) {
    properties.push(['--satchel-email-canvas', props.canvasColor]);
    properties.push(['--satchel-email-ink', props.textColor ?? '']);
    properties.push(['--satchel-email-link', props.linkColor ?? '']);
  }
  return properties;
}

function escapeAttribute(value: string): string {
  return value.replace(/&/g, '&amp;').replace(/"/g, '&quot;').replace(/</g, '&lt;');
}

/*
 * The flush canvas is the phone's, where EmailRenderer takes the document out
 * to the screen edges. A layout built on a fixed-width table (the 600px
 * newsletter column, already narrowed to the screen above) keeps its own
 * margins there. Every other body — simple mail, and "designed" mail whose
 * only table holds data or a signature — is padded back to the reader's 16px
 * inset, so its text never touches the edge and starts on the line the
 * sender's avatar starts on (18px put the body two points off the header).
 */
function buildSourceDocument(): string {
  // Inline importance keeps sender html/body rules from repainting the reader
  // canvas, while coloured panels inside the message retain their own fills.
  const canvasRule = props.canvasColor ? 'background: var(--satchel-email-canvas) !important' : '';
  // The values at build time go into the markup, so the first paint already
  // has them; later changes go through `applyPresentation`.
  const rootStyle = [
    ...presentationProperties().map(([name, value]) => `${name}: ${value}`),
    ...(canvasRule ? [canvasRule] : []),
  ].join('; ');
  return `<!doctype html>
<html data-satchel-document="${documentNumber}" style="${escapeAttribute(rootStyle)}">
  <head>
    <meta http-equiv="Content-Security-Policy" content="${buildEmailCsp(props.allowRemoteImages)}">
    <meta charset="utf-8">
    <meta name="viewport" content="width=device-width, initial-scale=1">
    <style>${shellCss}</style>
    ${props.flush ? `<style>
      .satchel-email-body[data-satchel-auto-dark="on"] {
        background: transparent !important;
      }
      .satchel-email-body:not(:has(table[width]:not([width$="%"]))) {
        padding: 8px 16px 16px !important;
      }
    </style>` : ''}
    ${props.frameless && !props.flush ? `<style>
      /* The outer margins go with the gutter, so the text starts as close
         under the header as a plain-text body does. */
      .satchel-email-body[data-satchel-simple="on"] {
        padding: 0 !important;
      }
      .satchel-email-body[data-satchel-simple="on"] > :first-child {
        margin-top: 0 !important;
      }
      .satchel-email-body[data-satchel-simple="on"] > :last-child {
        margin-bottom: 0 !important;
      }
    </style>` : ''}
    <style>
      /* Scale the root font size rather than using a CSS transform: a
         transform would leave the layout box at the old size and clip the
         message. Senders using px stay unaffected, which is why the body
         font-size is scaled too. */
      html { font-size: var(--satchel-email-zoom, 100%); }
      .satchel-email-body { font-size: var(--satchel-email-zoom, 100%); }
    </style>
  </head>
  <body${canvasRule ? ` style="${canvasRule}"` : ''}>${props.html}</body>
</html>`;
}

/**
 * Rebuilt only for what needs a new document: the content, the CSP, and the
 * rules that exist only with a palette, on the flush canvas or without a frame. A watcher
 * rather than a computed, so reading zoom and colours does not subscribe the
 * document to them.
 */
const sourceDocument = ref('');
watch(
  [
    () => props.html,
    () => props.allowRemoteImages,
    () => props.flush,
    () => props.frameless,
    () => Boolean(props.canvasColor),
  ],
  () => {
    documentNumber += 1;
    supersededFrames = 0;
    supersededLimit = DROPPED_NAVIGATION_FRAMES;
    sourceDocument.value = buildSourceDocument();
  },
  { immediate: true },
);

function applyPresentation(doc: Document) {
  const style = doc.documentElement.style;
  for (const [name, value] of presentationProperties()) {
    if (style.getPropertyValue(name) !== value) style.setProperty(name, value);
  }
}

watch(
  [() => props.zoom, () => props.canvasColor, () => props.textColor, () => props.linkColor],
  () => {
    const doc = frameRef.value?.contentDocument;
    // A frame still navigating picks the values up when it is bound.
    if (carriesMailContent(doc)) applyPresentation(doc);
  },
);

function linkFromEvent(event: Event): HTMLAnchorElement | null {
  const anchor = event.composedPath().find((target) => (
    typeof (target as Element | undefined)?.matches === 'function'
      && (target as Element).matches('a')
  ));
  return (anchor as HTMLAnchorElement | undefined) ?? null;
}

function linkInteraction(anchor: HTMLAnchorElement): LinkInteraction {
  const frameRect = frameRef.value?.getBoundingClientRect();
  const rect = anchor.getBoundingClientRect();
  const offsetLeft = frameRect?.left ?? 0;
  const offsetTop = frameRect?.top ?? 0;
  return {
    href: anchor.getAttribute('href') ?? '',
    label: visibleLinkText(anchor),
    anchor: {
      left: offsetLeft + rect.left,
      right: offsetLeft + rect.right,
      top: offsetTop + rect.top,
      bottom: offsetTop + rect.bottom,
    },
  };
}

function onFrameClick(event: Event) {
  const anchor = linkFromEvent(event);
  if (!anchor) return;
  event.preventDefault();
  emit('open-link', linkInteraction(anchor));
}

/** Only links get the app's menu (see EmailRenderer `onContextMenu`); text keeps the system's. */
function onFrameContextMenu(event: MouseEvent) {
  const anchor = linkFromEvent(event);
  if (!anchor) return;
  event.preventDefault();
  const rect = frameRef.value?.getBoundingClientRect();
  emit('context-menu', {
    x: (rect?.left ?? 0) + event.clientX,
    y: (rect?.top ?? 0) + event.clientY,
    link: linkInteraction(anchor),
  });
}

/**
 * Mirror every mail link as a transparent target in *this* document.
 *
 * WebKit runs no event listener registered on the document of a frame that is
 * sandboxed without `allow-scripts` — observers fire, events do not. In
 * WKWebView, which is what the app ships on, that left clicking a mail link and
 * hovering it doing nothing at all, while the same code worked in Chromium and
 * so in every test. The hotspots live outside the frame, so they work in both.
 *
 * One rect per line box, because a link that wraps needs a target per line. The
 * container itself stays `pointer-events: none` so selecting mail text keeps
 * working everywhere except on the links themselves. Nothing else may cover
 * the text: a target over a selection took the mouse away from the frame, and
 * dragging, triple-clicking or shift-clicking there stopped selecting.
 *
 * Anchors whose href `buildIsolatedDocument` removed are skipped: a link the
 * assessment rejected has to stay inert.
 */
function collectLinkHotspots() {
  hotspotFrameId = null;
  const doc = frameRef.value?.contentDocument;
  if (!doc) {
    linkHotspots.value = [];
    return;
  }

  const next: LinkHotspot[] = [];
  for (const [index, anchor] of Array.from(doc.querySelectorAll('a')).entries()) {
    const href = anchor.getAttribute('href');
    if (!href) continue;
    const rects = Array.from(anchor.getClientRects()).filter(rect => rect.width >= 1 && rect.height >= 1);
    if (rects.length === 0) continue;
    const name = anchor.getAttribute('aria-label')?.trim()
      || anchor.textContent?.trim()
      || anchor.querySelector('img')?.alt
      || href;
    for (const [rectIndex, rect] of rects.entries()) {
      next.push({
        key: `${index}-${rectIndex}`,
        href,
        anchor,
        accessibleName: rectIndex === 0 ? name : null,
        left: rect.left,
        top: rect.top,
        width: rect.width,
        height: rect.height,
      });
    }
  }
  linkHotspots.value = next;
}

function scheduleHotspotRefresh() {
  if (hotspotFrameId !== null) return;
  hotspotFrameId = requestAnimationFrame(collectLinkHotspots);
}

function hotspotInteraction(hotspot: LinkHotspot): LinkInteraction {
  const frameRect = frameRef.value?.getBoundingClientRect();
  const offsetLeft = frameRect?.left ?? 0;
  const offsetTop = frameRect?.top ?? 0;
  return {
    href: hotspot.href,
    label: visibleLinkText(hotspot.anchor),
    anchor: {
      left: offsetLeft + hotspot.left,
      right: offsetLeft + hotspot.left + hotspot.width,
      top: offsetTop + hotspot.top,
      bottom: offsetTop + hotspot.top + hotspot.height,
    },
  };
}

/** A wrapped link has one named hotspot: focus returns there, not to a continuation of it. */
function returnToNamed(event: Event, hotspot: LinkHotspot) {
  const named = (event.currentTarget as HTMLElement).parentElement
    ?.querySelector<HTMLElement>(`[data-link="${hotspot.key.split('-')[0]}"][aria-label]`);
  if (!hotspot.accessibleName && named) carryOpener(captureOpener(named));
}

function hotspotContextMenu(event: MouseEvent, hotspot: LinkHotspot) {
  returnToNamed(event, hotspot);
  emit('context-menu', { x: event.clientX, y: event.clientY, link: hotspotInteraction(hotspot) });
}

/** Cmd/Ctrl+A after a click into the mail selects the mail, not the app around it. */
function onHostKeyDown(event: KeyboardEvent) {
  const frame = frameRef.value;
  if (
    frame && (event.metaKey || event.ctrlKey) && !event.altKey && !event.shiftKey
    && event.key.toLowerCase() === 'a' && selectMailFrame(frame)
  ) {
    event.preventDefault();
    event.stopPropagation();
  }
}

function onContextMenuKey(event: KeyboardEvent, hotspot: LinkHotspot) {
  if (event.key !== 'ContextMenu' && !(event.key === 'F10' && event.shiftKey)) return;
  const rect = (event.currentTarget as HTMLElement).getBoundingClientRect();
  event.preventDefault();
  event.stopPropagation();
  emit('context-menu', { x: rect.left, y: rect.top, link: hotspotInteraction(hotspot) });
}

function onFrameMouseOver(event: Event) {
  const anchor = linkFromEvent(event);
  if (!anchor) return;
  emit('link-hover', linkInteraction(anchor));
}

function onFrameMouseOut(event: MouseEvent) {
  const anchor = linkFromEvent(event);
  if (!anchor) return;
  const relatedTarget = event.relatedTarget as Node | null;
  if (relatedTarget && typeof relatedTarget.nodeType === 'number' && anchor.contains(relatedTarget)) return;
  emit('link-hover', null);
}

function onFrameKeyDown(event: KeyboardEvent) {
  const frame = frameRef.value;
  if (!frame || event.defaultPrevented) return;
  const forwarded = new KeyboardEvent(event.type, {
    key: event.key,
    code: event.code,
    location: event.location,
    ctrlKey: event.ctrlKey,
    shiftKey: event.shiftKey,
    altKey: event.altKey,
    metaKey: event.metaKey,
    repeat: event.repeat,
    bubbles: true,
    cancelable: true,
  });
  if (!frame.dispatchEvent(forwarded)) {
    event.preventDefault();
  }
}

/**
 * Take the keyboard back after a click into the mail.
 *
 * The frame forwards keys through `onFrameKeyDown`, but WebKit never runs that
 * listener, so in WKWebView a click into the text left every shortcut dead
 * until the next click outside. The selection stays in the frame; `onCopy`
 * keeps Cmd+C working on it. Tab reaches the parent document's link targets.
 *
 * Only with a mouse or trackpad: on a phone there are no shortcuts to save,
 * and moving focus out of the frame would end the long-press selection.
 */
function onWindowBlur() {
  // The parent's activeElement moves to the frame once the blur is through.
  window.setTimeout(() => {
    const frame = frameRef.value;
    if (!frame || document.activeElement !== frame) return;
    setActiveMailFrame(frame);
    if (hasHoverCapablePointer()) hostRef.value?.focus({ preventScroll: true });
  }, 0);
}

/** A click elsewhere in the app ends the mail's selection, as it would a page's own. */
function onDocumentPointerDown(event: PointerEvent) {
  const frame = frameRef.value;
  if (!frame || activeMailFrame() !== frame || event.button !== 0) return;
  const target = event.target as Element | null;
  if (hostRef.value?.contains(target)) return;
  // Buttons and menus leave a page's selection alone too.
  if (target?.closest?.('button, a, input, textarea, select, label, [role="button"], [role="menu"], [role="menuitem"]')) return;
  setActiveMailFrame(null);
  frame.contentDocument?.getSelection()?.removeAllRanges();
}

/** WebKit only enables Copy for a document without a selection when this is cancelled. */
function onBeforeCopy(event: Event) {
  if (activeMailFrameSelection(frameRef.value)) event.preventDefault();
}

function onCopy(event: ClipboardEvent) {
  const selection = activeMailFrameSelection(frameRef.value);
  // The dark reader rewrote the mail's inline colours; those must not paste.
  const payload = selection ? selectionClipboard(selection) : null;
  if (payload) writeClipboardPayload(event, payload);
}

onMounted(() => {
  window.addEventListener('blur', onWindowBlur);
  document.addEventListener('pointerdown', onDocumentPointerDown, true);
  document.addEventListener('beforecopy', onBeforeCopy);
  document.addEventListener('copy', onCopy);
});

onBeforeUnmount(() => {
  window.removeEventListener('blur', onWindowBlur);
  document.removeEventListener('pointerdown', onDocumentPointerDown, true);
  document.removeEventListener('beforecopy', onBeforeCopy);
  document.removeEventListener('copy', onCopy);
  if (activeMailFrame() === frameRef.value) setActiveMailFrame(null);
});

function resizeFrame() {
  if (resizeFrameId !== null) {
    cancelAnimationFrame(resizeFrameId);
    resizeFrameId = null;
  }
  const frame = frameRef.value;
  const doc = frame?.contentDocument;
  if (!frame || !doc?.body) return;
  const bodyHeight = Math.max(
    doc.body.scrollHeight,
    Math.ceil(doc.body.getBoundingClientRect().height),
  );
  const hasHorizontalOverflow = doc.documentElement.scrollWidth > doc.documentElement.clientWidth + 1;
  const nextHeight = Math.max(1, bodyHeight + (hasHorizontalOverflow ? 16 : 0));
  if (frame.style.height !== `${nextHeight}px`) {
    frame.style.height = `${nextHeight}px`;
    // Reflowing the mail moves its links, and the hotspots have to follow.
    scheduleHotspotRefresh();
  }
}

function scheduleFrameResize() {
  if (resizeFrameId !== null) return;
  resizeFrameId = requestAnimationFrame(resizeFrame);
}

function disconnectFrameDocument() {
  if (resizeFrameId !== null) {
    cancelAnimationFrame(resizeFrameId);
    resizeFrameId = null;
  }
  contentResizeObserver?.disconnect();
  contentResizeObserver = null;
  frameResizeObserver?.disconnect();
  frameResizeObserver = null;
  frameDocument?.removeEventListener('click', onFrameClick);
  frameDocument?.removeEventListener('contextmenu', onFrameContextMenu);
  frameDocument?.removeEventListener('mouseover', onFrameMouseOver);
  frameDocument?.removeEventListener('mouseout', onFrameMouseOut as EventListener);
  frameDocument?.removeEventListener('keydown', onFrameKeyDown);
  frameDocument?.removeEventListener('load', scheduleFrameResize, true);
  frameDocument?.removeEventListener('error', scheduleFrameResize, true);
  frameDocument = null;
}

function bindFrameDocument(doc: Document) {
  disconnectFrameDocument();
  const frame = frameRef.value;
  if (!frame) return;
  frameDocument = doc;
  // Values that changed while the document was still navigating.
  applyPresentation(doc);
  doc.addEventListener('click', onFrameClick);
  doc.addEventListener('contextmenu', onFrameContextMenu);
  doc.addEventListener('mouseover', onFrameMouseOver);
  doc.addEventListener('mouseout', onFrameMouseOut as EventListener);
  doc.addEventListener('keydown', onFrameKeyDown);
  // Images and webfonts arrive after parsing and change the layout when they
  // do. Neither event bubbles, hence the capture phase.
  doc.addEventListener('load', scheduleFrameResize, true);
  doc.addEventListener('error', scheduleFrameResize, true);

  contentResizeObserver = new ResizeObserver(() => {
    scheduleFrameResize();
    scheduleHotspotRefresh();
  });
  contentResizeObserver.observe(doc.body);
  contentResizeObserver.observe(doc.documentElement);

  observedFrameWidth = frame.getBoundingClientRect().width;
  frameResizeObserver = new ResizeObserver(([entry]) => {
    if (!entry) return;
    const nextWidth = entry.contentRect.width;
    if (Math.abs(nextWidth - observedFrameWidth) < 0.5) return;
    observedFrameWidth = nextWidth;
    scheduleFrameResize();
    scheduleHotspotRefresh();
  });
  frameResizeObserver.observe(frame);
  scheduleFrameResize();
  scheduleHotspotRefresh();
}

/**
 * The document carries mail content, rather than being the blank document an
 * iframe holds before its `srcdoc` navigation commits. `buildIsolatedDocument`
 * always wraps the body in an element, so a first child means the parser has
 * reached our content.
 */
function carriesMailContent(doc: Document | null | undefined): doc is Document {
  return Boolean(doc?.body?.firstElementChild);
}

/** The frame still shows a document that a later `srcdoc` has replaced. */
function isSuperseded(doc: Document | null | undefined): boolean {
  const shown = doc?.documentElement?.dataset.satchelDocument;
  return shown !== undefined && shown !== String(documentNumber);
}

/**
 * Navigate to the current document once more.
 *
 * WebKit drops a `srcdoc` navigation now and then when three follow each other
 * within a few frames: the attribute holds the new document, the frame keeps
 * the one before. Opening a mail at startup does exactly that (first build,
 * link table, inline images) and left the images out until a remount.
 */
function renavigate() {
  supersededFrames = 0;
  supersededLimit *= 2;
  if (frameRef.value) frameRef.value.srcdoc = sourceDocument.value;
}

function onFrameLoad() {
  if (isSuperseded(frameRef.value?.contentDocument)) renavigate();
  startSettleLoop();
}

/**
 * Take over the freshly navigated document and measure it until the height
 * holds still.
 *
 * Deliberately not driven by the frame's `load` event alone: that event waits
 * for *every* subresource of the mail, and a newsletter ships dozens of remote
 * images and webfonts. One request that never settles — a blocked tracker, a
 * CDN that stalls — means no `load`, so binding the observers there left the
 * frame at the 150px default the UA gives an unsized iframe, with the shell's
 * `overflow-y: hidden` cutting off everything below. The message looked empty
 * until some unrelated reflow happened to fire the observers minutes later.
 */
function settleFrame() {
  settleFrameId = null;
  settleFramesLeft -= 1;
  const frame = frameRef.value;
  const doc = frame?.contentDocument;
  // A `srcdoc` change replaces the document; rebind whenever that happens.
  if (carriesMailContent(doc) && doc !== frameDocument) {
    bindFrameDocument(doc);
  }
  resizeFrame();

  // The `load` event covers a dropped navigation unless a subresource stalls it.
  const superseded = isSuperseded(doc);
  if (superseded) {
    supersededFrames += 1;
    if (supersededFrames >= supersededLimit) renavigate();
  }

  const height = frame?.style.height ?? '';
  const parsed = !superseded && frameDocument !== null && frameDocument.readyState !== 'loading';
  if (parsed && height && height === lastSettledHeight) {
    stableHeightFrames += 1;
  } else {
    stableHeightFrames = 0;
  }
  lastSettledHeight = height;

  if (stableHeightFrames >= SETTLE_STABLE_FRAMES || settleFramesLeft <= 0) {
    // Final pass: the layout is done, so these rects are the ones that hold.
    scheduleHotspotRefresh();
    return;
  }
  settleFrameId = requestAnimationFrame(settleFrame);
}

function startSettleLoop() {
  stableHeightFrames = 0;
  lastSettledHeight = '';
  settleFramesLeft = SETTLE_MAX_FRAMES;
  if (settleFrameId !== null) return;
  settleFrameId = requestAnimationFrame(settleFrame);
}

onMounted(startSettleLoop);

// A new document means a new navigation to wait out; `post` so the iframe has
// the new `srcdoc` by the time the loop looks at it.
watch(sourceDocument, startSettleLoop, { flush: 'post' });

onBeforeUnmount(() => {
  if (settleFrameId !== null) {
    cancelAnimationFrame(settleFrameId);
    settleFrameId = null;
  }
  if (hotspotFrameId !== null) {
    cancelAnimationFrame(hotspotFrameId);
    hotspotFrameId = null;
  }
  disconnectFrameDocument();
});
</script>

<template>
  <div
    ref="hostRef"
    class="satchel-email-host"
    :class="{ 'satchel-email-host--pass-through-touch-scroll': props.passThroughTouchScroll }"
    tabindex="-1"
    @keydown="onHostKeyDown"
  >
    <iframe
      ref="frameRef"
      class="satchel-email-document"
      :title="$t('mail.document.frameTitle')"
      sandbox="allow-same-origin"
      tabindex="-1"
      referrerpolicy="no-referrer"
      :srcdoc="sourceDocument"
      @load="onFrameLoad"
    />
    <div class="satchel-email-hotspots">
      <AppButton
        v-for="hotspot in linkHotspots"
        :key="`${hotspot.key}-${hotspot.href}`"
        class="satchel-email-hotspot"
        variant="link"
        role="link"
        :tabindex="hotspot.accessibleName ? 0 : -1"
        :aria-hidden="!hotspot.accessibleName || undefined"
        :aria-label="hotspot.accessibleName ?? undefined"
        :data-link="hotspot.key.split('-')[0]"
        :style="{
          left: `${hotspot.left}px`,
          top: `${hotspot.top}px`,
          width: `${hotspot.width}px`,
          height: `${hotspot.height}px`,
        }"
        @mouseenter="emit('link-hover', hotspotInteraction(hotspot))"
        @mouseleave="emit('link-hover', null)"
        @click="returnToNamed($event, hotspot); emit('open-link', hotspotInteraction(hotspot))"
        @keydown="onContextMenuKey($event, hotspot)"
        @contextmenu.prevent.stop="hotspotContextMenu($event, hotspot)"
      />
    </div>
  </div>
</template>

<style scoped>
.satchel-email-host {
  position: relative;
  width: 100%;
  max-width: 100%;
}

.satchel-email-document {
  display: block;
  width: 100%;
  max-width: 100%;
  min-height: 1px;
  border: 0;
  background: transparent;
  /* Pinned to the document's own (unset) scheme. Chromium paints an opaque
     backdrop behind a frame whose root scheme differs from the iframe's, and
     the adapted view relies on seeing the reader's surface through it. */
  color-scheme: normal;
}

.satchel-email-hotspots {
  position: absolute;
  inset: 0;
  /* Text and links keep their positions inside the frame's viewport. */
  overflow: clip;
  pointer-events: none;
}

.satchel-email-hotspot {
  position: absolute;
  pointer-events: auto;
  cursor: pointer;
}

.satchel-email-hotspot:focus-visible {
  outline-offset: calc(-1 * var(--space-2xs));
}

/*
  A vertically non-scrollable iframe still captures the whole swipe in Android
  WebView. Quoted history lives inside the thread's own scroller, so let that
  scroller receive coarse-pointer drags. Link hotspots remain interactive above
  the frame; only text selection inside quoted HTML is traded for stable phone
  scrolling. The primary message document keeps its normal pointer behaviour.
*/
@media (pointer: coarse) {
  .satchel-email-host--pass-through-touch-scroll .satchel-email-document {
    pointer-events: none;
  }
}
</style>
