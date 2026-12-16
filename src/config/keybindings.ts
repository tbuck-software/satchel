import { t } from '@/i18n/runtime';
import {
  KEYBINDING_SPECS,
  VIEW_ALIAS_KEYS,
  viewLabelKey,
  type KeybindingContext,
} from './keybindingDefaults';
import {
  FIXED_KEYBINDINGS,
  bindingFor,
  bindingStrokes,
} from './keybindingRuntime';

export * from './keybindingRuntime';

export interface KeybindingDefinition {
  action: string;
  label: string;
  defaultBinding: string;
  context: KeybindingContext;
  keywords?: string;
  aliasOf?: string;
}

/**
 * One registry feeds runtime matching, Settings, command hints and reset.
 * Keeping the visible catalogue next to the defaults prevents a shortcut from
 * working invisibly or appearing in Settings without an implementation.
 *
 * `label` and `keywords` are getters: a module-level table of translated
 * strings would freeze the language at import time.
 */
export const KEYBINDING_DEFINITIONS: readonly KeybindingDefinition[] = KEYBINDING_SPECS.map(
  ({ view, ...spec }) => ({
    ...spec,
    get label() {
      return view
        ? t('shortcuts.goTo', { view: t(viewLabelKey(view)) })
        : t(`shortcuts.actions.${spec.action}.label`);
    },
    get keywords() {
      return view
        ? viewKeywords(view)
        : t(`shortcuts.actions.${spec.action}.keywords`);
    },
  }),
);

/** What a view is found by besides its label: the route and its other names. */
export function viewKeywords(route: string): string {
  return ['go', route, ...(VIEW_ALIAS_KEYS[route] ?? []).map((key) => t(key))].join(' ');
}

export const KEYBINDING_CONTEXT_LABELS: Record<KeybindingContext, string> = {
  get global() {
    return t('shortcuts.contexts.global');
  },
  get navigation() {
    return t('shortcuts.contexts.navigation');
  },
  get mailbox() {
    return t('shortcuts.contexts.mailbox');
  },
  get mail() {
    return t('shortcuts.contexts.mail');
  },
  get cleanup() {
    return t('shortcuts.contexts.cleanup');
  },
};

export interface KeybindingConflict {
  actions: string[];
  /** Fixed keys that win before this binding is ever looked at. */
  fixed: string[];
}

/**
 * Actions whose binding cannot work as recorded: two actions on one key, a
 * key that shadows another action's sequence, or a key `useKeyboard` handles
 * before any rebindable action.
 */
export function keybindingConflicts(
  keybindings: Readonly<Record<string, string>>,
): Map<string, KeybindingConflict> {
  const result = new Map<string, KeybindingConflict>();
  const entry = (action: string) => {
    let conflict = result.get(action);
    if (!conflict) {
      conflict = { actions: [], fixed: [] };
      result.set(action, conflict);
    }
    return conflict;
  };
  const bound = KEYBINDING_SPECS
    .map((spec) => ({ action: spec.action, strokes: bindingStrokes(bindingFor(spec.action, keybindings)) }))
    .filter((item) => item.strokes.length > 0);

  for (const [leftIndex, left] of bound.entries()) {
    for (const right of bound.slice(leftIndex + 1)) {
      const same = left.strokes.join(' ') === right.strokes.join(' ');
      const shadows = (left.strokes.length === 1) !== (right.strokes.length === 1)
        && left.strokes[0] === right.strokes[0];
      if (same || shadows) {
        entry(left.action).actions.push(right.action);
        entry(right.action).actions.push(left.action);
      }
    }
    const fixed = FIXED_KEYBINDINGS.find((item) => item.binding === left.strokes[0]);
    if (fixed && fixed.action !== left.action) entry(left.action).fixed.push(fixed.binding);
  }
  return result;
}
