import type { Attachment } from '@/types/mail';

/**
 * Resolve `cid:` references in mail HTML against the message's own attachments.
 *
 * Inline images travel as separate MIME parts, referenced from the HTML by
 * Content-ID. Nothing fetches those references for us: the mail document is
 * sandboxed and its CSP has no origin to resolve `cid:` against, so an
 * unresolved reference renders as a broken image. Rewriting them to the
 * attachment's data or object URL keeps the substitution local — no request leaves the
 * client, which is the point.
 *
 * Matching is deliberately generous. Content-IDs arrive bare, in angle
 * brackets, or percent-encoded, and some senders reference the filename
 * instead, so every plausible spelling is tried before giving up.
 */

// Lucide `image-off`, drawn at the tile's centre.
const IMAGE_OFF_GLYPH = '<line x1="2" x2="22" y1="2" y2="22"/><path d="M10.41 10.41a2 2 0 1 1-2.83-2.83"/>'
  + '<line x1="13.5" x2="6" y1="13.5" y2="21"/><line x1="18" x2="21" y1="12" y2="15"/>'
  + '<path d="M3.59 3.59A1.99 1.99 0 0 0 3 5v14a2 2 0 0 0 2 2h14c.55 0 1.052-.22 1.41-.59"/>'
  + '<path d="M21 15V5a2 2 0 0 0-2-2H9"/>';
const DEFAULT_TILE = { width: 160, height: 64 };
const MAX_GLYPH_SIZE = 20;

/**
 * A quiet tile in place of an inline image, as a data URL so it costs no
 * request. Its grey reads on the white sheet and on the dark canvas alike.
 */
function inlineImageTile(size: { width: number; height: number }, content: string): string {
  const { width, height } = size;
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="0 0 ${width} ${height}">`
    + `${content}<rect width="${width}" height="${height}" rx="${Math.min(6, width / 4, height / 4)}" fill="#7c828c" fill-opacity=".12"/></svg>`;
  return `data:image/svg+xml,${encodeURIComponent(svg)}`;
}

/** Holds the place of an image whose bytes are still on their way. */
export function loadingInlineImageSource(size = DEFAULT_TILE): string {
  return inlineImageTile(size, '');
}

/**
 * Shown where an inline image was referenced but not delivered: a sender who
 * forgot the attachment, or a download that failed. The label is the SVG's
 * title; a tile too small for the glyph stays plain.
 */
export function missingInlineImageSource(label = 'Image unavailable', size = DEFAULT_TILE): string {
  const text = label.replace(/[<>&"']/g, '');
  const glyph = Math.min(MAX_GLYPH_SIZE, size.width / 2, size.height / 2);
  const mark = glyph < 8 ? '' : `<g transform="translate(${(size.width - glyph) / 2} ${(size.height - glyph) / 2}) scale(${glyph / 24})"`
    + ` fill="none" stroke="#7c828c" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round">${IMAGE_OFF_GLYPH}</g>`;
  return inlineImageTile(size, `<title>${text}</title>${mark}`);
}

/** A length the sender gave in pixels, as an attribute or inline style. */
function declaredPixels(image: HTMLImageElement, side: 'width' | 'height'): number | null {
  for (const value of [image.getAttribute(side), image.style[side]]) {
    const pixels = /^\s*(\d+(?:\.\d+)?)(?:px)?\s*$/.exec(value ?? '')?.[1];
    if (pixels && Number(pixels) > 0) return Number(pixels);
  }
  return null;
}

/**
 * Put the tile for an unresolved image into the mail, at the size the sender
 * declared, so nothing moves when the image arrives.
 */
export function showInlineImageTile(
  image: HTMLImageElement,
  state: 'loading' | 'missing',
  label: string,
): void {
  const width = declaredPixels(image, 'width');
  const height = declaredPixels(image, 'height');
  const ratio = DEFAULT_TILE.width / DEFAULT_TILE.height;
  const size = {
    width: width ?? (height ? Math.round(height * ratio) : DEFAULT_TILE.width),
    height: height ?? (width ? Math.max(1, Math.round(width / ratio)) : DEFAULT_TILE.height),
  };
  // A percentage would blow the tile up to the width of the mail.
  if (!width) image.style.setProperty('width', 'auto', 'important');
  image.setAttribute('data-satchel-image', state);
  if (state === 'missing') {
    image.setAttribute('src', missingInlineImageSource(label, size));
    // Senders put file names and generator ids in here.
    image.setAttribute('alt', label);
    image.setAttribute('title', label);
  } else {
    image.setAttribute('src', loadingInlineImageSource(size));
  }
}

export function cleanCid(value: string): string {
  const stripped = value
    .trim()
    .replace(/^cid:/i, '')
    .replace(/^<|>$/g, '')
    .trim();
  try {
    return decodeURIComponent(stripped);
  } catch {
    return stripped;
  }
}

/** Every spelling under which this attachment might be referenced. */
export function cidCandidates(attachment: Attachment): string[] {
  const candidates = new Set<string>();
  if (attachment.contentId) {
    const cleaned = cleanCid(attachment.contentId);
    candidates.add(cleaned);
    candidates.add(`<${cleaned}>`);
  }
  if (attachment.filename) {
    candidates.add(attachment.filename);
  }
  return Array.from(candidates).filter(Boolean);
}

const mimeToken = "[a-z0-9!#$%&'*+.^_`|~-]+";
const imageMimePattern = new RegExp(`^image/${mimeToken}$`, 'i');
const imageDataPattern = new RegExp(`^data:image/${mimeToken};base64,[a-z0-9+/=\\s]*$`, 'i');

export function isImageMimeType(value: string): boolean {
  return imageMimePattern.test(value);
}

/** Validate independently of provider metadata, including old cached rows. */
export function inlineImageSource(attachment: Attachment): string | null {
  return isImageMimeType(attachment.contentType)
    && attachment.dataUrl && imageDataPattern.test(attachment.dataUrl)
    ? attachment.dataUrl : null;
}

export interface InlineRewriteOptions {
  attachmentsResolved: boolean;
  missingSource: string;
  keepPendingAttachments?: boolean;
  /** Draws an image that has no source, in place of `missingSource` and the kept reference. */
  showUnresolved?: (image: HTMLImageElement, state: 'loading' | 'missing') => void;
  /** Where an attachment's image loads from; its validated data URL by default. */
  sourceFor?: (attachment: Attachment) => string | null;
}

/** `root` itself, if it matches, followed by its matching descendants. */
function selfAndDescendants<T extends Element>(root: Element, selector: string): T[] {
  const found = Array.from(root.querySelectorAll<T>(selector));
  return root.matches(selector) ? [root as T, ...found] : found;
}

/**
 * Resolve `cid:` references inside trees that are already parsed, in place.
 * Returns how many referenced images are still waiting for their bytes.
 */
export function resolveInlineImageReferences(
  roots: readonly Element[],
  attachments: readonly Attachment[],
  options: InlineRewriteOptions,
): number {
  const sourceFor = options.sourceFor ?? inlineImageSource;
  const known = new Map<string, Attachment>();
  for (const attachment of attachments) {
    for (const candidate of cidCandidates(attachment)) {
      const key = cleanCid(candidate).toLowerCase();
      if (!known.has(key)) known.set(key, attachment);
    }
  }
  let pending = 0;
  for (const root of roots) {
    for (const image of selfAndDescendants<HTMLImageElement>(root, 'img[src]')) {
      const reference = image.getAttribute('src') ?? '';
      if (!/^cid:/i.test(reference)) continue;
      const attachment = known.get(cleanCid(reference).toLowerCase());
      const source = attachment ? sourceFor(attachment) : null;
      if (source) {
        image.setAttribute('src', source);
        continue;
      }
      const waiting = !options.attachmentsResolved
        || Boolean(attachment && options.keepPendingAttachments !== false);
      if (waiting) pending += 1;
      if (options.showUnresolved) options.showUnresolved(image, waiting ? 'loading' : 'missing');
      else if (!waiting) image.setAttribute('src', options.missingSource);
    }
  }

  // Other image references are assigned to nodes too. Only validated base64
  // URLs and object URLs minted by the client can enter raw stylesheet text,
  // so serialization cannot close a style.
  const sourceForReference = (reference: string) => {
    const attachment = known.get(cleanCid(reference).toLowerCase());
    return attachment ? sourceFor(attachment) ?? reference : reference;
  };
  const replaceReferences = (value: string) => value.replace(
    /cid:<[^>]*>|cid:[^"'>),]+/gi, sourceForReference,
  );
  for (const root of roots) {
    for (const element of selfAndDescendants(root, '[style], img[srcset], [background]')) {
      for (const attribute of ['style', 'srcset', 'background']) {
        const value = element.getAttribute(attribute);
        if (value) element.setAttribute(attribute, attribute === 'srcset'
          ? value.replace(/cid:<[^>]*>|cid:[^\s,]+/gi, sourceForReference)
          : replaceReferences(value));
      }
    }
    for (const style of selfAndDescendants(root, 'style')) {
      style.textContent = replaceReferences(style.textContent ?? '');
    }
  }
  return pending;
}

export function rewriteInlineAttachmentSources(
  html: string,
  attachments: Attachment[],
  options: InlineRewriteOptions,
): { html: string; pending: number } {
  if (!html || !/cid:/i.test(html)) return { html, pending: 0 };
  const doc = new DOMParser().parseFromString(html, 'text/html');
  const pending = resolveInlineImageReferences([doc.documentElement], attachments, options);
  return { html: doc.documentElement.outerHTML, pending };
}

export function applyInlineAttachmentSources(
  html: string,
  attachments: Attachment[],
  missingSource = missingInlineImageSource(),
): string {
  return rewriteInlineAttachmentSources(html, attachments, {
    attachmentsResolved: true, missingSource, keepPendingAttachments: false,
  }).html;
}

/**
 * Inline images for the reader, as object URLs.
 *
 * A data URL carries the whole image inside every string that holds it: the
 * prepared document, its cache entry and the frame's `srcdoc`, which the
 * engine parses again on every navigation. An object URL is a short reference
 * to bytes decoded once. The mail frame is same-origin (`allow-same-origin`)
 * and its CSP admits `blob:`, so it loads them like any other local image.
 *
 * The owner of the documents calls `revoke` once none of them can be shown
 * again. After that, or where object URLs are unavailable, sources fall back
 * to the validated data URL.
 */
export interface InlineImageUrls {
  sourceFor(attachment: Attachment): string | null;
  revoke(): void;
}

function imageDataUrlToBlob(dataUrl: string): Blob | null {
  // `inlineImageSource` validated the shape: data:image/<type>;base64,<payload>
  const type = dataUrl.slice('data:'.length, dataUrl.indexOf(';'));
  try {
    const binary = atob(dataUrl.slice(dataUrl.indexOf(',') + 1).replace(/\s+/g, ''));
    const bytes = new Uint8Array(binary.length);
    for (let index = 0; index < binary.length; index += 1) bytes[index] = binary.charCodeAt(index);
    return new Blob([bytes], { type });
  } catch {
    return null;
  }
}

/** The attachment behind an object URL a reader minted; Copy reads a selection's pictures through it. */
export interface InlineImageOrigin {
  attachmentId: string;
  contentType: string;
  filename: string;
}

const objectUrlOrigins = new Map<string, InlineImageOrigin>();

/** Which attachment an inline image's `blob:` URL shows, while the reader still holds it. */
export function inlineImageOrigin(url: string): InlineImageOrigin | null {
  return objectUrlOrigins.get(url) ?? null;
}

export function createInlineImageUrls(): InlineImageUrls {
  const urls = new Map<string, string>();
  let revoked = false;
  return {
    sourceFor(attachment) {
      const dataUrl = inlineImageSource(attachment);
      if (!dataUrl || revoked || typeof URL.createObjectURL !== 'function') return dataUrl;
      const key = `${attachment.id}\u0000${dataUrl.length}`;
      let url = urls.get(key);
      if (!url) {
        const blob = imageDataUrlToBlob(dataUrl);
        if (!blob) return dataUrl;
        url = URL.createObjectURL(blob);
        urls.set(key, url);
        objectUrlOrigins.set(url, { attachmentId: attachment.id, contentType: blob.type, filename: attachment.filename });
      }
      return url;
    },
    revoke() {
      revoked = true;
      for (const url of urls.values()) {
        URL.revokeObjectURL(url);
        objectUrlOrigins.delete(url);
      }
      urls.clear();
    },
  };
}

/** Content IDs the body references from an `<img>`, normalized for lookup. */
export function referencedInlineCids(html: string): Set<string> {
  const referenced = new Set<string>();
  if (!html || !/cid:/i.test(html)) return referenced;
  const doc = new DOMParser().parseFromString(html, 'text/html');
  for (const image of doc.querySelectorAll('img[src]')) {
    const source = image.getAttribute('src') ?? '';
    if (/^cid:/i.test(source)) referenced.add(cleanCid(source).toLowerCase());
  }
  return referenced;
}

/**
 * Referenced images still waiting for their bytes. A reference with no
 * attachment row at all only counts while the listing is outstanding; after
 * that it is gone for good and renders as the placeholder.
 */
export function pendingInlineImageCount(
  referencedCids: ReadonlySet<string>,
  attachments: Attachment[],
  attachmentsResolved: boolean,
): number {
  const known = new Map<string, Attachment>();
  for (const attachment of attachments) {
    for (const candidate of cidCandidates(attachment)) {
      const key = cleanCid(candidate).toLowerCase();
      if (!known.has(key)) known.set(key, attachment);
    }
  }
  let pending = 0;
  for (const cid of referencedCids) {
    const attachment = known.get(cid);
    if (attachment && inlineImageSource(attachment)) continue;
    if (attachment || !attachmentsResolved) pending += 1;
  }
  return pending;
}
