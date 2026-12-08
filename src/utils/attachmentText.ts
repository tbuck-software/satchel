import type { Attachment } from '@/types/mail';

/** Larger text files are searched by name only, so opening Find stays cheap. */
export const FIND_ATTACHMENT_MAX_BYTES = 1_000_000;

/** The types Satchel's own attachment preview shows as text. */
export function isTextMime(mime: string): boolean {
  const type = mime.toLowerCase();
  return type.startsWith('text/') || type === 'application/json';
}

export function isSearchableTextAttachment(attachment: Pick<Attachment, 'contentType' | 'size'>): boolean {
  return isTextMime(attachment.contentType) && attachment.size <= FIND_ATTACHMENT_MAX_BYTES;
}
