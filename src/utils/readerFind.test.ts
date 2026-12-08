// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { clearHits, countMatches, findInReader, MAX_HITS, paintHits } from './readerFind';

function reader(html: string): HTMLElement {
  const root = document.createElement('div');
  root.innerHTML = html;
  document.body.append(root);
  return root;
}

function withFrame(root: HTMLElement, html: string): HTMLIFrameElement {
  const frame = document.createElement('iframe');
  frame.className = 'satchel-email-document';
  root.querySelector('[data-reader-body]')!.append(frame);
  const doc = frame.contentDocument!;
  doc.open();
  doc.write(`<!doctype html><html><head><style>p { color: red }</style></head><body>${html}</body></html>`);
  doc.close();
  return frame;
}

const texts = (root: HTMLElement, query: string) =>
  findInReader(root, query).hits.map((hit) => hit.range.toString());

afterEach(() => {
  document.body.innerHTML = '';
  vi.unstubAllGlobals();
});

describe('findInReader', () => {
  it('finds every match in reading order, ignoring case', () => {
    const root = reader('<div data-reader-body><p>Invoice due. The invoice</p></div><div data-reader-body>INVOICE</div>');
    expect(texts(root, 'invoice')).toEqual(['Invoice', 'invoice', 'INVOICE']);
  });

  it('ignores text outside the message bodies', () => {
    const root = reader('<h1>invoice</h1><div data-reader-body>nothing</div>');
    expect(texts(root, 'invoice')).toEqual([]);
  });

  it('matches across inline elements but not across blocks', () => {
    const root = reader('<div data-reader-body><p>Hel<b>lo</b> wor</p><p>ld</p></div>');
    expect(texts(root, 'hello wor')).toEqual(['Hello wor']);
    expect(texts(root, 'world')).toEqual([]);
  });

  it('skips style and hidden text', () => {
    const root = reader('<div data-reader-body><style>.invoice{}</style><span hidden>invoice</span><span>invoice</span></div>');
    expect(texts(root, 'invoice')).toHaveLength(1);
  });

  it('leaves out text the page does not show', () => {
    Object.defineProperty(Element.prototype, 'checkVisibility', {
      configurable: true,
      value(this: HTMLElement) { return this.style.display !== 'none'; },
    });
    try {
      const root = reader('<div data-reader-body><p style="display: none">invoice</p><p>invoice</p></div>');
      expect(texts(root, 'invoice')).toHaveLength(1);
    } finally {
      delete (Element.prototype as { checkVisibility?: unknown }).checkVisibility;
    }
  });

  it('searches an expanded quoted part beside its message body, in reading order', () => {
    const root = reader(`<article data-thread-message-id="m1">
      <div data-reader-body>invoice first</div>
      <section><div data-reader-quote><p>> invoice quoted</p></div></section>
    </article>`);
    expect(texts(root, 'invoice')).toEqual(['invoice', 'invoice']);
    expect(findInReader(root, 'quoted').hits.map((hit) => hit.messageId)).toEqual(['m1']);
  });

  it('names the message each match belongs to', () => {
    const root = reader('<article data-thread-message-id="m1"><div data-reader-body>invoice</div></article><article data-thread-message-id="m2"><div data-reader-body>invoice</div></article>');
    expect(findInReader(root, 'invoice').hits.map((hit) => hit.messageId)).toEqual(['m1', 'm2']);
  });

  it('searches inside the mail frame, which the app document cannot reach by walking', () => {
    const root = reader('<div data-reader-body></div>');
    const frame = withFrame(root, '<p>Your <b>invoice</b> is ready</p>');
    const { hits } = findInReader(root, 'invoice');
    expect(hits).toHaveLength(1);
    expect(hits[0]!.frame).toBe(frame);
    expect(hits[0]!.range.toString()).toBe('invoice');
    // The style element in the frame's head is not mail text.
    expect(findInReader(root, 'color').hits).toHaveLength(0);
  });

  it('returns nothing for a blank query and caps a runaway one', () => {
    const root = reader(`<div data-reader-body>${'a '.repeat(MAX_HITS + 50)}</div>`);
    expect(findInReader(root, '  ').hits).toEqual([]);
    const result = findInReader(root, 'a');
    expect(result.hits).toHaveLength(MAX_HITS);
    expect(result.capped).toBe(true);
  });
});

describe('paintHits', () => {
  it('paints all hits and the current one apart, in each document, and clears them', () => {
    const registries = new Map<string, unknown>();
    const highlights = { set: (name: string, value: unknown) => registries.set(name, value), delete: (name: string) => registries.delete(name) };
    class FakeHighlight { ranges: Range[]; constructor(...ranges: Range[]) { this.ranges = ranges; } }
    vi.stubGlobal('CSS', { highlights });
    vi.stubGlobal('Highlight', FakeHighlight);

    const root = reader('<div data-reader-body>one two one</div>');
    const { hits } = findInReader(root, 'one');
    const painted = paintHits(hits, 1);

    expect((registries.get('satchel-find') as FakeHighlight).ranges).toHaveLength(2);
    expect((registries.get('satchel-find-current') as FakeHighlight).ranges).toEqual([hits[1]!.range]);

    clearHits(painted);
    expect(registries.size).toBe(0);
  });

  it('falls back to selecting the current match when the Highlight API is missing', () => {
    const root = reader('<div data-reader-body>one two one</div>');
    const { hits } = findInReader(root, 'one');
    paintHits(hits, 1);
    expect(document.getSelection()?.toString()).toBe('one');
    expect(document.getSelection()?.getRangeAt(0).startOffset).toBe(8);
  });
});

describe('countMatches', () => {
  it('counts a message\'s source the way the page would show it', () => {
    expect(countMatches({ text: 'one two ONE' }, 'one')).toBe(2);
    expect(countMatches({ html: '<p>Hel<b>lo</b> world</p><style>.hello{}</style><p>hello</p>', text: '' }, 'hello')).toBe(2);
    expect(countMatches({ html: '<p style="display:none">hello</p><p>hello</p>', text: '' }, 'hello')).toBe(1);
    expect(countMatches({ text: 'one' }, ' ')).toBe(0);
    // Hidden by an ancestor, not just by the element holding the text.
    expect(countMatches({ html: '<div style="display:none"><p><b>hello</b></p></div><p>hello</p>', text: '' }, 'hello')).toBe(1);
  });
});

describe('selection fallback', () => {
  it('clears the selection it made, and only that', () => {
    const root = reader('<div data-reader-body>one two one</div>');
    const { hits } = findInReader(root, 'one');
    const painted = paintHits(hits, 0);
    expect(document.getSelection()?.toString()).toBe('one');
    clearHits(painted);
    expect(document.getSelection()?.rangeCount).toBe(0);

    // A selection the user made stays: nothing was painted into that window.
    const range = document.createRange();
    range.selectNodeContents(root.firstElementChild!);
    document.getSelection()?.addRange(range);
    clearHits(new Set());
    expect(document.getSelection()?.rangeCount).toBe(1);
  });

  it('leaves a selection the reader made after Find alone', () => {
    const root = reader('<div data-reader-body>one two one</div>');
    const painted = paintHits(findInReader(root, 'one').hits, 0);
    const own = document.createRange();
    own.setStart(root.firstElementChild!.firstChild!, 4);
    own.setEnd(root.firstElementChild!.firstChild!, 7);
    document.getSelection()?.removeAllRanges();
    document.getSelection()?.addRange(own);
    clearHits(painted);
    expect(document.getSelection()?.toString()).toBe('two');
  });

  it('drops the selection when the matches go away', () => {
    const root = reader('<div data-reader-body>one two one</div>');
    const painted = paintHits(findInReader(root, 'one').hits, 0);
    paintHits([], -1, painted);
    expect(document.getSelection()?.rangeCount).toBe(0);
  });
});
