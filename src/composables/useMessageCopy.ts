import { ref } from 'vue';
import { useI18n } from 'vue-i18n';
import type { Message } from '@/types/mail';
import { createPersistedSlot, persistence } from '@/persistence';
import { backendCommandsAvailable } from '@/services/backend/core';
import { backendDownloadAttachment } from '@/services/backend/messages';
import { backendWriteRichClipboard } from '@/services/backend/system';
import { writeClipboardText } from '@/services/clipboard';
import { useMessagesStore } from '@/stores/messages';
import { useToast } from '@/composables/useToast';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { inlineImageOrigin } from '@/utils/emailInlineImages';
import { activeMailFrame, activeMailFrameSelection } from '@/utils/mailFrameSelection';
import { readerSelectionClipboard, selectionClipboard, type ClipboardPayload } from '@/utils/selectionClipboard';
import {
  buildMessagesCopy,
  buildSelectionCopy,
  COPY_FORMATS,
  selectionImageCount,
  type CopyFormat,
  type CopyImage,
  type CopyPayload,
} from '@/utils/threadCopy';
import type { ThreadExportRenderOptions } from '@/utils/threadExport';

const TOAST_THUMBNAILS = 3;
/** The attachment card's bound: past it a thumbnail costs more than it shows. */
const THUMBNAIL_MAX_BYTES = 2_000_000;
/** Well past the toast's own timeout, and past a hover that holds it. */
const THUMBNAIL_LIFETIME_MS = 120_000;

const copyFormatSlot = createPersistedSlot<CopyFormat>('satchel.copyFormat', {
  fallback: () => 'rich',
  decode: (stored) => (COPY_FORMATS.includes(stored as CopyFormat) ? stored as CopyFormat : undefined),
  encode: (format) => format,
});

/** The format the copy menu shows chosen: the last one used, With images at first. */
export const copyFormat = ref<CopyFormat>(persistence.read(copyFormatSlot));

export function chooseCopyFormat(format: CopyFormat) {
  copyFormat.value = format;
  // Without storage (private mode) the choice lasts until the window closes.
  persistence.write(copyFormatSlot, format);
}

/** A text selection in an open mail, read when the copy menu opens. */
export interface CopySelection {
  payload: ClipboardPayload;
  images: number;
  /** The selection's first words, for the menu row. */
  excerpt: string;
}

/**
 * The selection in the active mail frame, or inside the reader's own text
 * (plain-text bodies). Opening a menu leaves both alone.
 */
export function readCopySelection(): CopySelection | null {
  const frameSelection = activeMailFrameSelection(activeMailFrame());
  const payload = (frameSelection ? selectionClipboard(frameSelection) : null)
    ?? readerSelectionClipboard(typeof document === 'undefined' ? null : document.getSelection());
  if (!payload) return null;
  const words = payload.text.replace(/\s+/g, ' ').trim();
  if (!words) return null;
  return {
    payload,
    images: selectionImageCount(payload, inlineImageOrigin),
    excerpt: words.length > 48 ? `${words.slice(0, 47).trimEnd()}…` : words,
  };
}

/**
 * Copy for the reader: whole messages or a selection, in one of three
 * formats, with a receipt that says what is on the clipboard now.
 */
export function useMessageCopy() {
  const { t, d } = useI18n();
  const toast = useToast();
  const messagesStore = useMessagesStore();

  function exportOptions(): ThreadExportRenderOptions {
    return {
      labels: { from: t('common.from'), to: t('common.to'), cc: t('common.cc'), date: t('common.date') },
      formatDate: (date: Date) => d(date, 'dateTime'),
    };
  }

  /** Writes the payload; answers how many pictures reached the clipboard. */
  async function write(payload: CopyPayload): Promise<{ images: number; dropped: number }> {
    if (!payload.html && payload.images.length === 0) {
      await writeClipboardText(payload.text);
      return { images: 0, dropped: 0 };
    }
    if (!backendCommandsAvailable()) {
      await writeClipboardText(payload.text);
      return { images: 0, dropped: payload.images.length };
    }
    const result = await backendWriteRichClipboard({
      text: payload.text,
      html: payload.html,
      images: payload.images.map((image) => ({
        file_name: image.fileName,
        mime_type: image.contentType,
        attachment_id: image.attachmentId,
        data_base64: image.url ? image.url.slice(image.url.indexOf(',') + 1) : null,
      })),
    });
    return { images: result.images, dropped: payload.images.length - result.images };
  }

  /*
   * The toast draws up to three of the copied pictures. One the reader has
   * not drawn (a picture attached, not shown in the body) loads the way its
   * attachment card does: small ones only, as an object URL freed once the
   * toast is long gone.
   */
  async function toastThumbnails(images: readonly CopyImage[]): Promise<string[]> {
    const drawn = await Promise.all(images.slice(0, TOAST_THUMBNAILS).map(async (image) => {
      if (image.preview) return image.preview;
      if (!image.attachmentId || image.size === null || image.size > THUMBNAIL_MAX_BYTES) return null;
      if (!image.contentType.startsWith('image/') || image.contentType.includes('svg')) return null;
      try {
        const data = await backendDownloadAttachment(image.attachmentId);
        const { attachmentBytes } = await import('@/utils/attachmentBytes');
        const bytes = await attachmentBytes(data);
        const url = URL.createObjectURL(new Blob([bytes as BlobPart], { type: image.contentType }));
        setTimeout(() => URL.revokeObjectURL(url), THUMBNAIL_LIFETIME_MS);
        return url;
      } catch {
        return null;
      }
    }));
    return drawn.filter((url): url is string => Boolean(url));
  }

  function receipt(what: string, format: CopyFormat, written: { images: number; dropped: number }): string {
    const subject = written.images > 0 && format !== 'text'
      ? `${what} · ${t('thread.copy.count.images', { count: written.images })}`
      : what;
    if (format === 'text') return t('thread.copy.toast.text', { what: subject });
    if (written.images === 0 && written.dropped > 0) return t('thread.copy.toast.withoutImages', { what: subject });
    const done = format === 'markdown'
      ? t('thread.copy.toast.markdown', { what: subject })
      : t('thread.copy.toast.rich', { what: subject });
    return written.dropped > 0 && written.images > 0
      ? `${done} · ${t('thread.copy.toast.skipped', { count: written.dropped })}`
      : done;
  }

  async function run(what: string, format: CopyFormat, build: () => Promise<CopyPayload>) {
    try {
      const payload = await build();
      const written = await write(payload);
      const thumbnails = written.images > 0 && format !== 'text' ? await toastThumbnails(payload.images) : [];
      toast.success(receipt(what, format, written), { thumbnails });
    } catch (error) {
      toast.error(t('thread.copy.failed', { error: backendErrorLabel(error) }));
    }
  }

  /** Whole messages of one thread, oldest first; bodies load first where they are missing. */
  function copyMessages(subject: string, threadId: string, messages: readonly Message[], format: CopyFormat) {
    const what = t('thread.copy.count.mails', { count: messages.length });
    return run(what, format, async () => {
      const complete = await messagesStore.messagesForExport(threadId, messages.map((message) => message.id));
      return buildMessagesCopy(subject, complete, format, exportOptions());
    });
  }

  function copySelection(selection: CopySelection, format: CopyFormat) {
    return run(t('thread.copy.scope.selection'), format, async () =>
      buildSelectionCopy(selection.payload, format, inlineImageOrigin));
  }

  return { copyMessages, copySelection };
}
