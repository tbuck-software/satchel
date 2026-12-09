import Image from '@tiptap/extension-image';
import { mergeAttributes, type NodeViewRendererProps } from '@tiptap/vue-3';

export type ImageAlignment = 'left' | 'center' | 'right';

/** Width presets in CSS pixels, as the recipient's client lays the image out. */
export const IMAGE_WIDTHS = { small: 240, medium: 480, large: 640 } as const;
export const IMAGE_MIN_WIDTH = 64;

type ImageNode = NodeViewRendererProps['node'];
type Editor = NodeViewRendererProps['editor'];
type HandleSide = 'left' | 'right';

/** Drafts from before 2026-12 may float images (`wrap-*`); those keep their side. */
export function parseImageAlignment(value: string | null | undefined): ImageAlignment {
  if (value === 'left' || value === 'wrap-left') return 'left';
  if (value === 'right' || value === 'wrap-right') return 'right';
  return 'center';
}

const MARGINS: Record<ImageAlignment, string> = {
  left: 'margin-left:0;margin-right:auto;',
  center: 'margin-left:auto;margin-right:auto;',
  right: 'margin-left:auto;margin-right:0;',
};

/** The inline style that travels with the mail: never wider than the reading pane, never distorted. */
export function imageStyle(alignment: ImageAlignment): string {
  return `display:block;${MARGINS[alignment]}max-width:100%;height:auto;`;
}

/** The `<img>` a parse rule matched: the element itself, or the one inside its block wrapper. */
function imageOf(element: HTMLElement): HTMLElement {
  return element.tagName === 'IMG' ? element : element.querySelector('img') ?? element;
}

export function parseImageWidth(element: HTMLElement): number | null {
  const image = imageOf(element);
  const raw = image.getAttribute('width') || image.style.width;
  if (!raw || raw.trim().endsWith('%')) return null;
  const width = Number.parseFloat(raw);
  return Number.isFinite(width) && width > 0 ? Math.round(width) : null;
}

/**
 * Width plus alignment, nothing else.
 *
 * The stock resizable view writes a pixel height next to the width and lets the
 * `style` attribute of an alignment change wipe both, so the image stretched or
 * squashed and width commands never reached the screen. Here the height is
 * always `auto`, and every attribute change re-renders the frame.
 *
 * In the mail the image sits in a `<div align>`: Outlook's Word engine ignores
 * `margin:auto` and only aligns by its parent.
 */
export const ComposerImage = Image.extend({
  addAttributes() {
    const fromImage = (name: string) => (element: HTMLElement) => imageOf(element).getAttribute(name);
    return {
      ...this.parent?.(),
      src: { default: null, parseHTML: fromImage('src') },
      alt: { default: null, parseHTML: fromImage('alt') },
      title: { default: null, parseHTML: fromImage('title') },
      width: {
        default: null,
        parseHTML: parseImageWidth,
        renderHTML: (attributes) => (attributes.width ? { width: String(attributes.width) } : {}),
      },
      // A stored height only ever disagreed with the width; Outlook would honour it.
      height: {
        default: null,
        parseHTML: () => null,
        renderHTML: () => ({}),
      },
      alignment: {
        default: 'center',
        parseHTML: (element) => parseImageAlignment(imageOf(element).getAttribute('data-alignment')),
        renderHTML: (attributes) => {
          const alignment = parseImageAlignment(attributes.alignment as string);
          return { 'data-alignment': alignment, style: imageStyle(alignment) };
        },
      },
    };
  },

  parseHTML() {
    return [
      { tag: 'div[data-image-block]', priority: 60, getAttrs: (element) => (element.querySelector('img[src]') ? null : false) },
      { tag: 'img[src]' },
    ];
  },

  renderHTML({ HTMLAttributes }) {
    const alignment = parseImageAlignment(HTMLAttributes['data-alignment'] as string | undefined);
    return [
      'div',
      { 'data-image-block': '', align: alignment, style: `text-align:${alignment};` },
      ['img', mergeAttributes(this.options.HTMLAttributes, HTMLAttributes)],
    ];
  },

  addNodeView() {
    return ({ node, editor, getPos }) => new ComposerImageView(node, editor, getPos);
  },
}).configure({ inline: false, allowBase64: true });

class ComposerImageView {
  readonly dom: HTMLElement;
  private readonly frame: HTMLElement;
  private readonly img: HTMLImageElement;
  private readonly readout: HTMLElement;
  private endDrag: (() => void) | null = null;

  constructor(
    private node: ImageNode,
    private readonly editor: Editor,
    private readonly getPos: () => number | undefined,
  ) {
    this.dom = document.createElement('div');
    this.dom.className = 'composer-image';
    this.frame = document.createElement('div');
    this.frame.className = 'composer-image-frame';
    this.img = document.createElement('img');
    this.img.draggable = false;
    this.readout = document.createElement('div');
    this.readout.className = 'composer-image-readout';
    this.readout.setAttribute('aria-hidden', 'true');
    this.frame.append(this.img, this.handle('left'), this.handle('right'), this.readout);
    this.dom.append(this.frame);
    this.render();
  }

  update(node: ImageNode): boolean {
    if (node.type !== this.node.type) return false;
    this.node = node;
    if (!this.endDrag) this.render();
    return true;
  }

  stopEvent(event: Event): boolean {
    return event.target instanceof Element && event.target.closest('[data-image-handle]') !== null;
  }

  ignoreMutation(): boolean {
    return true;
  }

  destroy() {
    this.endDrag?.();
  }

  private render() {
    const { src, alt, width, alignment } = this.node.attrs as {
      src: string | null; alt: string | null; width: number | null; alignment: string;
    };
    if (src && this.img.getAttribute('src') !== src) this.img.src = src;
    this.img.alt = alt ?? '';
    this.img.style.width = width ? `${width}px` : '';
    this.dom.dataset.alignment = parseImageAlignment(alignment);
  }

  private handle(side: HandleSide): HTMLElement {
    const handle = document.createElement('div');
    handle.className = 'composer-image-handle';
    handle.dataset.imageHandle = side;
    handle.addEventListener('pointerdown', (event) => this.startDrag(event, side));
    return handle;
  }

  /**
   * A centred image grows on both sides, so its edge moves half as far as the
   * width changes; doubling the delta keeps the handle under the pointer.
   */
  private startDrag(event: PointerEvent, side: HandleSide) {
    if (!this.editor.isEditable || event.button !== 0) return;
    event.preventDefault();
    event.stopPropagation();
    this.endDrag?.();

    const handle = event.currentTarget as HTMLElement;
    const startX = event.clientX;
    const startWidth = this.img.getBoundingClientRect().width;
    const maxWidth = Math.max(IMAGE_MIN_WIDTH, this.dom.clientWidth);
    const factor = (this.dom.dataset.alignment === 'center' ? 2 : 1) * (side === 'right' ? 1 : -1);
    let width = Math.round(startWidth);

    const move = (moveEvent: PointerEvent) => {
      const next = startWidth + (moveEvent.clientX - startX) * factor;
      width = Math.round(Math.min(maxWidth, Math.max(IMAGE_MIN_WIDTH, next)));
      this.img.style.width = `${width}px`;
      this.readout.textContent = `${width} px`;
    };
    const finish = (commit: boolean) => {
      handle.removeEventListener('pointermove', move);
      handle.removeEventListener('pointerup', up);
      handle.removeEventListener('pointercancel', cancel);
      if (handle.hasPointerCapture?.(event.pointerId)) handle.releasePointerCapture(event.pointerId);
      this.dom.classList.remove('is-resizing');
      this.endDrag = null;
      const pos = this.getPos();
      if (!commit || pos === undefined || width === Math.round(startWidth)) {
        this.render();
        return;
      }
      this.editor.chain().setNodeSelection(pos).updateAttributes(this.node.type.name, { width }).run();
    };
    const up = () => finish(true);
    const cancel = () => finish(false);

    handle.setPointerCapture?.(event.pointerId);
    handle.addEventListener('pointermove', move);
    handle.addEventListener('pointerup', up);
    handle.addEventListener('pointercancel', cancel);
    this.readout.textContent = `${width} px`;
    this.dom.classList.add('is-resizing');
    this.endDrag = cancel;
  }
}
