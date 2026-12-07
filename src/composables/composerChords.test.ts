// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { composerChordKind, composerNestedDialogOpen, registerComposerChords, runComposerChord } from './composerChords';

const key = (init: KeyboardEventInit) => new KeyboardEvent('keydown', { metaKey: true, ...init });

afterEach(() => { document.body.innerHTML = ''; });

describe('composer chords', () => {
  it('names the two chords and nothing else', () => {
    expect(composerChordKind(key({ key: 'k' }))).toBe('link');
    expect(composerChordKind(key({ key: 'T', shiftKey: true }))).toBe('template');
    expect(composerChordKind(key({ key: 'k', shiftKey: true }))).toBeNull();
    expect(composerChordKind(key({ key: 'k', metaKey: false }))).toBeNull();
    expect(composerChordKind(key({ key: 'k', altKey: true }))).toBeNull();
  });

  it('runs the active composer\'s chord, and nothing once it is gone', () => {
    const handlers = { root: () => null, insertLink: vi.fn(), insertTemplate: vi.fn() };
    const unregister = registerComposerChords(handlers);
    expect(runComposerChord(key({ key: 'k' }))).toBe(true);
    expect(handlers.insertLink).toHaveBeenCalledTimes(1);
    unregister();
    expect(runComposerChord(key({ key: 'k' }))).toBe(false);
  });

  it('treats a dialog that does not wrap the composer as nested and swallows the chord', () => {
    document.body.innerHTML = `
      <div role="dialog"><section id="root"></section></div>
      <div role="dialog" id="nested"></div>`;
    const handlers = { root: () => document.getElementById('root'), insertLink: vi.fn(), insertTemplate: vi.fn() };
    const unregister = registerComposerChords(handlers);
    expect(composerNestedDialogOpen()).toBe(true);
    expect(runComposerChord(key({ key: 'T', shiftKey: true }))).toBe(true);
    expect(runComposerChord(key({ key: 'k' }))).toBe(true);
    expect(handlers.insertLink).not.toHaveBeenCalled();
    expect(handlers.insertTemplate).not.toHaveBeenCalled();
    document.getElementById('nested')!.remove();
    expect(composerNestedDialogOpen()).toBe(false);
    unregister();
  });

  it('leaves an editor outside the composer, or with no composer at all, its own Cmd+K', () => {
    document.body.innerHTML = `
      <div role="dialog" id="settings"><div id="signature"></div></div>
      <div role="dialog"><section id="root"></section></div>`;
    const signature = document.getElementById('signature')!;
    // No composer registered: nothing can be nested over it.
    expect(composerNestedDialogOpen(signature)).toBe(false);

    const unregister = registerComposerChords({ root: () => document.getElementById('root'), insertLink: vi.fn(), insertTemplate: vi.fn() });
    expect(composerNestedDialogOpen()).toBe(true);
    expect(composerNestedDialogOpen(signature)).toBe(false);
    expect(composerNestedDialogOpen(document.getElementById('root'))).toBe(true);
    unregister();
  });
});
