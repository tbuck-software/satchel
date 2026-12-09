import {
  onBeforeUnmount,
  ref,
  watch,
  type Ref,
} from 'vue';
import type { BackendDraft, BackendDraftInput } from '@/types/composer';
import { backendErrorKey, translateBackendError } from '@/utils/backendErrors';
import { createCoalescingRunner } from '@/utils/coalescingRunner';
import { composerDraftInputSnapshot, hasMeaningfulComposerContent } from '@/utils/composerDraftState';
import { deferredChangeTracker } from '@/utils/deferredChangeTracker';
import { backendErrorLabel } from '@/utils/backendErrorLabels';

export type ComposerStatusTone = 'info' | 'success' | 'warning' | 'error';

/**
 * What the composer footer says, and how loudly.
 *
 * The tone is carried rather than derived at the call site: a failed send and a
 * saved draft used to be the same grey line, which is how a message that never
 * left could look like progress.
 */
export interface ComposerStatus {
  tone: ComposerStatusTone;
  text: string;
  /** Raw backend text for the collapsed technical details, if it adds anything. */
  raw?: string | null;
}

export type ComposerDraftTranslator = (
  key: string,
  params?: Record<string, string | number>,
) => string;

export interface ComposerDraftPersistenceAdapter {
  save(input: BackendDraftInput): Promise<BackendDraft | null>;
  remove(id: string): Promise<boolean | void>;
}

export interface ComposerDraftPersistenceOptions {
  initialized: Ref<boolean>;
  sending: Ref<boolean>;
  status: Ref<ComposerStatus | null>;
  buildInput: () => Omit<BackendDraftInput, 'id' | 'expectedRevision'> | null;
  drafts: ComposerDraftPersistenceAdapter;
  /** Text entered in a notification is already a user edit at mount time. */
  initialContentUnsaved?: () => boolean;
  hasMeaningfulContent?: () => boolean;
  /** A restored draft stays in local recovery storage until a sender is chosen. */
  canSave?: () => boolean;
  t: ComposerDraftTranslator;
  autosaveIntervalMs?: number;
  /** How long typing has to pause before the draft is compared again. */
  changeCheckDelayMs?: number;
  /** A save landed and nothing changed while it ran: the disk has caught up. */
  onCaughtUp?: () => void;
  /** A save landed; `input` is exactly what is on disk now. */
  onSaved?: (input: Omit<BackendDraftInput, 'id' | 'expectedRevision'>) => void;
  /**
   * Stores the editor's content on this device; `true` once nothing would be
   * lost. A quit relies on it when the draft can no longer be saved.
   */
  keepLocalCopy?: () => boolean;
}

/**
 * Why the draft on disk is behind the editor. `conflict` means another window
 * changed, sent or discarded it; saving again under the same id cannot help.
 */
export interface ComposerSaveError {
  kind: 'failed' | 'conflict';
  message: string;
}

const CONFLICT_KEYS = new Set([
  'backend.errors.draftChangedElsewhere',
  'backend.errors.draftGoneElsewhere',
]);

export interface DraftSaveOptions {
  silent?: boolean;
  /** Explicit window handoff uses a saved draft ID to transport reply context. */
  forWindowHandoff?: boolean;
}

interface DraftSaveOutcome {
  id: string | null;
  remoteError: string | null;
  error: ComposerSaveError | null;
}

/**
 * Every composer alive in this window, so quitting can reach all of them.
 *
 * The autosave runs every ten seconds; a quit through the tray menu or ⌘Q used
 * to end the process without asking, so up to ten seconds of typing went with
 * it. `bootstrap.ts` calls this when the backend says the app is on its way
 * out, and answers once it resolves.
 */
const openComposerFlushes = new Set<() => Promise<boolean>>();

/** `false` when any composer could not put its draft on disk. */
export async function flushOpenComposerDrafts(): Promise<boolean> {
  const results = await Promise.allSettled(Array.from(openComposerFlushes, (flush) => flush()));
  return results.every((result) => result.status === 'fulfilled' && result.value);
}

export function draftFlushFailureMessage(t: ComposerDraftTranslator): string {
  return t('compose.quit.blocked');
}

/** Owns draft identity, save coalescing, autosave, and terminal cleanup. */
export function useComposerDraftPersistence(options: ComposerDraftPersistenceOptions) {
  const draftId = ref<string | null>(null);
  /** The revision the backend last confirmed for `draftId`. */
  const serverRevision = ref<number | null>(null);
  const dirty = ref(false);
  const saveError = ref<ComposerSaveError | null>(null);
  let revision = 0;
  let paused = false;
  let savedWithAttachments = false;
  let handoffsInProgress = 0;
  let autosaveTimer: ReturnType<typeof setInterval> | null = null;

  const runner = createCoalescingRunner(saveOnce, () => dirty.value && saveError.value?.kind !== 'conflict');

  // Building the input serialises the whole body, so it is not done per
  // keystroke. Every path that reads `dirty` settles the tracker first.
  const changes = deferredChangeTracker(
    () => composerDraftInputSnapshot(options.buildInput()),
    () => {
      if (!options.initialized.value) return;
      revision += 1;
      dirty.value = true;
    },
    options.changeCheckDelayMs ?? 300,
  );
  // Ordinary prefills are not edits, but text the user already typed in a
  // notification needs a first write even if the editor is never touched.
  watch(options.initialized, (initialized) => {
    if (!initialized) return;
    changes.rebaseline();
    if (options.initialContentUnsaved?.()) dirty.value = true;
  }, { flush: 'sync' });

  function noteLoadedDraft(attachments: BackendDraftInput['attachments']) {
    savedWithAttachments = Boolean(attachments?.length);
  }

  /** Whether the editor holds anything the disk does not, as of right now. */
  function hasUnsavedChanges() {
    changes.settle();
    return dirty.value;
  }

  function isEmptyNewDraft(input: Omit<BackendDraftInput, 'id' | 'expectedRevision'>, forWindowHandoff = false) {
    if (draftId.value) return false;
    const meaningful = forWindowHandoff
      ? hasMeaningfulComposerContent(input)
      : options.hasMeaningfulContent?.() ?? hasMeaningfulComposerContent(input);
    return !meaningful;
  }

  /** Sending and saving both resolve a revision conflict through the same recovery UI. */
  function recordDraftConflict(error: unknown): boolean {
    const key = backendErrorKey(error);
    if (!key || !CONFLICT_KEYS.has(key)) return false;
    saveError.value = { kind: 'conflict', message: translateBackendError(error) ?? key };
    return true;
  }

  async function saveOnce(): Promise<DraftSaveOutcome> {
    changes.settle();
    const input = options.buildInput();
    if (!input || isEmptyNewDraft(input, handoffsInProgress > 0) || options.canSave?.() === false) {
      return { id: null, remoteError: null, error: null };
    }

    // Publish the identity before the adapter gets a chance to yield. Calls
    // received during that save must address the same local draft.
    if (!draftId.value) draftId.value = `draft-${crypto.randomUUID()}`;
    const revisionAtStart = revision;

    try {
      const draft = await options.drafts.save({
        ...input,
        id: draftId.value,
        expectedRevision: serverRevision.value,
      });
      if (!draft) return { id: null, remoteError: null, error: null };
      draftId.value = draft.id;
      serverRevision.value = draft.revision ?? null;
      noteLoadedDraft(input.attachments);
      // Edits made while the save ran count as changes now, not after a pause.
      changes.settle();
      dirty.value = revision !== revisionAtStart;
      options.onSaved?.(input);
      saveError.value = null;
      if (!dirty.value) options.onCaughtUp?.();
      // The local copy is durable even when the provider rejects its remote
      // copy. Report that state without turning a successful local save into
      // a failure that would keep the composer open.
      const remoteError = draft.remote_error?.trim();
      return {
        id: draft.id,
        remoteError: remoteError || null,
        error: null,
      };
    } catch (error) {
      console.warn('draft save failed', error);
      if (!recordDraftConflict(error)) {
        saveError.value = {
          kind: 'failed',
          message: translateBackendError(error)
            ?? (backendErrorLabel(error)),
        };
      }
      return { id: null, remoteError: null, error: saveError.value };
    }
  }

  async function persist(saveOptions: DraftSaveOptions = {}): Promise<string | null> {
    if (paused) return null;
    if (saveOptions.forWindowHandoff) handoffsInProgress += 1;
    try {
      return await reportSave(saveOptions);
    } finally {
      if (saveOptions.forWindowHandoff) handoffsInProgress -= 1;
    }
  }

  async function reportSave(saveOptions: DraftSaveOptions): Promise<string | null> {
    const outcome = await runner.run();
    if (outcome.remoteError) {
      options.status.value = {
        tone: 'warning',
        text: options.t('compose.status.draftSavedRemotePending', {
          error: outcome.remoteError,
        }),
      };
    } else if (outcome.error) {
      // `saveError` carries the failure; a stale "Draft saved." must not sit next to it.
      if (options.status.value?.tone !== 'error') options.status.value = null;
    } else if (outcome.id && !saveOptions.silent) {
      options.status.value = { tone: 'info', text: options.t('compose.status.draftSaved') };
    }
    return outcome.id;
  }

  /**
   * Closing or handing off must not treat a successful write of an older
   * revision as proof that the current editor is on disk.
   */
  async function persistLatest(saveOptions: DraftSaveOptions = {}): Promise<string | null> {
    let savedId: string | null;
    do {
      savedId = await persist(saveOptions);
      if (!savedId) return null;
    } while (hasUnsavedChanges());
    return savedId;
  }

  function stopAutosave() {
    if (autosaveTimer === null) return;
    clearInterval(autosaveTimer);
    autosaveTimer = null;
  }

  function startAutosave() {
    stopAutosave();
    autosaveTimer = setInterval(() => {
      // A conflict does not heal by retrying; the user picks a way out.
      if (saveError.value?.kind === 'conflict') return;
      if (!options.sending.value && !paused && hasUnsavedChanges()) {
        void persist({ silent: true });
      }
    }, options.autosaveIntervalMs ?? 10_000);
  }

  async function pause() {
    paused = true;
    runner.cancelPending();
    await runner.settle();
  }

  function resume() {
    paused = false;
  }

  function finish() {
    changes.rebaseline();
    dirty.value = false;
    stopAutosave();
  }

  async function discard(discardOptions: { resumeAutosave: boolean }) {
    stopAutosave();
    await pause();
    let queued = false;
    try {
      if (draftId.value) {
        queued = (await options.drafts.remove(draftId.value)) === true;
        draftId.value = null;
        serverRevision.value = null;
      }
      changes.rebaseline();
      dirty.value = false;
      saveError.value = null;
    } catch (error) {
      resume();
      startAutosave();
      throw error;
    }
    if (discardOptions.resumeAutosave) {
      resume();
      startAutosave();
    }
    return queued;
  }

  async function closeWithoutSaving() {
    await pause();
    changes.rebaseline();
    dirty.value = false;
    stopAutosave();
  }

  /**
   * Leaves the conflicting draft alone and saves this editor's content as a
   * draft of its own.
   */
  async function saveAsNewDraft(): Promise<string | null> {
    changes.settle();
    draftId.value = null;
    serverRevision.value = null;
    saveError.value = null;
    dirty.value = true;
    revision += 1;
    return persist();
  }

  /** What a quit waits for. `false` keeps the app open: the edit is not on disk. */
  async function flushBeforeExit(): Promise<boolean> {
    const saved = await saveBeforeExit();
    // A macOS shutdown leaves either way, so the local copy has to be current.
    if (!saved && saveError.value?.kind === 'failed') options.keepLocalCopy?.();
    return saved;
  }

  async function saveBeforeExit(): Promise<boolean> {
    const activeSave = runner.settle();
    if (activeSave) await activeSave;
    if (options.sending.value || paused) {
      return !hasUnsavedChanges() && saveError.value === null;
    }

    while (saveError.value?.kind !== 'conflict' && options.canSave?.() !== false && hasUnsavedChanges()) {
      const input = options.buildInput();
      if (!input) return false;
      if (isEmptyNewDraft(input)) return true;
      if (!await persist({ silent: true })) break;
    }
    if (saveError.value?.kind === 'conflict' || options.canSave?.() === false) {
      // Recovery omits attachments and can load the conflicting draft's old
      // files back. Save as new is the only way to retain this editor's set.
      if (savedWithAttachments || options.buildInput()?.attachments?.length) return false;
      return options.keepLocalCopy?.() ?? false;
    }
    return !hasUnsavedChanges() && saveError.value === null;
  }

  openComposerFlushes.add(flushBeforeExit);

  onBeforeUnmount(() => {
    openComposerFlushes.delete(flushBeforeExit);
    stopAutosave();
    if (!options.sending.value && !paused && hasUnsavedChanges()) {
      void persist({ silent: true });
    }
  });

  return {
    draftId,
    serverRevision,
    dirty,
    hasUnsavedChanges,
    saveError,
    recordDraftConflict,
    noteLoadedDraft,
    saveAsNewDraft,
    persist,
    persistLatest,
    startAutosave,
    pause,
    resume,
    finish,
    discard,
    closeWithoutSaving,
  };
}
