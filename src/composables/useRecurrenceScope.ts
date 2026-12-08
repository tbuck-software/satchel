import { reactive } from 'vue';

/** Which occurrences of a series a change reaches. */
export type RecurrenceScope = 'this' | 'following' | 'all';

export type RecurrenceScopeAction = 'edit' | 'delete';

interface PendingScope {
  action: RecurrenceScopeAction;
  /** The row stands for the whole series, so no narrower scope applies. */
  seriesMaster: boolean;
  resolve: (scope: RecurrenceScope | null) => void;
}

const state = reactive({ pending: null as PendingScope | null });

/**
 * Ask which part of a series an edit or deletion applies to. The dialog
 * (`RecurrenceScopeDialog`) renders whatever is pending here; every way out
 * but the confirming button answers `null`, which callers read as "stop".
 */
export function useRecurrenceScope() {
  function ask(action: RecurrenceScopeAction, seriesMaster = false): Promise<RecurrenceScope | null> {
    // A newer question would otherwise orphan the first one's promise.
    state.pending?.resolve(null);
    return new Promise((resolve) => {
      state.pending = { action, seriesMaster, resolve };
    });
  }

  function answer(scope: RecurrenceScope | null) {
    const pending = state.pending;
    state.pending = null;
    pending?.resolve(scope);
  }

  return { state, ask, answer };
}
