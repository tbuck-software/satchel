import type { BackendDownloadAttachmentResult } from '@/types/messages';
import { attachmentBytes } from './attachmentBytes';

/** Above this, Find downloads a file only when asked. The backend enforces it. */
export const FIND_AUTO_DOWNLOAD_MAX_BYTES = 1_000_000;

/** The types Satchel's own attachment preview shows as text. */
export function isTextMime(mime: string): boolean {
  const type = mime.toLowerCase();
  return type.startsWith('text/') || type === 'application/json';
}

/**
 * A fetched file's text for Find: `null` when it still needs a download the user
 * has to ask for, '' when the bytes belong to another server generation.
 */
export async function findTextOf(
  data: BackendDownloadAttachmentResult | null,
  generation: number | null,
  onStale: () => void,
): Promise<string | null> {
  if (!data) return null;
  if ((data.remote_uidvalidity ?? null) !== generation) {
    onStale();
    return '';
  }
  return new TextDecoder().decode(await attachmentBytes(data));
}
