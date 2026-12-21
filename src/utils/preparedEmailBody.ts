import type { Attachment } from '@/types/mail';
import { blockRemoteImagesInDocument } from '@/composables/useImagePolicy';
import {
  extractHtmlBody,
  extractPlainTextBody,
  normalizePlainTextIndent,
  type BodyExtraction,
  type QuotePart,
} from '@/utils/emailQuotes';
import { createInlineImageUrls, resolveInlineImageReferences, showInlineImageTile } from '@/utils/emailInlineImages';
import { buildIsolatedDocument, htmlToPlainText } from '@/utils/emailDocument';
import { prefersLightSheet } from '@/utils/emailAppearance';
import { provisionalLinkAnswers, publicSuffixTableLoaded } from '@/utils/externalLinks';
import { hasMeaningfulMarkdown } from '@/utils/safeMarkdown';

export interface EmailBodyInput {
  html?: string;
  text?: string;
  attachments: readonly Attachment[];
  normalizeQuotes: boolean;
  /** Names a `cid:` image whose part is gone. */
  missingImageLabel: string;
  /** Images without bytes are still on their way, rather than gone. */
  inlineImagesLoading?: boolean;
}

export interface DocumentOptions {
  autoDark: boolean;
  allowRemoteImages: boolean;
}

export interface PreparedDocument {
  html: string;
  blockedCount: number;
}

/**
 * Everything the reader derives from one body, computed on first use.
 *
 * Quote extraction, the plain-text fallback and the isolated document each
 * parse the HTML; a renderer that remounts (scrolled back into view, thread
 * reopened) reuses them instead of parsing again. Opening an HTML message in
 * its HTML view parses it twice: once for the quotes, once for the document.
 */
export interface PreparedEmailBody {
  readonly extracted: BodyExtraction;
  readonly plainText: string;
  /** Lexes `plainText` as Markdown on first read; for an HTML body that costs a parse of its own. */
  readonly markdownAvailable: boolean;
  /** A newsletter page the dark reader shows on a light sheet; parses on first read. */
  readonly lightSheet: boolean;
  document(options: DocumentOptions): PreparedDocument;
  quoteDocument(part: QuotePart, options: DocumentOptions): string;
  /**
   * Keeps the object URLs of the body's inline images alive until the returned
   * release runs. The cache holds the body while it is cached, a renderer while
   * it shows it; the URLs are revoked once neither does.
   */
  retain(): () => void;
}

type InlineAttachmentInput = Pick<Attachment, 'id' | 'contentId' | 'contentType' | 'filename' | 'dataUrl'>;

interface CacheEntry {
  signature: string;
  attachments: InlineAttachmentInput[];
  html: string | undefined;
  text: string | undefined;
  body: PreparedEmailBody;
  size: number;
  release: () => void;
}

/**
 * A built document, and whether a link in it was assessed before the
 * public-suffix table arrived. Such a document is built again once the table
 * is there, so its link warnings do not outlive the wait.
 */
interface BuiltDocument<T> {
  value: T;
  provisional: boolean;
}

const MAX_ENTRIES = 48;
const MAX_CHARS = 24_000_000;
const cache = new Map<string, CacheEntry>();
let cachedChars = 0;

function inlineAttachmentInputs(input: EmailBodyInput): InlineAttachmentInput[] {
  if (!input.html || !/cid:/i.test(input.html)) return [];
  // Save exact inputs, including equal-length byte replacements. Copying the
  // fields also prevents an in-place attachment edit from changing the snapshot.
  return input.attachments.map(({ id, contentId, contentType, filename, dataUrl }) => (
    { id, contentId, contentType, filename, dataUrl }
  ));
}

function sameInlineAttachments(left: InlineAttachmentInput[], right: InlineAttachmentInput[]): boolean {
  return left.length === right.length && left.every((part, index) => {
    const other = right[index]!;
    return part.id === other.id && part.contentId === other.contentId
      && part.contentType === other.contentType && part.filename === other.filename
      && part.dataUrl === other.dataUrl;
  });
}

function createPreparedBody(input: EmailBodyInput, onGrow: (chars: number) => void): PreparedEmailBody {
  // `cid:` references stay as they are through quote extraction, the image
  // blocker and the presentation passes; `buildIsolatedDocument` resolves them
  // last, in the tree it serializes anyway.
  let extracted: BodyExtraction;
  if (!input.normalizeQuotes) {
    extracted = {
      currentHtml: input.html,
      currentText: normalizePlainTextIndent(input.text || ''),
      quotes: [],
    };
  } else if (input.html?.trim()) {
    extracted = extractHtmlBody(input.html);
  } else {
    extracted = extractPlainTextBody(input.text || '');
  }
  onGrow(extracted.currentHtml?.length ?? 0);

  const inlineImages = createInlineImageUrls();
  const attachments = [...input.attachments];
  const resolveInlineImages = input.html && /cid:/i.test(input.html)
    ? (roots: Element[]) => {
      resolveInlineImageReferences(roots, attachments, {
        attachmentsResolved: !input.inlineImagesLoading,
        missingSource: '',
        keepPendingAttachments: false,
        showUnresolved: (image, state) => showInlineImageTile(image, state, input.missingImageLabel),
        sourceFor: inlineImages.sourceFor,
      });
    }
    : undefined;
  let holders = 0;

  let plainText: string | undefined;
  let markdownAvailable: boolean | undefined;
  let lightSheet: boolean | undefined;
  const documents = new Map<string, BuiltDocument<PreparedDocument>>();
  const quoteDocuments = new Map<string, BuiltDocument<string>>();
  const optionKey = (options: DocumentOptions) =>
    `${options.autoDark ? 'dark' : 'light'}:${options.allowRemoteImages ? 'remote' : 'blocked'}`;

  function built<T>(
    cache: Map<string, BuiltDocument<T>>,
    key: string,
    build: () => T,
    size: (value: T) => number,
  ): T {
    const existing = cache.get(key);
    // The table check is a reactive read, so a computed showing a provisional
    // document evaluates again when the table arrives.
    if (existing && !(existing.provisional && publicSuffixTableLoaded())) return existing.value;
    const answersBefore = provisionalLinkAnswers();
    const value = build();
    cache.set(key, { value, provisional: provisionalLinkAnswers() !== answersBefore });
    if (!existing) onGrow(size(value));
    return value;
  }

  return {
    extracted,
    get plainText() {
      if (plainText === undefined) {
        const text = extracted.currentText;
        plainText = text.trim() ? text : htmlToPlainText(extracted.currentHtml || '');
      }
      return plainText;
    },
    get markdownAvailable() {
      markdownAvailable ??= hasMeaningfulMarkdown(this.plainText);
      return markdownAvailable;
    },
    get lightSheet() {
      lightSheet ??= prefersLightSheet(extracted.currentHtml || '');
      return lightSheet;
    },
    document(options) {
      return built(documents, optionKey(options), () => {
        const source = extracted.currentHtml || '';
        let blockedCount = 0;
        const block = options.allowRemoteImages
          ? undefined
          : (doc: Document) => { blockedCount = blockRemoteImagesInDocument(doc); };
        const html = source ? buildIsolatedDocument(source, options.autoDark, resolveInlineImages, block) : '';
        return { html, blockedCount };
      }, (prepared) => prepared.html.length);
    },
    quoteDocument(part, options) {
      return built(quoteDocuments, `${part.id}:${optionKey(options)}`, () => {
        const source = part.html ?? '';
        return source
          ? buildIsolatedDocument(
              source,
              options.autoDark,
              resolveInlineImages,
              options.allowRemoteImages ? undefined : blockRemoteImagesInDocument,
            )
          : '';
      }, (prepared) => prepared.length);
    },
    retain() {
      holders += 1;
      let held = true;
      return () => {
        if (!held) return;
        held = false;
        holders -= 1;
        if (holders > 0) return;
        inlineImages.revoke();
        // Built documents point at the revoked URLs. Should the body be asked
        // again, it builds afresh, with data URLs.
        documents.clear();
        quoteDocuments.clear();
      };
    },
  };
}

function evict(key: string) {
  const entry = cache.get(key);
  if (!entry) return;
  cachedChars -= entry.size;
  cache.delete(key);
  entry.release();
}

function enforceBudget(protectedKey: string) {
  for (const key of cache.keys()) {
    if (cache.size <= MAX_ENTRIES && cachedChars <= MAX_CHARS) return;
    if (key !== protectedKey) evict(key);
  }
}

/**
 * The prepared body for one message, shared by every renderer that shows it.
 * Without a `cacheKey` (a file viewer, a preview) nothing is kept.
 */
export function prepareEmailBody(cacheKey: string | undefined, input: EmailBodyInput): PreparedEmailBody {
  if (!cacheKey) return createPreparedBody(input, () => {});

  const key = `${cacheKey}\u0000${input.normalizeQuotes ? 'quotes' : 'flat'}`;
  const attachments = inlineAttachmentInputs(input);
  const loading = Boolean(input.inlineImagesLoading) && /cid:/i.test(input.html ?? '');
  const signature = `${loading ? 'loading' : 'settled'}:${input.missingImageLabel}`;
  const existing = cache.get(key);
  if (
    existing
    && existing.html === input.html
    && existing.text === input.text
    && existing.signature === signature
    && sameInlineAttachments(existing.attachments, attachments)
  ) {
    // Re-insert to keep the map in least-recently-used order.
    cache.delete(key);
    cache.set(key, existing);
    return existing.body;
  }
  evict(key);

  const entry: CacheEntry = {
    signature,
    attachments,
    html: input.html,
    text: input.text,
    size: 0,
    body: undefined as unknown as PreparedEmailBody,
    release: () => {},
  };
  entry.body = createPreparedBody(input, (chars) => {
    entry.size += chars;
    if (cache.get(key) === entry) {
      cachedChars += chars;
      enforceBudget(key);
    }
  });
  entry.release = entry.body.retain();
  cache.set(key, entry);
  cachedChars += entry.size;
  enforceBudget(key);
  return entry.body;
}

export function preparedEmailBodyStats(): { entries: number; chars: number } {
  return { entries: cache.size, chars: cachedChars };
}

export function clearPreparedEmailBodies(): void {
  const entries = [...cache.values()];
  cache.clear();
  cachedChars = 0;
  for (const entry of entries) entry.release();
}
