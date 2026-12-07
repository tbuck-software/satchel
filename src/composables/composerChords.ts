/*
 * Cmd+K (link) and Cmd+Shift+T (template) belong to the composer in front,
 * whichever of its parts holds focus: the editor, a field or the window's own
 * buttons. A dialog opened from it owns the keyboard until it closes.
 */
export interface ComposerChords {
  /** The composer's own root; dialogs that wrap it are not nested in it. */
  root: () => HTMLElement | null;
  insertLink: () => void;
  insertTemplate: () => void;
}

let active: ComposerChords | null = null;

export function registerComposerChords(chords: ComposerChords): () => void {
  active = chords;
  return () => {
    if (active === chords) active = null;
  };
}

export function composerChordKind(event: KeyboardEvent): 'link' | 'template' | null {
  if (event.altKey || !(event.metaKey || event.ctrlKey)) return null;
  const key = event.key.toLowerCase();
  if (key === 'k' && !event.shiftKey) return 'link';
  if (key === 't' && event.shiftKey) return 'template';
  return null;
}

/**
 * A dialog other than the composer's own window is open on top of it. With an
 * `origin`, only an editor inside that composer counts: a signature editor in
 * Settings, or one with no composer at all, keeps its own keys.
 */
export function composerNestedDialogOpen(origin?: Element | null): boolean {
  if (!active) return false;
  const root = active.root();
  if (origin && root && !root.contains(origin)) return false;
  return Array.from(document.querySelectorAll<HTMLElement>('[role="dialog"], [role="alertdialog"]'))
    .some((dialog) => !(root && dialog.contains(root)) && !dialog.hasAttribute('hidden'));
}

/** True when the event was a composer chord, whether or not it had an effect. */
export function runComposerChord(event: KeyboardEvent): boolean {
  const kind = composerChordKind(event);
  if (!kind || !active) return false;
  if (composerNestedDialogOpen()) return true;
  if (kind === 'link') active.insertLink();
  else active.insertTemplate();
  return true;
}
