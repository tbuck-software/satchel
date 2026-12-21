/**
 * What Copy puts on the clipboard, built from loaded messages.
 *
 * Three formats: `rich` (text, HTML and every picture of the mail), `markdown`
 * (Markdown, with the pictures as files beside it) and `text` (words only).
 * The pictures are the message's image attachments: those its HTML shows at a
 * `cid:` reference, in the order it shows them, then the ones attached as
 * files. Remote pictures stay behind: Copy fetches nothing from the network.
 *
 * The HTML marks each picture as `satchel-clipboard:<index>`; the backend
 * (`write_rich_clipboard`) swaps in what the platform's clipboard can carry.
 */
import type { Attachment, Message } from '@/types/mail';
import { cidCandidates, cleanCid, inlineImageSource, isImageMimeType } from './emailInlineImages';
import { emailBodyForExport } from './emailExport';
import { escapeHtml } from './html';
import { isSystemAttachment } from './messageAttachments';
import { cleanClipboardHtml, plainTextHtml, type ClipboardPayload } from './selectionClipboard';
import {
  formatThreadParticipantLine,
  renderThreadMarkdown,
  renderThreadText,
  type ThreadExportRenderOptions,
} from './threadExport';

export type CopyFormat = 'rich' | 'markdown' | 'text';
export const COPY_FORMATS: readonly CopyFormat[] = ['rich', 'markdown', 'text'];
export type CopyScope = 'conversation' | 'latest' | 'selection';

export const CLIPBOARD_IMAGE_SCHEME = 'satchel-clipboard:';

export interface CopyImage {
  /** The name it is pasted under; unique within one copy, extension included. */
  fileName: string;
  contentType: string;
  /** A stored attachment, read by the backend. */
  attachmentId: string | null;
  /** A `data:` URL holding the bytes, for a picture inside the document itself. */
  url: string | null;
  /** Something the toast can draw, when the reader has the bytes. */
  preview: string | null;
  /** A stored attachment's size, so the toast fetches only small ones to draw. */
  size: number | null;
}

export interface CopyPayload {
  text: string;
  /** Null when the copy is words only. */
  html: string | null;
  images: CopyImage[];
}

export interface CopyScopeSummary {
  messages: number;
  images: number;
  first: Message | null;
  last: Message | null;
}

/**
 * The messages a scope covers, oldest first. A draft is not mail anyone
 * received, and a message that could not be read has nothing to copy.
 */
export function copyScopeMessages(messages: readonly Message[], scope: 'conversation' | 'latest'): Message[] {
  const sent = messages.filter((message) => !message.isDraft && !message.contentError);
  return scope === 'latest' ? sent.slice(-1) : sent;
}

/** The message's pictures, once each: some senders attach the same part twice. */
function imageAttachments(message: Pick<Message, 'attachments'>): Attachment[] {
  const seen = new Set<string>();
  return message.attachments.filter((attachment) => {
    if (!isImageMimeType(attachment.contentType) || isSystemAttachment(attachment)) return false;
    const key = [attachment.filename.trim().toLowerCase(), attachment.size ?? 0, attachment.contentId ?? ''].join('\u0000');
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
}

export function messageImageCount(message: Pick<Message, 'attachments'>): number {
  return imageAttachments(message).length;
}

export function summarizeCopyScope(messages: readonly Message[], scope: 'conversation' | 'latest'): CopyScopeSummary {
  const covered = copyScopeMessages(messages, scope);
  return {
    messages: covered.length,
    images: covered.reduce((sum, message) => sum + messageImageCount(message), 0),
    first: covered[0] ?? null,
    last: covered.at(-1) ?? null,
  };
}

const EXTENSIONS: Record<string, string> = {
  'image/jpeg': 'jpg',
  'image/jpg': 'jpg',
  'image/pjpeg': 'jpg',
  'image/gif': 'gif',
  'image/webp': 'webp',
  'image/heic': 'heic',
  'image/heif': 'heif',
  'image/bmp': 'bmp',
  'image/tiff': 'tiff',
  'image/svg+xml': 'svg',
  'image/avif': 'avif',
};

/**
 * A plain file name whose extension names the bytes. Mirrors the backend's
 * `safe_file_name`, so the name a Markdown copy refers to is the file's.
 */
export function clipboardFileName(requested: string, contentType: string, index: number): string {
  const base = requested.split(/[/\\]/).at(-1) ?? '';
  // oxlint-disable-next-line no-control-regex
  const cleaned = base.replace(/[\u0000-\u001F\u007F<>:"|?*]/g, '_').trim().replace(/^\.+/, '').trim();
  const extension = EXTENSIONS[contentType.trim().toLowerCase()] ?? 'png';
  const dot = cleaned.lastIndexOf('.');
  const stem = (dot > 0 && cleaned.length - dot - 1 <= 5 ? cleaned.slice(0, dot).trim() : cleaned)
    .slice(0, 80);
  return stem ? `${stem}.${extension}` : `image-${index + 1}.${extension}`;
}

/** Collects one copy's pictures and hands out their indices. */
class ImageCollector {
  readonly images: CopyImage[] = [];
  private readonly byKey = new Map<string, number>();
  private readonly names = new Set<string>();

  private name(requested: string, contentType: string): string {
    const name = clipboardFileName(requested, contentType, this.images.length);
    const dot = name.lastIndexOf('.');
    let candidate = name;
    for (let counter = 2; this.names.has(candidate.toLowerCase()); counter += 1) {
      candidate = `${name.slice(0, dot)} ${counter}${name.slice(dot)}`;
    }
    this.names.add(candidate.toLowerCase());
    return candidate;
  }

  attachment(attachment: Attachment): number {
    const key = `attachment:${attachment.id}`;
    const known = this.byKey.get(key);
    if (known !== undefined) return known;
    const index = this.images.length;
    this.images.push({
      fileName: this.name(attachment.filename, attachment.contentType),
      contentType: attachment.contentType,
      attachmentId: attachment.id,
      url: null,
      preview: inlineImageSource(attachment),
      size: attachment.size,
    });
    this.byKey.set(key, index);
    return index;
  }

  /** A reader's object URL, read through the attachment behind it. */
  origin(url: string, origin: SelectedImageOrigin): number {
    const key = `attachment:${origin.attachmentId}`;
    const known = this.byKey.get(key);
    if (known !== undefined) return known;
    const index = this.images.length;
    this.images.push({
      fileName: this.name(origin.filename, origin.contentType),
      contentType: origin.contentType,
      attachmentId: origin.attachmentId,
      url: null,
      preview: url,
      size: null,
    });
    this.byKey.set(key, index);
    return index;
  }

  /** Bytes inside the document, as a `data:` URL. */
  url(url: string, contentType: string, name: string): number {
    const key = `url:${url}`;
    const known = this.byKey.get(key);
    if (known !== undefined) return known;
    const index = this.images.length;
    this.images.push({ fileName: this.name(name, contentType), contentType, attachmentId: null, url, preview: url, size: null });
    this.byKey.set(key, index);
    return index;
  }

  fileName(index: number): string {
    return this.images[index]?.fileName ?? '';
  }
}

function placeholder(index: number): string {
  return `${CLIPBOARD_IMAGE_SCHEME}${index}`;
}

/** `data:image/png;base64,…` → `image/png`. */
function dataUrlType(url: string): string | null {
  const match = /^data:(image\/[a-z0-9.+-]+)[;,]/i.exec(url);
  return match?.[1]?.toLowerCase() ?? null;
}

function cidLookup(images: readonly Attachment[]): Map<string, Attachment> {
  const known = new Map<string, Attachment>();
  for (const attachment of images) {
    for (const candidate of cidCandidates(attachment)) {
      const key = cleanCid(candidate).toLowerCase();
      if (!known.has(key)) known.set(key, attachment);
    }
  }
  return known;
}

function markdownImage(alt: string, fileName: string): string {
  const label = alt.replace(/[[\]\\]/g, '\\$&');
  const target = fileName.replace(/[\s()<>]/g, (character) => encodeURIComponent(character));
  return `![${label}](${target})`;
}

/** What one message contributes to a copy with pictures, in the copy's format. */
interface MessageImages {
  /** Resolve an `<img>` of the body to a collected picture, or null. */
  resolve(image: Element): number | null;
  /** The message's pictures its body does not show. */
  rest(): number[];
}

function messageImages(message: Message, collector: ImageCollector): MessageImages {
  const images = imageAttachments(message);
  const lookup = cidLookup(images);
  const shown = new Set<string>();
  return {
    resolve(image) {
      const src = image.getAttribute('src')?.trim() ?? '';
      if (/^cid:/i.test(src)) {
        const attachment = lookup.get(cleanCid(src).toLowerCase());
        if (!attachment) return null;
        shown.add(attachment.id);
        return collector.attachment(attachment);
      }
      const type = dataUrlType(src);
      return type ? collector.url(src, type, image.getAttribute('alt') ?? '') : null;
    },
    rest() {
      return images.filter((attachment) => !shown.has(attachment.id)).map((attachment) => collector.attachment(attachment));
    },
  };
}

/** The body as clean HTML, its pictures pointing at their placeholders. */
function richBody(message: Message, pictures: MessageImages): string {
  if (!message.bodyHtml?.trim()) return plainTextHtml(message.bodyText ?? '');
  const doc = new DOMParser().parseFromString(message.bodyHtml, 'text/html');
  for (const image of Array.from(doc.body.querySelectorAll('img'))) {
    const index = pictures.resolve(image);
    if (index !== null) {
      image.setAttribute('src', placeholder(index));
      continue;
    }
    // Remote or unknown: the description stays, the picture does not travel.
    const alt = image.getAttribute('alt')?.trim();
    image.replaceWith(...(alt ? [doc.createTextNode(alt)] : []));
  }
  cleanClipboardHtml(doc.body);
  return doc.body.innerHTML;
}

function imageParagraph(indices: readonly number[], collector: ImageCollector): string {
  if (indices.length === 0) return '';
  const tags = indices.map((index) =>
    `<img src="${placeholder(index)}" alt="${escapeHtml(collector.fileName(index))}">`);
  return `<p>${tags.join(' ')}</p>`;
}

function headerHtml(message: Message, options: ThreadExportRenderOptions): string {
  const cc = formatThreadParticipantLine(message, 'cc');
  const rows: Array<[string, string]> = [
    [options.labels.from, formatThreadParticipantLine(message, 'from')],
    [options.labels.to, formatThreadParticipantLine(message, 'to')],
    ...(cc ? [[options.labels.cc, cc] as [string, string]] : []),
    [options.labels.date, options.formatDate(new Date(message.timestamp))],
  ];
  return `<p>${rows.map(([label, value]) => `<b>${escapeHtml(label)}:</b> ${escapeHtml(value)}`).join('<br>')}</p>`;
}

/** Copy of whole messages: the subject, then each message with its header. */
export function buildMessagesCopy(
  subject: string,
  messages: readonly Message[],
  format: CopyFormat,
  options: ThreadExportRenderOptions,
): CopyPayload {
  if (format === 'text') {
    return { text: renderThreadText(subject, messages, 'conversation', options), html: null, images: [] };
  }
  const collector = new ImageCollector();
  if (format === 'markdown') {
    const text = renderThreadMarkdown(subject, messages, 'conversation', {
      ...options,
      body: (message) => {
        const pictures = messageImages(message, collector);
        const body = emailBodyForExport(message.bodyHtml, message.bodyText ?? '', 'markdown', {
          image: (image) => {
            const index = pictures.resolve(image);
            return index === null ? null : markdownImage(image.getAttribute('alt')?.trim() ?? '', collector.fileName(index));
          },
        });
        const rest = pictures.rest().map((index) => markdownImage('', collector.fileName(index)));
        return [body, rest.join('\n')].filter(Boolean).join('\n\n');
      },
    });
    // Markdown is the text; the HTML exists so an app that attaches pasted
    // pictures (they arrive beside HTML that shows them) finds them.
    const html = collector.images.length
      ? plainTextHtml(text) + imageParagraph(collector.images.map((_, index) => index), collector)
      : null;
    return { text, html, images: collector.images };
  }
  const sections = messages.map((message) => {
    const pictures = messageImages(message, collector);
    const body = richBody(message, pictures);
    return headerHtml(message, options) + body + imageParagraph(pictures.rest(), collector);
  });
  return {
    text: renderThreadText(subject, messages, 'conversation', options),
    html: `<h2>${escapeHtml(subject)}</h2>${sections.join('<hr>')}`,
    images: collector.images,
  };
}

/** Where a selected picture's bytes are: a stored attachment, for the reader's own `blob:` URLs. */
export interface SelectedImageOrigin {
  attachmentId: string;
  contentType: string;
  filename: string;
}

/** A selected `<img>` as a picture Copy can carry, or null (remote, or unknown). */
function selectedImage(
  image: Element,
  originOf: (url: string) => SelectedImageOrigin | null,
  collector: ImageCollector,
): number | null {
  const src = image.getAttribute('src')?.trim() ?? '';
  const alt = image.getAttribute('alt') ?? '';
  const dataType = dataUrlType(src);
  if (dataType) return collector.url(src, dataType, alt);
  const origin = /^blob:/i.test(src) ? originOf(src) : null;
  if (!origin || !isImageMimeType(origin.contentType)) return null;
  return collector.origin(src, origin);
}

/** How many pictures a selection carries along. */
export function selectionImageCount(
  selection: ClipboardPayload,
  originOf: (url: string) => SelectedImageOrigin | null,
): number {
  const collector = new ImageCollector();
  const doc = new DOMParser().parseFromString(`<body>${selection.html}</body>`, 'text/html');
  for (const image of Array.from(doc.body.querySelectorAll('img'))) selectedImage(image, originOf, collector);
  return collector.images.length;
}

/** Copy of a selection: its own words, and the pictures inside it. */
export function buildSelectionCopy(
  selection: ClipboardPayload,
  format: CopyFormat,
  originOf: (url: string) => SelectedImageOrigin | null,
): CopyPayload {
  if (format === 'text') return { text: selection.text, html: null, images: [] };
  const collector = new ImageCollector();
  if (format === 'markdown') {
    const text = emailBodyForExport(selection.html, selection.text, 'markdown', {
      image: (image) => {
        const index = selectedImage(image, originOf, collector);
        return index === null ? null : markdownImage(image.getAttribute('alt')?.trim() ?? '', collector.fileName(index));
      },
    });
    const html = collector.images.length
      ? plainTextHtml(text) + imageParagraph(collector.images.map((_, index) => index), collector)
      : null;
    return { text, html, images: collector.images };
  }
  const doc = new DOMParser().parseFromString(`<body>${selection.html}</body>`, 'text/html');
  for (const image of Array.from(doc.body.querySelectorAll('img'))) {
    const index = selectedImage(image, originOf, collector);
    if (index !== null) {
      image.setAttribute('src', placeholder(index));
      continue;
    }
    const alt = image.getAttribute('alt')?.trim();
    image.replaceWith(...(alt ? [doc.createTextNode(alt)] : []));
  }
  return { text: selection.text, html: doc.body.innerHTML, images: collector.images };
}
