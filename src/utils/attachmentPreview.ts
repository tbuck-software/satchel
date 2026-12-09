import { isTextMime } from './attachmentText';

/**
 * What Satchel's own preview can show for a file, decided before it opens.
 *
 * The preview modal and the open buttons both ask this, so a file without a
 * preview is saved on click instead of opening a modal that says so.
 */
export type AttachmentPreviewKind = 'image' | 'pdf' | 'text' | 'message' | 'archive';

/** The kinds a file inside an archive can be shown as. */
export type ArchiveEntryPreviewKind = Extract<AttachmentPreviewKind, 'image' | 'pdf' | 'text'>;

const ARCHIVE_MIME_TYPES = new Set([
  'application/zip',
  'application/x-zip',
  'application/x-zip-compressed',
  'multipart/x-zip',
]);

const MESSAGE_MIME_TYPES = new Set(['message/rfc822', 'application/vnd.ms-outlook']);

const IMAGE_MIME_BY_EXTENSION: Record<string, string> = {
  png: 'image/png',
  jpg: 'image/jpeg',
  jpeg: 'image/jpeg',
  gif: 'image/gif',
  webp: 'image/webp',
  bmp: 'image/bmp',
  avif: 'image/avif',
  svg: 'image/svg+xml',
};

const TEXT_EXTENSIONS = new Set([
  'txt', 'text', 'md', 'markdown', 'csv', 'tsv', 'log', 'json', 'xml', 'yaml', 'yml',
  'toml', 'ini', 'conf', 'cfg', 'properties', 'env', 'sql', 'diff', 'patch',
  'html', 'htm', 'css', 'js', 'mjs', 'ts', 'py', 'rb', 'rs', 'go', 'java', 'kt',
  'swift', 'c', 'h', 'cpp', 'hpp', 'cs', 'php', 'sh', 'ics', 'vcf',
]);

function extensionOf(filename: string | null | undefined): string {
  const name = (filename ?? '').trim().toLowerCase();
  const leaf = name.slice(Math.max(name.lastIndexOf('/'), name.lastIndexOf('\\')) + 1);
  const dot = leaf.lastIndexOf('.');
  return dot > 0 ? leaf.slice(dot + 1) : '';
}

function kindFromExtension(extension: string): AttachmentPreviewKind | null {
  if (extension in IMAGE_MIME_BY_EXTENSION) return 'image';
  if (extension === 'pdf') return 'pdf';
  if (TEXT_EXTENSIONS.has(extension)) return 'text';
  if (extension === 'eml' || extension === 'msg') return 'message';
  if (extension === 'zip') return 'archive';
  return null;
}

function kindFromMime(mime: string): AttachmentPreviewKind | null {
  if (mime.startsWith('image/')) return 'image';
  if (mime === 'application/pdf') return 'pdf';
  if (isTextMime(mime)) return 'text';
  if ([...MESSAGE_MIME_TYPES].some((type) => mime.startsWith(type))) return 'message';
  if (ARCHIVE_MIME_TYPES.has(mime)) return 'archive';
  return null;
}

/** The declared type wins; the extension speaks only where the type says nothing. */
export function attachmentPreviewKind(
  mimeType: string | null | undefined,
  filename: string | null | undefined,
): AttachmentPreviewKind | null {
  const mime = (mimeType ?? '').split(';')[0]!.trim().toLowerCase();
  const fromMime = kindFromMime(mime);
  if (fromMime) return fromMime;
  if (mime && mime !== 'application/octet-stream') return null;
  return kindFromExtension(extensionOf(filename));
}

/** Entries carry no type, only a name; nested messages and archives stay closed. */
export function archiveEntryPreviewKind(name: string): ArchiveEntryPreviewKind | null {
  const kind = kindFromExtension(extensionOf(name));
  return kind === 'image' || kind === 'pdf' || kind === 'text' ? kind : null;
}

export function imageMimeForName(name: string): string {
  return IMAGE_MIME_BY_EXTENSION[extensionOf(name)] ?? 'application/octet-stream';
}
