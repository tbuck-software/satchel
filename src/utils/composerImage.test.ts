// @vitest-environment jsdom
import { afterEach, describe, expect, it } from 'vitest';
import { Editor } from '@tiptap/vue-3';
import StarterKit from '@tiptap/starter-kit';
import { ComposerImage, IMAGE_MIN_WIDTH, parseImageAlignment } from './composerImage';

const SRC = 'data:image/png;base64,iVBORw0KGgo=';
const editors: Editor[] = [];

function makeEditor(content: string) {
  const element = document.createElement('div');
  document.body.append(element);
  const editor = new Editor({ element, content, extensions: [StarterKit, ComposerImage] });
  editors.push(editor);
  return editor;
}

function imageElement(editor: Editor) {
  return editor.view.dom.querySelector<HTMLImageElement>('.composer-image img')!;
}

function frame(editor: Editor) {
  return editor.view.dom.querySelector<HTMLElement>('.composer-image')!;
}

/** The serialised image, as it goes out with the mail. */
function outgoingImage(editor: Editor) {
  const template = document.createElement('template');
  template.innerHTML = editor.getHTML();
  return template.content.querySelector('img')!;
}

function selectImage(editor: Editor) {
  editor.commands.setNodeSelection(0);
}

function pointer(type: string, clientX: number) {
  return new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientX });
}

afterEach(() => {
  editors.splice(0).forEach((editor) => editor.destroy());
  document.body.innerHTML = '';
});

describe('ComposerImage', () => {
  it('shows a width command on screen', () => {
    const editor = makeEditor(`<img src="${SRC}" width="480">`);
    selectImage(editor);
    editor.commands.updateAttributes('image', { width: 240 });

    expect(imageElement(editor).style.width).toBe('240px');
    expect(outgoingImage(editor).getAttribute('width')).toBe('240');

    editor.commands.updateAttributes('image', { width: null });
    expect(imageElement(editor).style.width).toBe('');
    expect(outgoingImage(editor).hasAttribute('width')).toBe(false);
  });

  it('keeps the width when the alignment changes', () => {
    const editor = makeEditor(`<img src="${SRC}" width="480">`);
    selectImage(editor);
    editor.commands.updateAttributes('image', { alignment: 'right' });

    expect(imageElement(editor).style.width).toBe('480px');
    expect(imageElement(editor).style.height).toBe('');
    expect(frame(editor).dataset.alignment).toBe('right');
  });

  it('sends a width without a height, scaled to fit the reading pane', () => {
    const editor = makeEditor(`<img src="${SRC}" width="480" height="120" data-alignment="center">`);
    const img = outgoingImage(editor);

    expect(img.getAttribute('width')).toBe('480');
    expect(img.hasAttribute('height')).toBe(false);
    expect(img.style.maxWidth).toBe('100%');
    expect(img.style.height).toBe('auto');
    expect(img.style.marginLeft).toBe('auto');
    expect(img.style.marginRight).toBe('auto');
  });

  it('aligns the image by its parent too, for Outlook', () => {
    const editor = makeEditor(`<img src="${SRC}" width="320" data-alignment="right">`);
    const template = document.createElement('template');
    template.innerHTML = editor.getHTML();
    const block = template.content.firstElementChild as HTMLElement;

    expect(block.tagName).toBe('DIV');
    expect(block.getAttribute('align')).toBe('right');
    expect(block.style.textAlign).toBe('right');
    expect(block.querySelector('img')!.getAttribute('width')).toBe('320');
  });

  it('reads its own mail HTML back unchanged', () => {
    const editor = makeEditor(`<p>Before</p><img src="${SRC}" alt="chart.png" width="320" data-alignment="left"><p>After</p>`);
    const html = editor.getHTML();
    editor.commands.setContent(html);

    expect(editor.getHTML()).toBe(html);
    expect(editor.state.doc.childCount).toBe(3);
    expect(editor.state.doc.child(1).attrs).toMatchObject({ src: SRC, alt: 'chart.png', width: 320, alignment: 'left' });
  });

  it('reads floated images from older drafts as aligned to their side', () => {
    expect(parseImageAlignment('wrap-left')).toBe('left');
    expect(parseImageAlignment('wrap-right')).toBe('right');
    expect(parseImageAlignment(null)).toBe('center');

    const editor = makeEditor(`<img src="${SRC}" data-alignment="wrap-right">`);
    expect(outgoingImage(editor).style.float).toBe('');
    expect(outgoingImage(editor).dataset.alignment).toBe('right');
  });

  it('keeps the handle of a centred image under the pointer', () => {
    const editor = makeEditor(`<img src="${SRC}" width="200">`);
    const container = frame(editor);
    Object.defineProperty(container, 'clientWidth', { value: 600 });
    imageElement(editor).getBoundingClientRect = () => ({ width: 200 }) as DOMRect;
    const handle = container.querySelector<HTMLElement>('[data-image-handle="right"]')!;

    handle.dispatchEvent(pointer('pointerdown', 100));
    handle.dispatchEvent(pointer('pointermove', 150));
    expect(imageElement(editor).style.width).toBe('300px');
    expect(container.querySelector('.composer-image-readout')!.textContent).toBe('300 px');

    handle.dispatchEvent(pointer('pointermove', 900));
    expect(imageElement(editor).style.width).toBe('600px');

    handle.dispatchEvent(pointer('pointermove', -900));
    expect(imageElement(editor).style.width).toBe(`${IMAGE_MIN_WIDTH}px`);

    handle.dispatchEvent(pointer('pointermove', 120));
    handle.dispatchEvent(pointer('pointerup', 120));
    expect(editor.getAttributes('image').width).toBe(240);
    expect(outgoingImage(editor).getAttribute('width')).toBe('240');
  });

  it('grows a left-aligned image one to one with the pointer', () => {
    const editor = makeEditor(`<img src="${SRC}" width="200" data-alignment="left">`);
    const container = frame(editor);
    Object.defineProperty(container, 'clientWidth', { value: 600 });
    imageElement(editor).getBoundingClientRect = () => ({ width: 200 }) as DOMRect;
    const handle = container.querySelector<HTMLElement>('[data-image-handle="right"]')!;

    handle.dispatchEvent(pointer('pointerdown', 100));
    handle.dispatchEvent(pointer('pointermove', 150));
    handle.dispatchEvent(pointer('pointerup', 150));
    expect(editor.getAttributes('image').width).toBe(250);
  });

  it('drops a resize that the platform cancels', () => {
    const editor = makeEditor(`<img src="${SRC}" width="200">`);
    const container = frame(editor);
    Object.defineProperty(container, 'clientWidth', { value: 600 });
    imageElement(editor).getBoundingClientRect = () => ({ width: 200 }) as DOMRect;
    const handle = container.querySelector<HTMLElement>('[data-image-handle="left"]')!;

    handle.dispatchEvent(pointer('pointerdown', 100));
    handle.dispatchEvent(pointer('pointermove', 50));
    handle.dispatchEvent(pointer('pointercancel', 50));
    expect(editor.getAttributes('image').width).toBe(200);
    expect(imageElement(editor).style.width).toBe('200px');
  });
});
