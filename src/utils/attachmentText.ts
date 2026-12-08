import type { Attachment } from '@/types/mail';

/** Larger text files that are not on disk are downloaded for Find only on request. */
export const FIND_AUTO_DOWNLOAD_MAX_BYTES = 1_000_000;

/** The types Satchel's own attachment preview shows as text. */
export function isTextMime(mime: string): boolean {
  const type = mime.toLowerCase();
  return type.startsWith('text/') || type === 'application/json';
}

/**
 * When Find reads a file's text: after typing, only on request, or never. The
 * preview has no size limit, so neither does a file asked for or already local.
 */
export function findReading(
  attachment: Pick<Attachment, 'contentType' | 'size' | 'cachedPath'>,
): 'auto' | 'onRequest' | null {
  if (!isTextMime(attachment.contentType)) return null;
  return attachment.cachedPath || attachment.size <= FIND_AUTO_DOWNLOAD_MAX_BYTES ? 'auto' : 'onRequest';
}
