import { nativeSourcePersistence } from '@/persistence/nativeSources';
import { holdsOnlyCopy, type ComposerRequest, type useComposerStore } from '@/stores/composer';

/*
 * What became of each native item (share token, notification response id), so
 * it is acknowledged only once stored and its content never opens twice. Loaded
 * by the mobile code that delivers native content, so none of it is in the
 * startup bundle.
 */

export interface NativeReceipts {
  /** A copy or draft holds the source's content, or the user is done with it. */
  markStored(sourceId: string | undefined): void;
  isStored(sourceId: string): boolean;
  /**
   * Settles once the native item behind `next` may be acknowledged. `'opened'` is
   * memory only: a failed host chunk or a quit would still lose the content.
   */
  whenStored(next: ComposerRequest): Promise<void>;
  /** Native confirmed the removal: the id will not be delivered again. */
  retire(sourceId: string): void;
  /** Storage may refuse, so a failed ACK, which needs the receipts, writes them again. */
  keep(): void;
}

function createReceipts(): NativeReceipts {
  const stored = new Set(nativeSourcePersistence.read());
  /** Dropped by native in this run; a later save or close must not bring them back. */
  const retired = new Set<string>();
  /** The one pending wait of each source, however many callers share it. */
  const pending = new Map<string, { promise: Promise<void>; resolve: () => void }>();

  function keep() {
    if (!nativeSourcePersistence.write([...stored])) console.warn('native receipts could not be saved');
  }

  function settle(sourceId: string) {
    pending.get(sourceId)?.resolve();
    pending.delete(sourceId);
  }

  return {
    keep,
    isStored: (sourceId) => stored.has(sourceId),
    markStored(sourceId) {
      if (!sourceId || retired.has(sourceId)) return;
      stored.add(sourceId);
      // Written before anyone can ACK, so a lost ACK survives a restart.
      keep();
      settle(sourceId);
    },
    retire(sourceId) {
      retired.add(sourceId);
      stored.delete(sourceId);
      keep();
      settle(sourceId);
    },
    whenStored(next) {
      const { sourceId } = next;
      if (!sourceId || !holdsOnlyCopy(next) || stored.has(sourceId) || retired.has(sourceId)) return Promise.resolve();
      let wait = pending.get(sourceId);
      if (!wait) {
        let resolve!: () => void;
        const promise = new Promise<void>((done) => { resolve = done; });
        pending.set(sourceId, wait = { promise, resolve });
      }
      return wait.promise;
    },
  };
}

const receipts = new WeakMap<object, NativeReceipts>();

/** The receipts of one composer store, which reports to them from then on. */
export function nativeReceipts(composer: Pick<ReturnType<typeof useComposerStore>, 'trackSources'>): NativeReceipts {
  let own = receipts.get(composer);
  if (!own) {
    own = createReceipts();
    receipts.set(composer, own);
    composer.trackSources(own);
  }
  return own;
}
