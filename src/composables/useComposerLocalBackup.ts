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
  base64ByteLength,
  hasMeaningfulComposerContent,
} from '@/utils/composerDraftState';
import { deferredChangeTracker } from '@/utils/deferredChangeTracker';

export interface ComposerLocalBackupOptions {
  enabled: Ref<boolean>;
  draftId: Ref<string | null>;
  content: () => ComposerBackupContent;
  attachments?: () => readonly BackendOutgoingAttachment[];
  /** The draft revision the editor's content builds on. */
  baseRevision?: () => number | null;
  /** The draft changed elsewhere; restoring must not write over it. */
  conflict?: () => boolean;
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
  /** This composer has an entry in storage, possibly an older one than the last write. */
  let hasEntry = false;
  /** The latest write reached storage. */
  let written = false;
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
      const expected = [...contents].map(([id, content]) => ({ id, size: base64ByteLength(content) }));
      for (const id of await backendMissingRecoveryAttachments(key, expected)) {
        await backendStageRecoveryAttachment(key, id, contents.get(id)!);
      }
    });
  }

  function stopHeartbeat() {
    if (heartbeat === null) return;
    clearInterval(heartbeat);
    heartbeat = null;
  }

  function writeNow(content = options.content()) {
    const current = attachments();
    if (!(options.hasMeaningfulContent?.()
      ?? hasMeaningfulComposerContent({ ...content, attachments: current }))) {
      caughtUp();
      return;
    }
    written = composerBackupPersistence.write({
      key,
      draftId: options.draftId.value,
      savedAt: new Date().toISOString(),
      aliveAt: Date.now(),
      content,
      attachments: current.map(reference),
      baseRevision: options.baseRevision?.() ?? null,
      conflict: options.conflict?.() ?? false,
    });
    if (!written) return;
    hasEntry = true;
    // The copy is stored first, so no sweep sees files nothing names.
    stage(current);
    heartbeat ??= setInterval(() => composerBackupPersistence.touch(key), BACKUP_HEARTBEAT_MS);
  }

  /** Everything a copy is made of. */
  const editorState = () => JSON.stringify([
    options.content(),
    attachmentSignature(attachments()),
    options.baseRevision?.() ?? null,
    options.conflict?.() ?? false,
  ]);

  // Serialising the content happens once typing pauses, not per keystroke.
  const changes = deferredChangeTracker(
    editorState,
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
   * Writes the editor's content now. A quit that cannot save the draft relies
   * on `true`: the copy is stored and every file it names is on disk.
   */
  async function keep(): Promise<boolean> {
    // What changes while files are staged has to be kept too; give up if it never settles.
    for (let attempt = 0; attempt < 5; attempt += 1) {
      changes.settle();
      const state = editorState();
      const content = options.content();
      writeNow(content);
      const complete = written && (content.bodyHtml?.length ?? 0) <= MAX_BACKUP_HTML_CHARS;
      const staging = files;
      const staged = await staging;
      if (files === staging && editorState() === state) return staged && complete;
    }
    return false;
  }

  /** The draft on disk has caught up. Staged files stay for the next copy. */
  function caughtUp() {
    changes.rebaseline();
    stopHeartbeat();
    if (hasEntry && composerBackupPersistence.remove(key)) hasEntry = false;
    written = false;
  }

  /** The composer is done with its content: sent, discarded or closed. */
  function clear() {
    caughtUp();
    releaseUnnamed();
  }

  /** Files stay for as long as an entry may name them. */
  function releaseUnnamed() {
    if (!hasEntry) stage(null);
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
   * The files of a copy, from the editor or its base draft where available,
   * else the staged ones. `missing` names the ones that are gone.
   */
  async function readAttachments(backup: ComposerBackup, baseAttachments: readonly BackendOutgoingAttachment[] = []) {
    const missing: string[] = [];
    const held = new Map([...attachments(), ...baseAttachments].map((file) => [attachmentContentId(file), file.content_base64]));
    const restored = await Promise.all((backup.attachments ?? []).map(
      async ({ id, ...attachment }): Promise<BackendOutgoingAttachment | null> => {
        const loaded = held.get(id);
        if (loaded !== undefined) return { ...attachment, content_base64: loaded };
        try {
          const content_base64 = await backendReadRecoveryAttachment(backup.key, id);
          const file = { ...attachment, content_base64 };
          // The id names the content, so a file changed on disk is not re-attached short.
          if (attachmentContentId(file) === id) return file;
          missing.push(attachment.filename);
          return null;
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
    if (!composerBackupPersistence.remove(backup.key)) return;
    if (backup.attachments) queue(() => backendReleaseRecoveryAttachments(backup.key));
  }

  const onPageHide = () => flush();
  if (typeof window !== 'undefined') window.addEventListener('pagehide', onPageHide);

  onBeforeUnmount(() => {
    if (typeof window !== 'undefined') window.removeEventListener('pagehide', onPageHide);
    flush();
    // A copy that outlives the composer becomes an orphan the next one offers.
    stopHeartbeat();
    releaseUnnamed();
  });

  return { flush, keep, caughtUp, clear, findOrphan, sameAttachments, readAttachments, discardOrphan };
}
