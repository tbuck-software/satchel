import { onBeforeUnmount, watch, type Ref } from 'vue';
import {
  BACKUP_HEARTBEAT_MS,
  MAX_BACKUP_HTML_CHARS,
  composerBackupPersistence,
  type BackupAttachment,
  type ComposerBackup,
  type ComposerBackupContent,
} from '@/persistence/composerBackup';
import {
  backendMissingRecoveryAttachments,
  backendReadRecoveryAttachment,
  backendReleaseRecoveryAttachments,
  backendStageRecoveryAttachment,
} from '@/services/backend/composer';
import type { BackendOutgoingAttachment } from '@/types/composer';
import {
  attachmentContentId,
  attachmentSignature,
  hasMeaningfulComposerContent,
} from '@/utils/composerDraftState';
import { deferredChangeTracker } from '@/utils/deferredChangeTracker';

export interface ComposerLocalBackupOptions {
  enabled: Ref<boolean>;
  draftId: Ref<string | null>;
  content: () => ComposerBackupContent;
  attachments?: () => readonly BackendOutgoingAttachment[];
  /** `attachmentSignature` of what the draft row holds; `null` when unsure. */
  savedAttachments?: () => string | null;
  hasMeaningfulContent?: () => boolean;
  debounceMs?: number;
}

function reference(attachment: BackendOutgoingAttachment): BackupAttachment {
  return {
    id: attachmentContentId(attachment),
    filename: attachment.filename,
    mime_type: attachment.mime_type,
    content_id: attachment.content_id ?? null,
    inline: Boolean(attachment.inline),
  };
}

/**
 * Keeps a device-local copy of what the composer holds until the draft is on
 * disk. Written ~300 ms after typing pauses; cleared once a save has caught up.
 */
export function useComposerLocalBackup(options: ComposerLocalBackupOptions) {
  const key = `composer-${crypto.randomUUID()}`;
  let heartbeat: ReturnType<typeof setInterval> | null = null;
  let stored = false;
  /** Whether files may be staged under `key`. */
  let hasFiles = false;
  /** Stage and release calls in order; resolves to whether the last one worked. */
  let files = Promise.resolve(true);
  const attachments = () => options.attachments?.() ?? [];

  function queue(task: () => Promise<void>) {
    files = files.then(task).then(() => true, (error) => {
      console.warn('recovery files not updated', error);
      return false;
    });
  }

  /** Stages whatever of the copy's files is not on disk; none without `current`. */
  function stage(current: readonly BackendOutgoingAttachment[] | null) {
    queue(async () => {
      if (!current) {
        if (!hasFiles) return;
        await backendReleaseRecoveryAttachments(key);
        hasFiles = false;
        return;
      }
      if (current.length === 0) return;
      hasFiles = true;
      const contents = new Map(current.map((file) => [attachmentContentId(file), file.content_base64]));
      // Asked every time: a file staged earlier may have been cleaned up since.
      for (const id of await backendMissingRecoveryAttachments(key, [...contents.keys()])) {
        await backendStageRecoveryAttachment(key, id, contents.get(id)!);
      }
    });
  }

  function stopHeartbeat() {
    if (heartbeat === null) return;
    clearInterval(heartbeat);
    heartbeat = null;
  }

  /** `everyFile` names the attachments even if the draft row should have them. */
  function writeNow(content = options.content(), everyFile = false) {
    const current = attachments();
    if (!(options.hasMeaningfulContent?.()
      ?? hasMeaningfulComposerContent({ ...content, attachments: current }))) {
      clear();
      return;
    }
    const saved = options.savedAttachments ? options.savedAttachments() : attachmentSignature([]);
    const unsaved = everyFile || attachmentSignature(current) !== saved ? current : null;
    stored = composerBackupPersistence.write({
      key,
      draftId: options.draftId.value,
      savedAt: new Date().toISOString(),
      aliveAt: Date.now(),
      content,
      ...(unsaved ? { attachments: unsaved.map(reference) } : {}),
    });
    // The copy is stored first, so no sweep sees files nothing names.
    if (stored) stage(unsaved);
    if (stored && heartbeat === null) {
      heartbeat = setInterval(() => composerBackupPersistence.touch(key), BACKUP_HEARTBEAT_MS);
    }
  }

  // Serialising the content happens once typing pauses, not per keystroke.
  const changes = deferredChangeTracker(
    () => JSON.stringify([options.content(), attachmentSignature(attachments())]),
    () => {
      if (options.enabled.value) writeNow();
    },
    options.debounceMs ?? 300,
  );
  watch(options.enabled, (enabled) => {
    if (enabled) changes.rebaseline();
  }, { flush: 'sync' });
  // A file is staged when the composer takes it; typing must not put that off.
  watch(() => attachmentSignature(attachments()), () => {
    if (options.enabled.value) writeNow();
  });

  /** Writes a pending change now — the page may not get another chance. */
  function flush() {
    changes.settle();
  }

  /**
   * Writes the editor's content now, with every attachment. A quit requires a
   * complete, stored copy.
   */
  async function keep(): Promise<boolean> {
    changes.settle();
    const content = options.content();
    writeNow(content, true);
    const complete = stored && (content.bodyHtml?.length ?? 0) <= MAX_BACKUP_HTML_CHARS;
    return (await files) && complete;
  }

  /** The draft on disk has caught up with the editor. */
  function clear() {
    changes.rebaseline();
    stopHeartbeat();
    if (stored) composerBackupPersistence.remove(key);
    stored = false;
    stage(null);
  }

  /** A copy a closed composer left behind, for this draft or, without one, any. */
  function findOrphan(draftId: string | null): ComposerBackup | null {
    return composerBackupPersistence.findOrphan({ draftId });
  }

  /** Whether restoring `backup` would leave the attachments as they are. */
  function sameAttachments(backup: ComposerBackup): boolean {
    return !backup.attachments
      || JSON.stringify(backup.attachments) === JSON.stringify(attachments().map(reference));
  }

  /**
   * The files of a copy, from the composer where it already has them, else the
   * staged ones. `missing` names the ones that are gone.
   */
  async function readAttachments(backup: ComposerBackup) {
    const missing: string[] = [];
    const held = new Map(attachments().map((file) => [attachmentContentId(file), file.content_base64]));
    const restored = await Promise.all((backup.attachments ?? []).map(
      async ({ id, ...attachment }): Promise<BackendOutgoingAttachment | null> => {
        const loaded = held.get(id);
        if (loaded !== undefined) return { ...attachment, content_base64: loaded };
        try {
          const content_base64 = await backendReadRecoveryAttachment(backup.key, id);
          return { ...attachment, content_base64 };
        } catch (error) {
          console.warn('recovery file not readable', error);
          missing.push(attachment.filename);
          return null;
        }
      },
    ));
    return {
      restored: restored.filter((file): file is BackendOutgoingAttachment => file !== null),
      missing,
    };
  }

  function discardOrphan(backup: ComposerBackup) {
    composerBackupPersistence.remove(backup.key);
    if (backup.attachments) queue(() => backendReleaseRecoveryAttachments(backup.key));
  }

  const onPageHide = () => flush();
  if (typeof window !== 'undefined') window.addEventListener('pagehide', onPageHide);

  onBeforeUnmount(() => {
    if (typeof window !== 'undefined') window.removeEventListener('pagehide', onPageHide);
    flush();
    // A copy that outlives the composer becomes an orphan the next one offers.
    stopHeartbeat();
  });

  return { flush, keep, clear, findOrphan, sameAttachments, readAttachments, discardOrphan };
}
