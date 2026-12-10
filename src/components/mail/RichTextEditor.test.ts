// @vitest-environment jsdom
import { defineComponent, h, nextTick, ref } from 'vue';
import { EditorContent, type Editor } from '@tiptap/vue-3';
import { createPinia } from 'pinia';
import { flushPromises, mount } from '@vue/test-utils';
import { afterEach, describe, expect, it, vi } from 'vitest';
import RichTextEditor from './RichTextEditor.vue';
import { insertMailTable } from '@/utils/composerTable';
import { composerMailHtml } from '@/utils/composerMailHtml';

const clipboard = vi.hoisted(() => ({ text: null as string | null }));
vi.mock('@/services/clipboard', () => ({
  readClipboardText: () => Promise.resolve(clipboard.text),
}));

// jsdom has no range geometry; the bubble menu measures the selection on every change.
Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
Range.prototype.getBoundingClientRect = () => new DOMRect();

/** The emitted HTML without the inline styles every paragraph carries. */
const bare = (html: string | null) => (html ?? '').replace(/ style="[^"]*"/g, '');

/** Binds the editor the way ComposeView does: the emitted HTML comes straight back. */
function render(initialHtml: string) {
  const html = ref<string | null>(initialHtml);
  const text = ref('');
  const wrapper = mount(defineComponent({
    setup() {
      return () => h(RichTextEditor, {
        modelValue: text.value,
        html: html.value,
        'onUpdate:modelValue': (value: string) => { text.value = value; },
        'onUpdate:html': (value: string) => { html.value = value; },
      });
    },
  }), { global: { plugins: [createPinia()] } });
  const editor = wrapper.getComponent(EditorContent).props('editor') as Editor;
  return { wrapper, editor, html, text };
}

describe('RichTextEditor per-keystroke work', () => {
  it('serialises the document once per edit, not again for the echoed prop', async () => {
    const { wrapper, editor, html } = render('<p>Hello</p>');
    const getHTML = vi.spyOn(editor, 'getHTML');

    editor.commands.insertContent(' world');
    await nextTick();
    await nextTick();

    expect(getHTML).toHaveBeenCalledTimes(1);
    expect(html.value).toContain('world');
    wrapper.unmount();
  });

  it('still applies a replacement from outside, including a return to an earlier emit', async () => {
    const { wrapper, editor, html } = render('<p>Hello</p>');
    editor.commands.insertContent(' world');
    await nextTick();
    const typed = html.value;

    html.value = '<p>Template</p>';
    await nextTick();
    expect(editor.getText()).toBe('Template');

    html.value = typed;
    await nextTick();
    expect(editor.getText()).toContain('world');
    wrapper.unmount();
  });
});

describe('RichTextEditor tables', () => {
  it('emits a table the recipient can read without a stylesheet', async () => {
    const { wrapper, editor, html, text } = render('<p></p>');
    editor.commands.setTextSelection(1);
    insertMailTable(editor);
    editor.commands.insertContent('Item');
    await nextTick();

    const template = document.createElement('template');
    template.innerHTML = html.value ?? '';
    const table = template.content.querySelector('table')!;
    expect(table.getAttribute('style')).toMatch(/border-collapse:\s*collapse/);
    const header = table.querySelector('th')!;
    expect(header.getAttribute('style')).toMatch(/border:\s*1px solid/);
    expect(header.getAttribute('style')).toMatch(/padding:\s*6px 10px/);
    expect(header.querySelector('p')?.style.margin).toBe('0px');
    expect(text.value).toContain('| Item |');
    wrapper.unmount();
  });

  it('recognises a reopened draft it already shows instead of loading it again', async () => {
    // A draft as saved: the component's own emitted HTML.
    const first = render('<p></p>');
    first.editor.commands.setTextSelection(1);
    insertMailTable(first.editor);
    first.editor.commands.insertContent('Q1');
    await nextTick();
    const saved = first.html.value!;
    first.wrapper.unmount();

    // Reopened: the same table arrives through the prop, first as the stored
    // HTML and then once more from the composer restoring the draft.
    const { wrapper, editor, html } = render(saved.replace(/ style="[^"]*margin[^"]*"/g, ''));
    const shown = editor.state.doc;
    html.value = saved;
    await nextTick();

    expect(editor.state.doc).toBe(shown);
    expect(composerMailHtml(editor.getHTML())).toBe(saved);
    wrapper.unmount();
  });
});

describe('RichTextEditor paste without formatting', () => {
  it('inserts the clipboard as plain paragraphs on Cmd/Ctrl+Shift+V', async () => {
    const { wrapper, editor, html } = render('<p>Intro</p>');
    editor.commands.focus('end');
    clipboard.text = 'Tenant-ID\nClient-ID';
    // jsdom has no ClipboardEvent; ProseMirror builds one for the synthetic paste.
    vi.stubGlobal('ClipboardEvent', class extends Event {});

    const event = new KeyboardEvent('keydown', { key: 'V', code: 'KeyV', shiftKey: true, ctrlKey: true, cancelable: true });
    editor.view.dom.dispatchEvent(event);
    await flushPromises();

    expect(event.defaultPrevented).toBe(true);
    expect(bare(html.value)).toBe('<p>IntroTenant-ID</p><p>Client-ID</p>');
    wrapper.unmount();
    vi.unstubAllGlobals();
  });
});

describe('RichTextEditor link shortcut', () => {
  it('opens the link dialog on Cmd/Ctrl+K and keeps the key from the palette', async () => {
    const { wrapper, editor } = render('<p>Intro</p>');
    editor.commands.focus('end');

    const event = new KeyboardEvent('keydown', { key: 'k', code: 'KeyK', metaKey: true, cancelable: true });
    editor.view.dom.dispatchEvent(event);
    await nextTick();

    expect(event.defaultPrevented).toBe(true);
    await vi.waitFor(() => expect(document.querySelector('.link-panel') ?? wrapper.element.querySelector('.link-panel')).not.toBeNull());
    wrapper.unmount();
  });
});

describe('RichTextEditor quote toggle', () => {
  it('lifts a selected quote back into plain paragraphs and wraps it again', async () => {
    const { wrapper, editor, html } = render('<blockquote><p>Hi,</p><p>quoted line</p></blockquote>');
    const selectText = () => editor.commands.setTextSelection({ from: 3, to: editor.state.doc.content.size - 3 });
    selectText();
    await nextTick();

    const button = () => wrapper.findAll('.selection-toolbar button').find((b) => b.attributes('title') === 'Quote');
    expect(button()?.classes()).toContain('icon-button--active');
    await button()!.trigger('click');
    await nextTick();
    expect(html.value).not.toContain('<blockquote>');
    expect(bare(html.value)).toMatch(/^<p>Hi,<\/p><p>quoted line<\/p>/);

    selectText();
    await button()!.trigger('click');
    await nextTick();
    expect(bare(html.value)).toMatch(/^<blockquote><p>Hi,<\/p><p>quoted line<\/p><\/blockquote>/);
    wrapper.unmount();
  });
});

describe('RichTextEditor lines and blank lines', () => {
  afterEach(() => vi.unstubAllGlobals());

  /** Pastes into an empty composer and returns what it emits. */
  async function paste(apply: (editor: Editor) => void) {
    // jsdom has no ClipboardEvent; ProseMirror builds one for the synthetic paste.
    vi.stubGlobal('ClipboardEvent', class extends Event {});
    const { wrapper, editor, html } = render('<p></p>');
    editor.commands.focus('start');
    apply(editor);
    await nextTick();
    wrapper.unmount();
    return bare(html.value);
  }

  it('sends lines without paragraph margins and gives a blank line its height', async () => {
    const { wrapper, editor, html } = render('<p>Hi,</p><p></p><p>Text</p>');
    editor.commands.focus('end');
    editor.commands.insertContent('!');
    await nextTick();

    const template = document.createElement('template');
    template.innerHTML = html.value ?? '';
    const paragraphs = [...template.content.querySelectorAll('p')];
    expect(paragraphs.map((p) => p.style.margin)).toEqual(['0px', '0px', '0px']);
    expect(paragraphs[1]!.innerHTML).toBe('<br>');
    wrapper.unmount();
  });

  it('reopens a blank line as an empty paragraph, not as a hard break', () => {
    const { wrapper, editor } = render('<p style="margin:0">Hi,</p><p style="margin:0"><br></p><div><span><br></span></div><p>Text</p>');
    const lines = editor.getJSON().content!.map((node) => node.content?.map((child) => child.type) ?? []);
    expect(lines).toEqual([['text'], [], [], ['text']]);
    wrapper.unmount();
  });

  it('keeps the blank lines of pasted plain text', async () => {
    expect(await paste((editor) => editor.view.pasteText('Hi,\n\nText\r\n\r\n\r\nEnd'))).toBe(
      '<p>Hi,</p><p><br></p><p>Text</p><p><br></p><p><br></p><p>End</p>',
    );
  });

  it('keeps the blank lines of text copied from Gmail and Apple Mail', async () => {
    const expected = '<p>Hi,</p><p><br></p><p>Text</p>';
    expect(await paste((editor) => editor.view.pasteHTML('<div dir="ltr">Hi,<div><br></div><div>Text</div></div>'))).toBe(expected);
    expect(await paste((editor) => editor.view.pasteHTML('<div>Hi,</div><div><span style="font-size:13px"><br></span></div><div>Text</div>'))).toBe(expected);
  });
});
