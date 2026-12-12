import { inject, provide, type InjectionKey } from 'vue';

type TrackEdit = <T>(edit: Promise<T>) => Promise<T>;

const trackEditKey: InjectionKey<TrackEdit> = Symbol('composerPendingEdit');

/** Recovery waits for async edits that still belong to the current message. */
export function provideComposerPendingEdits() {
  const pending = new Set<Promise<unknown>>();
  const track: TrackEdit = (edit) => {
    const tracked = edit.finally(() => { pending.delete(tracked); });
    pending.add(tracked);
    return tracked;
  };
  provide(trackEditKey, track);
  return {
    track,
    settle: () => pending.size > 0 ? Promise.allSettled(pending) : null,
  };
}

export function useComposerPendingEdit(): TrackEdit {
  return inject(trackEditKey, (edit) => edit);
}
