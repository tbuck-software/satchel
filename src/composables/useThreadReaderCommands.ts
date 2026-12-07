import { shallowRef } from 'vue';

export type ReaderMessageScope = 'latest' | 'conversation';
export type ReaderExportFormat = 'eml' | 'markdown' | 'text';

/** The reader actions that need its loaded messages, offered to the palette and the keyboard. */
export interface ThreadReaderCommands {
  readonly threadId: string;
  /** Read reactively: a getter over the reader's own computed. */
  readonly moveTargets: ReadonlyArray<{ id: string; label: string }>;
  readonly isMuted: boolean;
  move: (targetId: string) => unknown;
  toggleMuted: () => unknown;
  markSpam: () => unknown;
  blockSender: (scope: 'address' | 'domain') => unknown;
  /** Opens the sender sweep dialog for the latest message's sender. */
  sweepSender: () => unknown;
  /**
   * Translate / Show original for the focused message; false when it cannot
   * be translated (translation off, body not loaded, encrypted, folded).
   */
  toggleTranslation: () => boolean;
  /** Whether the focused message can be translated right now. Read reactively. */
  readonly translationAvailable: boolean;
  /** Opens the find bar over the conversation, or refocuses it when it is open; false when the reader is hidden. */
  openFind: () => boolean;
  /** Closes the find bar; false when it was not open. */
  closeFind: () => boolean;
  print: (scope: ReaderMessageScope) => unknown;
  exportThread: (format: ReaderExportFormat) => unknown;
}

const activeReader = shallowRef<ThreadReaderCommands | null>(null);

/**
 * Bridges the palette and the global shortcut handler to the mounted reader,
 * the way `registerThreadMessageKeyboardNavigation` does for J/K.
 */
export function registerThreadReaderCommands(commands: ThreadReaderCommands): () => void {
  activeReader.value = commands;
  return () => {
    if (activeReader.value === commands) activeReader.value = null;
  };
}

export function activeThreadReaderCommands(): ThreadReaderCommands | null {
  return activeReader.value;
}
